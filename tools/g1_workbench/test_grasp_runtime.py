"""Episode boundaries, balanced positions and failure retention without GPU."""
from concurrent.futures import Future
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch
from runtime import Runtime
from task_workflows import default_workflow


def complete():
    result=Future();result.set_result({});return result


class GraspRuntime(unittest.TestCase):
    def make_runtime(self,success,counts=None):
        owner=Runtime.__new__(Runtime);owner.sim=SimpleNamespace();owner.task_id='grasp'
        owner.agent=dict(workflow=default_workflow('pick-place-left'),phase='new',seed=1001,index=0,
            successes=0,failures=0,remaining=2,max_attempts=6,position_successes=counts or [0]*5,position_quota=10)
        owner.store=SimpleNamespace(task=lambda _:dict(id='grasp'));owner.sampling_token=None
        owner.invalidate_preview=Mock();owner.begin_sampling=Mock(return_value=complete())
        finished=Future();finished.set_result(dict(status='saved',success=success))
        owner.finish_sampling=Mock(return_value=finished);owner.running=True
        progress=dict(phase='release',done=True,success=success,evaluation=dict(distance_m=.01))
        teacher=SimpleNamespace(update=Mock(return_value=progress))
        return owner,teacher

    def test_chooses_least_filled_position_and_records_teacher_provenance(self):
        owner,teacher=self.make_runtime(True,[2,1,2,0,1])
        with patch('grasp_task.setup_episode',return_value=dict(reference_teacher=dict(id='physical'))) as setup,patch('grasp_task.GraspTeacher',return_value=teacher):
            owner.agent_step()
        self.assertEqual(setup.call_args.kwargs['position_index'],3)
        context=owner.begin_sampling.call_args.kwargs['collection_context']
        self.assertEqual(context['generation_method'],'native-contact-pose-teacher')
        owner.finish_sampling.assert_called_once_with(keep=True,success=True)
        self.assertEqual(owner.agent['position_successes'],[2,1,2,1,1])
        self.assertEqual(owner.agent['remaining'],1)

    def test_failed_episode_is_kept_and_does_not_consume_success_quota(self):
        owner,teacher=self.make_runtime(False)
        with patch('grasp_task.setup_episode',return_value=dict(reference_teacher={})),patch('grasp_task.GraspTeacher',return_value=teacher):owner.agent_step()
        owner.finish_sampling.assert_called_once_with(keep=True,success=False)
        self.assertEqual(owner.agent['failures'],1)
        self.assertEqual(owner.agent['remaining'],2)
        self.assertEqual(owner.agent['position_successes'],[0]*5)
        self.assertEqual(owner.agent['phase'],'new')

    def test_durable_finish_must_release_recording_token_before_reset(self):
        owner,teacher=self.make_runtime(True);owner.sampling_token='writing-old-episode'
        with patch('grasp_task.setup_episode',return_value=dict(reference_teacher={})) as setup,patch('grasp_task.GraspTeacher',return_value=teacher):
            owner.agent_step();owner.agent_step()
            self.assertEqual(setup.call_count,1)
        self.assertEqual(owner.agent['phase'],'finishing')
        self.assertEqual(owner.agent['index'],0)
        owner.sampling_token=None;owner.agent_step()
        self.assertEqual(owner.agent['index'],1)


if __name__=='__main__':unittest.main()
