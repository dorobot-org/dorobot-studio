"""Owner lifecycle waits for durable failed output before stopping production."""
from concurrent.futures import Future
import json
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

from runtime import Runtime
from task_workflows import default_workflow
import test_sampling as sampling_fixture


class StopOnFailure(unittest.TestCase):
    def owner(self, *, stop=True, success=False):
        owner=object.__new__(Runtime)
        owner.sim=SimpleNamespace(reset=Mock(),hold=Mock())
        owner.agent=dict(phase='finishing',workflow=default_workflow('pick-place-left'),remaining=2,
            index=0,successes=0,failures=0,last_success=success,position_index=0,
            position_successes=[0]*5,position_quota=2,max_attempts=6,stop_on_failure=stop)
        owner._agent_future=Future();owner.sampling_token='pending';owner.running=False;owner.error=None
        return owner

    def test_pending_or_unconsumed_finalize_never_stops_or_restarts(self):
        owner=self.owner();owner.agent_step()
        self.assertEqual(owner.agent['phase'],'finishing')
        owner._agent_future.set_result(dict(status='saved',success=False,id='failed'))
        owner.agent_step()
        self.assertEqual(owner.agent['phase'],'finishing')
        owner.sim.reset.assert_not_called()
        owner.sampling_token=None;owner.agent_step()
        self.assertIsNone(owner.agent);self.assertFalse(owner.running)
        self.assertEqual(owner.last_agent_result['failures'],1)
        self.assertEqual(owner.last_agent_result['successes'],0)
        self.assertEqual(owner.last_agent_result['remaining'],2)
        owner.agent_step();owner.sim.reset.assert_not_called()

    def test_default_retries_and_successful_attempt_keeps_original_flow(self):
        for stop,success,phase in ((False,False,'new'),(True,True,'new')):
            with self.subTest(stop=stop,success=success):
                owner=self.owner(stop=stop,success=success);owner.sampling_token=None
                owner._agent_future.set_result(dict(status='saved',success=success,id='recording'))
                owner.agent_step()
                self.assertEqual(owner.agent['phase'],phase);self.assertTrue(owner.running)
                self.assertEqual(owner.agent['position_successes'][0],int(success))
                owner.sim.reset.assert_not_called()

    def test_actual_failed_raw_recording_is_retained_and_explicit_later_collection_can_continue(self):
        fixture=sampling_fixture.SamplingTests();fixture.setUp();self.addCleanup(fixture.tearDown)
        fixture.writer.begin(fixture.sample(),'task','explicit-cpu-fixture').result(5)
        fixture.writer.submit(fixture.sample(1))
        owner=self.owner();owner._agent_future=fixture.writer.finish('a',True,False)
        meta=owner._agent_future.result(5)
        path=fixture.root/'episodes'/meta['id']/'episode.json'
        self.assertFalse(json.loads(path.read_text(encoding='utf-8'))['success'])
        self.assertTrue((path.parent/'000000-head.png').is_file())
        owner.agent_step();self.assertIsNotNone(owner.agent)  # owner has not consumed finalization event yet
        owner.sampling_token=None;owner.agent_step()
        self.assertIsNone(owner.agent);owner.sim.reset.assert_not_called()
        self.assertTrue(path.is_file())
        self.assertEqual(owner.last_agent_result['episode_id'],meta['id'])
        # Writer remains open and can accept a later explicit episode; the old raw record stays unchanged.
        fixture.writer.poll()
        fixture.writer.begin(fixture.sample(token='next'),'task','explicit-later-fixture').result(5)
        fixture.writer.submit(fixture.sample(1,token='next'))
        next_meta=fixture.writer.finish('next',True,True).result(5)
        self.assertTrue(next_meta['success']);self.assertFalse(json.loads(path.read_text(encoding='utf-8'))['success'])


if __name__=='__main__':unittest.main()
