"""Finite queue scheduling/persistence checks; no physics or worker process starts."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from batch_jobs import BatchQueue


class FakeJobs:
    def __init__(self):
        self.current = None
        self.process = None
        self.started = []
        self.cancelled = []
        self.failure = None

    def start(self, kind, config, data_root):
        if self.process:
            raise AssertionError('Second worker launched')
        if self.failure:
            raise ValueError(self.failure)
        job = dict(id=f'job-{len(self.started)+1}', kind=kind, config=config,
                   status='running', created=100.)
        self.started.append(job)
        self.current = job
        self.process = object()
        return job.copy()

    def finish(self, status='completed'):
        self.current.update(status=status, finished=101.)
        self.process = None

    def cancel(self):
        self.cancelled.append(self.current['id'])

    def list(self):
        raise AssertionError('Tick must not scan job history')


class BatchQueueTests(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[2] / 'tmp/workflow-redesign/rl-research/tests'
        root.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=root)
        self.root = Path(self.temporary.name)
        self.jobs = FakeJobs()
        self.queue = BatchQueue(self.root / 'batches', self.jobs, self.root / 'data')

    def tearDown(self):
        self.temporary.cleanup()

    def add(self, kinds=('locomotion_train', 'locomotion_test'), **kwargs):
        return self.queue.add('Test batch', [dict(kind=kind, config={'seed': i, 'checkpoint': 'input/policy.zip'},
                              source={'seed': i, 'model_id': 'frozen-input'}) for i, kind in enumerate(kinds)], **kwargs)

    def test_independent_experiments_are_serial_and_persisted(self):
        batch = self.add()
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.queue.poll()
        self.assertEqual(len(self.jobs.started), 1)
        self.jobs.finish()
        self.queue.poll(job_summary=dict(id='job-1', evaluation={'success_rate': 0.}))
        self.assertEqual(len(self.jobs.started), 2)
        self.jobs.finish()
        self.queue.poll()
        result = self.queue.snapshot()['batches'][0]
        self.assertEqual(result['status'], 'completed')
        self.assertEqual([e['job_id'] for e in result['entries']], ['job-1', 'job-2'])
        persisted = json.loads((self.root / 'batches' / batch['id'] / 'batch.json').read_text())
        self.assertEqual(persisted['entries'][0]['summary']['evaluation']['success_rate'], 0.)

    def test_manual_job_has_priority_and_cancel_does_not_touch_it(self):
        self.jobs.start('legacy', {}, self.root)
        batch = self.add()
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.assertEqual(len(self.jobs.started), 1)
        self.queue.command(batch['id'], 'cancel')
        self.assertEqual(self.jobs.cancelled, [])
        self.assertEqual(self.queue.snapshot()['batches'][0]['status'], 'cancelled')

    def test_cancel_only_owned_active_job_and_waits_for_its_terminal_state(self):
        batch = self.add()
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.queue.command(batch['id'], 'cancel')
        self.assertEqual(self.jobs.cancelled, ['job-1'])
        self.assertEqual(self.queue.snapshot()['batches'][0]['entries'][0]['status'], 'running')
        self.jobs.finish('cancelled')
        self.queue.poll()
        self.assertEqual(len(self.jobs.started), 1)
        self.assertEqual([e['status'] for e in self.queue.snapshot()['batches'][0]['entries']], ['cancelled', 'cancelled'])

    def test_pause_drains_current_and_resume_starts_next(self):
        batch = self.add()
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.queue.command(batch['id'], 'pause')
        self.assertEqual(self.queue.snapshot()['active_batch_id'], batch['id'])
        self.jobs.finish()
        self.queue.poll()
        self.assertIsNone(self.queue.snapshot()['active_batch_id'])
        self.assertEqual(len(self.jobs.started), 1)
        self.assertEqual(self.queue.snapshot()['batches'][0]['status'], 'paused')
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.assertEqual(len(self.jobs.started), 2)

    def test_restart_is_interrupted_and_requires_explicit_retry(self):
        batch = self.add()
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        jobs = FakeJobs()
        queue = BatchQueue(self.root / 'batches', jobs, self.root / 'data')
        queue.poll()
        self.assertFalse(jobs.started)
        self.assertEqual(queue.snapshot()['batches'][0]['status'], 'interrupted')
        with self.assertRaises(ValueError):
            queue.command(batch['id'], 'start')
        queue.command(batch['id'], 'retry_failed')
        queue.command(batch['id'], 'start')
        queue.poll()
        self.assertEqual(queue.snapshot()['batches'][0]['entries'][0]['attempts'][0]['status'], 'interrupted')

    def test_retry_keeps_input_contract_and_creates_new_job_id(self):
        batch = self.add(kinds=('locomotion_train',), stop_on_failure=True)
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.jobs.current['error'] = 'Actuator contract mismatch'
        self.jobs.finish('failed')
        self.queue.poll()
        self.queue.command(batch['id'], 'retry_failed')
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.assertEqual(self.jobs.started[1]['config']['checkpoint'], 'input/policy.zip')
        self.assertNotIn('output', self.jobs.started[1]['config'])
        entry = self.queue.snapshot()['batches'][0]['entries'][0]
        self.assertEqual(entry['source']['model_id'], 'frozen-input')
        self.assertEqual([a['job_id'] for a in entry['attempts']], ['job-1', 'job-2'])
        self.assertEqual(entry['attempts'][0]['error'], 'Actuator contract mismatch')

    def test_no_idle_poll_file_io_and_no_snapshot_aliasing(self):
        batch = self.add()
        snapshot = self.queue.snapshot()
        snapshot['batches'][0]['entries'][0]['config']['seed'] = 999
        self.assertEqual(self.queue.snapshot()['batches'][0]['entries'][0]['config']['seed'], 0)
        with patch.object(Path, 'glob', side_effect=AssertionError('No scans')), \
             patch.object(Path, 'read_text', side_effect=AssertionError('No reads')):
            self.assertFalse(self.queue.poll())
            self.queue.snapshot()
        self.assertEqual(batch['entries'][0]['status'], 'pending')

    def test_invalid_batch_never_partially_persists(self):
        for entries in ([dict(kind='rl_train', config={})], [dict(kind='vla_train', config={'x': float('nan')})],
                        [dict(kind='vla_test', config=[])], []):
            with self.assertRaises(ValueError):
                self.queue.add('Invalid', entries)
        self.assertEqual(self.queue.snapshot()['batches'], [])
        self.assertEqual(list((self.root / 'batches').iterdir()), [])

    def test_other_batch_queues_but_manual_worker_may_replace_lost_child(self):
        first = self.add()
        second = self.add()
        self.queue.command(first['id'], 'start')
        self.assertEqual(self.queue.command(second['id'], 'start')['status'], 'queued')
        self.queue.poll()
        self.jobs.current = dict(id='foreign', status='running')
        self.queue.poll()
        self.queue.command(first['id'], 'cancel')
        self.assertFalse(self.jobs.cancelled)
        self.assertEqual(len(self.jobs.started), 1)

    def test_multiple_batches_follow_explicit_start_fifo_and_share_one_worker(self):
        a = self.add(kinds=('vla_train',))
        b = self.add(kinds=('locomotion_test',))
        c = self.add(kinds=('dataset_release',))
        # Wall-clock resolution can coalesce several requests on Windows.
        with patch('batch_jobs.time.time', return_value=100.):
            self.queue.command(a['id'], 'start')
            self.queue.command(c['id'], 'start')
            self.queue.command(b['id'], 'start')
        self.queue.poll()
        self.assertEqual(self.jobs.current['kind'], 'vla_train')
        self.jobs.finish()
        self.queue.poll()
        self.assertEqual(self.jobs.current['kind'], 'dataset_release')
        self.jobs.finish()
        self.queue.poll()
        self.assertEqual(self.jobs.current['kind'], 'locomotion_test')
        self.assertEqual(len(self.jobs.started), 3)

    def test_queued_pause_cancel_and_restart_require_explicit_resume(self):
        self.jobs.start('manual', {}, self.root)
        a = self.add(kinds=('dataset_release',))
        b = self.add(kinds=('vla_test',))
        self.assertEqual(self.queue.command(a['id'], 'start')['status'], 'queued')
        self.queue.command(b['id'], 'start')
        self.queue.command(b['id'], 'pause')
        restored_jobs = FakeJobs()
        queue = BatchQueue(self.root / 'batches', restored_jobs, self.root / 'data')
        queue.poll()
        self.assertFalse(restored_jobs.started)
        states = {v['id']: v['status'] for v in queue.snapshot()['batches']}
        self.assertEqual(states[a['id']], 'interrupted')
        self.assertEqual(states[b['id']], 'paused')
        queue.command(a['id'], 'start')
        queue.command(b['id'], 'start')
        queue.command(b['id'], 'cancel')
        queue.poll()
        self.assertEqual(restored_jobs.current['kind'], 'dataset_release')
        self.assertEqual(restored_jobs.cancelled, [])

    def test_start_failure_is_visible_and_does_not_spin_retry(self):
        self.jobs.failure = 'Invalid training release'
        batch = self.add(kinds=('vla_train',), stop_on_failure=True)
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.queue.poll()
        entry = self.queue.snapshot()['batches'][0]['entries'][0]
        self.assertEqual(entry['status'], 'failed')
        self.assertIn('Invalid training release', entry['error'])
        self.assertEqual(len(entry['attempts']), 1)

    def test_summary_can_arrive_later_without_opening_reports(self):
        batch = self.add(kinds=('vla_test',))
        self.queue.command(batch['id'], 'start')
        self.queue.poll()
        self.jobs.finish()
        self.queue.poll()
        with patch.object(Path, 'read_text', side_effect=AssertionError('No reads')):
            self.queue.poll(job_summary={'id': 'job-1', 'evaluation': {'success_rate': .25}})
        self.assertEqual(self.queue.snapshot()['batches'][0]['entries'][0]['summary']['evaluation']['success_rate'], .25)

    def test_import_is_an_explicit_conversion_job_not_a_training_alias(self):
        config=dict(checkpoint='input/original.safetensors',legacy_profile='gosim-v30-12')
        batch=self.queue.add('Original actor conversion',[dict(kind='locomotion_import',config=config,source={'kind':'original_actor'})])
        self.queue.command(batch['id'],'start');self.queue.poll()
        self.assertEqual(self.jobs.current['kind'],'locomotion_import')
        self.assertEqual(self.jobs.current['config'],config)

    def test_delayed_inventory_reports_reconcile_all_completed_owned_attempts(self):
        batch=self.add(kinds=('locomotion_test','locomotion_test'))
        self.queue.command(batch['id'],'start');self.queue.poll()
        self.jobs.finish();self.queue.poll()  # Metadata still predates job-1 exit.
        self.assertEqual(self.jobs.current['id'],'job-2')
        self.jobs.finish();self.queue.poll()
        self.jobs.start('vla_train',{},self.root/'data')  # Unrelated current job.
        reports=(dict(id='job-1',evaluation=dict(success_rate=1.,quality_summary=dict(motion_tracking_pass_rate=0.))),
                 dict(id='job-2',evaluation=dict(success_rate=.4,quality_summary=dict(motion_tracking_pass_rate=0.))),
                 dict(id='job-3',evaluation=dict(success_rate=.99)))
        with patch.object(Path,'read_text',side_effect=AssertionError('Owner must not open reports')):
            self.queue.poll(job_summaries=reports)
        entries=self.queue.snapshot()['batches'][0]['entries']
        self.assertEqual([entry['summary']['evaluation']['success_rate'] for entry in entries],[1.,.4])
        self.assertTrue(all(entry['summary']['evaluation']['quality_summary']['motion_tracking_pass_rate']==0. for entry in entries))
        persisted=json.loads((self.root/'batches'/batch['id']/'batch.json').read_text())
        self.assertEqual(persisted['entries'][0]['attempts'][-1]['summary']['evaluation']['success_rate'],1.)
        self.assertEqual(self.jobs.current['id'],'job-3')


if __name__ == '__main__':
    unittest.main()
