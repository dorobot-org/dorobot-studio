"""CPU-only durable producer lifecycle with actual Store/SamplingWriter files."""
import hashlib
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from capture_results import CaptureResults
from runtime import Runtime
from workflow_runtime import READ_ONLY_CONTROL
import test_sampling as fixture_module


class CaptureResultTests(unittest.TestCase):
    def fixture(self):
        fixture=fixture_module.SamplingTests();fixture.setUp();self.addCleanup(fixture.tearDown)
        book=CaptureResults(fixture.root)
        operation=book.start(fixture.store.task('task'),1,123)
        return fixture,book,operation

    def owner(self,fixture,book,operation,begin):
        owner=fixture.stopping_runtime(begin);owner.root=fixture.root
        owner.capture_results=book;owner._capture_operations={'a':operation}
        owner.agent=None
        return owner

    def test_success_and_failure_are_correlated_even_if_consumer_misses_recording(self):
        for success in (True,False):
            with self.subTest(success=success):
                fixture,book,operation=self.fixture()
                begin=fixture.begin();begin.result(5);fixture.writer.submit(fixture.sample(1))
                owner=self.owner(fixture,book,operation,begin)
                meta=fixture.writer.finish('a',True,success).result(5)
                # No intermediate owner state has been observed or consumed.
                self.assertEqual(book.query(dict(operation_id=operation,task_id='task'))['captures'],[])
                owner.poll_sampling()
                result=book.query(dict(operation_id=operation,task_id='task'))
                self.assertEqual(result['phase'],'completed' if success else 'failed')
                capture=result['captures'][0]
                self.assertEqual(capture['operation_id'],operation)
                self.assertEqual(capture['capture_token'],'a');self.assertEqual(capture['episode_id'],meta['id'])
                self.assertTrue(capture['recording_saved']);self.assertIs(capture['task_success'],success)
                raw=(fixture.root/'episodes'/meta['id']/'episode.json').read_bytes()
                self.assertEqual(capture['header_sha256'],hashlib.sha256(raw).hexdigest())
                self.assertNotIn(b'header_sha256',raw)
                # A restarted metadata reader can still retrieve the closed result.
                self.assertEqual(CaptureResults(fixture.root).query(dict(operation_id=operation,task_id='task')),result)

    def test_stop_during_begin_waits_for_actual_discard_and_persistence(self):
        fixture,book,operation=self.fixture()
        fixture.renderer.release.clear();begin=fixture.begin()
        self.assertTrue(fixture.renderer.entered.wait(2))
        fixture.writer.submit(fixture.sample(1))
        owner=self.owner(fixture,book,operation,begin)
        stopped=owner.stop_collection()
        self.assertFalse(stopped.done())
        self.assertEqual(book.query(dict(operation_id=operation,task_id='task'))['phase'],'accepted')
        fixture.renderer.release.set();owner.sampling_future.result(5)
        self.assertFalse(stopped.done())
        owner.poll_sampling();self.assertTrue(stopped.done())
        result=book.query(dict(operation_id=operation,task_id='task'))
        self.assertEqual(result['phase'],'stopped')
        self.assertEqual(result['captures'][0]['status'],'discarded')
        self.assertFalse(result['captures'][0]['recording_saved'])

    def test_setup_failure_before_capture_has_a_closed_failed_result(self):
        fixture,book,operation=self.fixture()
        owner=SimpleNamespace(capture_results=book,agent=dict(operation_id=operation))
        Runtime.capture_agent_error(owner,ValueError('IK setup failed before begin'))
        result=book.query(dict(operation_id=operation,task_id='task'))
        self.assertEqual(result['phase'],'failed');self.assertEqual(result['captures'],[])
        self.assertIn('IK setup failed',result['error'])
        self.assertEqual(CaptureResults(fixture.root).query(dict(operation_id=operation,task_id='task')),result)

    def test_stop_during_pending_finish_preserves_save_and_waits_for_receipt(self):
        fixture,book,operation=self.fixture()
        fixture.renderer.release.clear();begin=fixture.begin()
        self.assertTrue(fixture.renderer.entered.wait(2));fixture.writer.submit(fixture.sample(1))
        owner=self.owner(fixture,book,operation,begin)
        saved=owner.finish_sampling(True,True);stopped=owner.stop_collection()
        self.assertFalse(saved.done());self.assertFalse(stopped.done())
        fixture.renderer.release.set();saved.result(5)
        self.assertFalse(stopped.done());owner.poll_sampling()
        self.assertTrue(stopped.done())
        result=book.query(dict(operation_id=operation,task_id='task'))
        self.assertEqual(result['phase'],'completed')
        self.assertEqual(result['captures'][0]['status'],'saved')
        self.assertTrue(result['captures'][0]['task_success'])

    def test_stop_before_begin_closes_operation_without_inventing_episode(self):
        fixture,book,operation=self.fixture()
        owner=self.owner(fixture,book,operation,None)
        owner.sampling_token=None;owner.store.active=None
        result=owner.stop_collection().result(1)
        self.assertIn('durable',result['message'])
        outcome=book.query(dict(operation_id=operation,task_id='task'))
        self.assertEqual(outcome['phase'],'stopped');self.assertEqual(outcome['captures'],[])

    def test_receipt_write_failure_never_releases_owner_or_acknowledges_completion(self):
        fixture,book,operation=self.fixture()
        begin=fixture.begin();begin.result(5);fixture.writer.submit(fixture.sample(1))
        owner=self.owner(fixture,book,operation,begin)
        owner.poll_sampling()  # Producer begin identity is already persisted.
        finalized=fixture.writer.finish('a',True,True);finalized.result(5)
        owner.sampling_future=finalized;stopped=owner.stop_collection()
        with patch.object(book,'_persist',side_effect=OSError('receipt disk full')):
            with self.assertRaisesRegex(OSError,'receipt disk full'):owner.poll_sampling()
        self.assertEqual(owner.sampling_token,'a');self.assertFalse(stopped.done())
        result=book.query(dict(operation_id=operation,task_id='task'))
        self.assertEqual(result['phase'],'completion_failed')
        self.assertEqual(result['captures'][0]['phase'],'recording')
        with self.assertRaisesRegex(ValueError,'not durably closed'):
            CaptureResults(fixture.root).query(dict(operation_id=operation,task_id='task'))

    def test_result_query_is_read_only_under_active_agent_policy_and_lease(self):
        fixture,book,operation=self.fixture()
        owner=Runtime.__new__(Runtime);owner.stop=threading.Event();owner.workspace='manipulation'
        owner.capture_results=book;owner.control_revision=17
        owner.agent={'phase':'pick-place'};owner.policy=object();owner.lease={'source':'user'}
        agent,policy,lease=owner.agent,owner.policy,owner.lease
        self.assertIn('agent/result',READ_ONLY_CONTROL)
        result=owner.request('agent/result',dict(operation_id=operation,task_id='task'))
        self.assertEqual(owner.control_revision,17)
        self.assertIs(owner.agent,agent);self.assertIs(owner.policy,policy);self.assertIs(owner.lease,lease)
        result['phase']='changed by caller'
        self.assertEqual(book.query(dict(operation_id=operation,task_id='task'))['phase'],'accepted')

    def test_producer_hash_read_failure_preserves_already_published_raw(self):
        import json
        fixture,book,operation=self.fixture()
        fixture.begin().result(5);fixture.writer.submit(fixture.sample(1))
        end=time.monotonic()+5
        while fixture.writer.status()['pending'] and time.monotonic()<end:time.sleep(.005)
        self.assertEqual(fixture.writer.status()['pending'],0)
        eid=fixture.writer.store.active['id']
        path=fixture.root/'episodes'/eid/'episode.json'
        with patch('dataset.Path.read_bytes',side_effect=PermissionError('isolated fixture final hash read denied')):
            with self.assertRaisesRegex(ValueError,'final hash read denied'):
                fixture.writer.finish('a',True,True).result(5)
        raw=path.read_bytes();self.assertEqual(json.loads(raw)['status'],'saved')
        self.assertIsNone(fixture.writer.store.active)
        # A later explicit stop cannot reinterpret the already published header.
        fixture.writer.finish('a',False).result(5)
        self.assertEqual(path.read_bytes(),raw)

    def test_wrong_operation_or_later_task_cannot_be_mistaken_for_result(self):
        fixture,book,operation=self.fixture()
        other=book.start(dict(id='later-task',revision='different'),1,999)
        with self.assertRaisesRegex(ValueError,'Unknown agent operation'):
            book.query(dict(operation_id='unrelated',task_id='task'))
        with self.assertRaisesRegex(ValueError,'identity mismatch'):
            book.query(dict(operation_id=operation,task_id='later-task'))
        with self.assertRaisesRegex(ValueError,'identity mismatch'):
            book.query(dict(operation_id=other,task_id='task'))

    def test_normal_agent_start_ack_identifies_its_persisted_operation(self):
        from test_runtime_controls import Commands
        fixture,book,unused=self.fixture()
        owner=Commands().runtime();owner.store=fixture.store;owner.capture_results=book
        owner.collection=True;owner.task_id='task'
        ack=owner.command('agent/start',dict(side='left',episodes=1,seed=456))
        self.assertEqual(owner.agent['operation_id'],ack['operation_id'])
        result=book.query(dict(operation_id=ack['operation_id'],task_id='task'))
        self.assertEqual(result['seed'],456);self.assertEqual(result['phase'],'accepted')


if __name__=='__main__':unittest.main()
