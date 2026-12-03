"""Persistent experiment batches scheduled through the existing single Jobs worker.

This is an owner-thread controller, not a second process manager. Polling never
scans job history or loads reports; callers may supply a known job summary.
"""
import copy
import json
import time
import uuid
from pathlib import Path

from dataset import atomic_json, identifier


KINDS = frozenset(('locomotion_train', 'locomotion_test', 'locomotion_import', 'vla_train', 'vla_test', 'dataset_release'))
TERMINAL = frozenset(('completed', 'failed', 'cancelled', 'interrupted'))
RETRYABLE = frozenset(('failed', 'interrupted'))


def _json_copy(value):
    """Validate before mutating queue state, including nested finite numbers."""
    return json.loads(json.dumps(value, allow_nan=False, ensure_ascii=False))


class BatchQueue:
    def __init__(self, root, jobs, data_root,*,recover=True):
        self.root = Path(root)
        self.jobs = jobs
        self.data_root = Path(data_root)
        self.batches = {}
        self._queue_order = 0
        # Startup is the only directory scan. A former worker is never adopted
        # or relaunched: Jobs independently marks its persisted run interrupted.
        from metadata_inventory import CatalogueReads
        self.startup_reads=CatalogueReads()
        def load_batch(path):
            batch = json.loads(path.read_text(encoding='utf-8'))
            if identifier(batch['id'])!=path.parent.name:raise ValueError('Batch identity differs from its directory')
            if batch.get('schema') != 'dorobot.experiment-batch.v1':
                raise ValueError(f'Unsupported batch schema: {path}')
            changed = False
            for entry in batch['entries']:
                if entry['status'] == 'running':
                    entry.update(status='interrupted', error='Runtime restarted; explicitly retry this experiment')
                    if entry['attempts']:
                        entry['attempts'][-1].update(status='interrupted', finished=time.time())
                    changed = True
            if batch['status'] in ('running', 'queued') or changed:
                batch.update(status='interrupted', error='Runtime restarted; automatic continuation is disabled')
                changed = True
            if changed:
                self._save(batch)
            self.batches[batch['id']] = batch
            self._queue_order = max(self._queue_order, batch.get('queue_order', 0))
            return []
        def reconcile(directory):
            directory.mkdir(parents=True,exist_ok=True)
            if not recover:return []
            for folder in self.startup_reads.children(directory,folders=True):
                path=folder/'batch.json'
                self.startup_reads.rows('batches',path,lambda:load_batch(path),identifier=folder.name,optional=True)
            return []
        self.startup_reads.collection('batches',self.root,reconcile)

    def _save(self, batch):
        batch['updated'] = time.time()
        atomic_json(self.root / batch['id'] / 'batch.json', batch)

    def _batch(self, batch_id):
        identifier(batch_id)
        if batch_id not in self.batches:
            raise ValueError('Unknown experiment batch')
        return self.batches[batch_id]

    def add(self, name, entries, *, stop_on_failure=False):
        if not isinstance(name, str) or not name.strip() or len(name) > 160:
            raise ValueError('Batch name must contain 1–160 characters')
        if not isinstance(entries, list) or not 1 <= len(entries) <= 1000:
            raise ValueError('A batch must contain 1–1000 experiments')
        entries = _json_copy(entries)
        prepared = []
        for index, entry in enumerate(entries):
            if not isinstance(entry, dict) or entry.get('kind') not in KINDS:
                raise ValueError('Unsupported batch experiment kind')
            if not isinstance(entry.get('config'), dict) or not isinstance(entry.get('source', {}), dict):
                raise ValueError('Experiment config and source must be JSON objects')
            if len(json.dumps(entry).encode('utf-8')) > 262144:
                raise ValueError('An experiment configuration exceeds 256 KiB')
            prepared.append(dict(id=str(index + 1), kind=entry['kind'],
                                 config=entry['config'], source=entry.get('source', {}),
                                 status='pending', job_id=None, attempts=[], summary=None))
        batch_id = time.strftime('%Y%m%d-%H%M%S') + '-' + uuid.uuid4().hex[:8]
        batch = dict(schema='dorobot.experiment-batch.v1', id=batch_id, name=name.strip(), title=name.strip(),
                     status='draft', created=time.time(), stop_on_failure=bool(stop_on_failure),
                     entries=prepared)
        (self.root / batch_id).mkdir()
        self._save(batch)
        self.batches[batch_id] = batch
        return copy.deepcopy(batch)

    def command(self, batch_id, action):
        batch = self._batch(batch_id)
        if action in ('start','retry_failed') and self.startup_reads.issues:
            raise ValueError('Batch history could not be reconciled: '+self.startup_reads.issues[0]['message'])
        if action == 'start':
            if batch['status'] == 'cancelled' or (batch['status'] == 'interrupted' and
                    any(entry['status'] == 'interrupted' for entry in batch['entries'])):
                raise ValueError('Explicitly retry failed/interrupted experiments before starting')
            if batch['status'] in ('running', 'queued'):
                raise ValueError('This experiment batch is already scheduled')
            if not any(entry['status'] == 'pending' for entry in batch['entries']):
                raise ValueError('No pending experiments; explicitly retry failures if needed')
            waiting = any(other['status'] in ('running', 'queued') for other in self.batches.values())
            batch['status'] = 'queued' if waiting or self.jobs.process is not None else 'running'
            batch['queued_at'] = time.time()
            self._queue_order += 1
            batch['queue_order'] = self._queue_order
            batch.pop('error', None)
        elif action == 'pause':
            if batch['status'] not in ('running', 'queued'):
                raise ValueError('Only a running or queued batch can be paused')
            # The current experiment finishes normally, then no next worker starts.
            batch['status'] = 'paused'
        elif action == 'cancel':
            if batch['status'] == 'completed':
                raise ValueError('A completed batch cannot be cancelled')
            active = next((entry for entry in batch['entries'] if entry['status'] == 'running'), None)
            current = self.jobs.current
            if active and current and current['id'] == active['job_id'] and current['status'] == 'running':
                self.jobs.cancel()
            for entry in batch['entries']:
                if entry['status'] == 'pending':
                    entry['status'] = 'cancelled'
            batch['status'] = 'cancelled'
        elif action == 'retry_failed':
            if any(entry['status'] == 'running' for entry in batch['entries']):
                raise ValueError('Finish or cancel the current experiment before retrying')
            failures = [entry for entry in batch['entries'] if entry['status'] in RETRYABLE]
            if not failures:
                raise ValueError('No failed or interrupted experiments to retry')
            for entry in failures:
                entry.update(status='pending', job_id=None, summary=None)
                entry.pop('error', None)
            batch['status'] = 'paused'
            batch.pop('error', None)
        else:
            raise ValueError('Unknown experiment batch action')
        self._save(batch)
        return copy.deepcopy(batch)

    def poll(self, *, job_summary=None, job_summaries=()):
        """Advance at most one job; call after Jobs.poll() on the owner thread.

        Already-read metadata may arrive after the queue has advanced to another
        job. Match all supplied records by the owned attempt's ID, including
        completed batches. No reports are opened here, including on completion.
        """
        current = self.jobs.current
        summaries = {job['id']: job for job in job_summaries}
        if job_summary is not None:
            summaries[job_summary['id']] = job_summary
        changed = set()
        for batch in self.batches.values():
            for entry in batch['entries']:
                if entry['status'] == 'running':
                    if not current or current['id'] != entry['job_id']:
                        entry.update(status='interrupted', error='Owned worker identity is no longer current')
                        entry['attempts'][-1].update(status='interrupted', finished=time.time())
                        batch.update(status='interrupted', error=entry['error'])
                        changed.add(batch['id'])
                    elif current['status'] in TERMINAL:
                        entry['status'] = current['status']
                        attempt = entry['attempts'][-1]
                        attempt.update(status=current['status'], finished=current.get('finished', time.time()))
                        if current.get('error'):
                            entry['error'] = attempt['error'] = str(current['error'])
                        if current['status'] != 'completed' and batch['stop_on_failure'] and batch['status'] == 'running':
                            batch['status'] = 'paused'
                        changed.add(batch['id'])
                report = summaries.get(entry['job_id'])
                if report is not None and entry['status'] in TERMINAL:
                    summary = {key: report[key] for key in
                               ('evaluation', 'model_evaluation', 'validation', 'checkpoint', 'training_summary')
                               if key in report}
                    summary = _json_copy(summary)
                    if summary and summary != entry['summary']:
                        entry['summary'] = summary
                        entry['attempts'][-1]['summary'] = summary
                        changed.add(batch['id'])
            if batch['status'] in ('running', 'paused') and all(entry['status'] in TERMINAL for entry in batch['entries']):
                batch['status'] = 'completed'
                changed.add(batch['id'])
        # A manual job always has priority. No Jobs.list(), busy(), or filesystem
        # history reads are needed to determine the one worker's availability.
        if self.jobs.process is None:
            batch = next((b for b in self.batches.values() if b['status'] == 'running'), None)
            if batch is None:
                queued = sorted((b for b in self.batches.values() if b['status'] == 'queued'),
                                key=lambda b: (b.get('queue_order', 0), b['queued_at'], b['created'], b['id']))
                if queued:
                    batch = queued[0]
                    batch['status'] = 'running'
                    changed.add(batch['id'])
            if batch:
                entry = next((e for e in batch['entries'] if e['status'] == 'pending'), None)
                if entry:
                    try:
                        job = self.jobs.start(entry['kind'], copy.deepcopy(entry['config']), self.data_root)
                        entry.update(status='running', job_id=job['id'])
                        entry['attempts'].append(dict(job_id=job['id'], status='running', started=job.get('created', time.time())))
                    except Exception as error:
                        entry.update(status='failed', error=str(error))
                        entry['attempts'].append(dict(job_id=None, status='failed', finished=time.time(), error=str(error)))
                        if batch['stop_on_failure']:
                            batch['status'] = 'paused'
                    changed.add(batch['id'])
        for batch_id in changed:
            self._save(self.batches[batch_id])
        return bool(changed)

    def snapshot(self):
        from workflow_resources import compact_job_summary,compact_source
        # Pausing drains the current worker; its stop control must remain usable
        # even if another batch is selected or waiting to start.
        active = next((b['id'] for b in self.batches.values()
                       if any(entry['status'] == 'running' for entry in b['entries'])), None)
        if active is None:
            active = next((b['id'] for b in self.batches.values() if b['status'] == 'running'), None)
        public_config=frozenset(('seed','steps','num_envs','episodes','device','task_id','release_id','title',
            'legacy_profile','learning_rate','batch_size','microbatch_size','n_steps','n_epochs','checkpoint_every',
            'chunk_size','n_action_steps','action_label_source','sampling_strategy','scheduler','resume_mode',
            'checkpoint_count','dataset_release_sha256','episode_count','release_request_sha256','task'))
        batches=[]
        for source in reversed(self.batches.values()):
            batch={key:copy.deepcopy(value) for key,value in source.items() if key!='entries'}
            batch['entries']=[]
            for original in source['entries']:
                entry={key:copy.deepcopy(value) for key,value in original.items() if key not in ('config','summary','attempts','source')}
                entry['source']=compact_source(original.get('source'))
                entry['attempts']=[{key:copy.deepcopy(attempt[key]) for key in ('job_id','status','started','finished','error') if key in attempt}
                    for attempt in original.get('attempts',[])]
                entry['config']={key:copy.deepcopy(value) for key,value in original['config'].items() if key in public_config}
                summary=original.get('summary')
                entry['summary']=compact_job_summary(summary)
                batch['entries'].append(entry)
            batches.append(batch)
        for batch in batches:
            batch['counts'] = {status: sum(entry['status'] == status for entry in batch['entries'])
                               for status in ('pending', 'running', 'completed', 'failed', 'cancelled', 'interrupted')}
            # Batch completion means all experiments terminated, not all passed.
            batch['all_succeeded'] = bool(batch['entries']) and all(entry['status'] == 'completed' for entry in batch['entries'])
            batch['all_workers_completed']=batch['all_succeeded']
        for issue in self.startup_reads.issues:
            if issue['resource_id']!='batches':
                batches.append(dict(id=issue['resource_id'],title=issue['resource_id'],status='unavailable',
                    error=issue['message'],entries=[],all_succeeded=False,all_workers_completed=False))
        return dict(worker_limit=1, active_batch_id=active, batches=batches,issues=list(self.startup_reads.issues))
