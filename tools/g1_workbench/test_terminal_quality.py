import copy
import unittest
from test_data_quality import fixture
from data_quality import validate_grasp_terminal


def completed():
    state,task=fixture();task['workflow']['success']['hold_seconds']=.3
    state['task_diagnostics'].update(done=True,success=True,lift_verified=True,released=True,body_stable=True,held_seconds=.3,sim_time=.4)
    return dict(success=True),task,state


class TerminalQuality(unittest.TestCase):
    def test_legacy_success_is_immutable_and_requires_recorded_completion(self):
        episode,task,state=completed();before=copy.deepcopy((episode,task,state))
        validate_grasp_terminal(episode,task,state);self.assertEqual((episode,task,state),before)
        state['task_diagnostics']['done']=False
        with self.assertRaises(ValueError):validate_grasp_terminal(episode,task,state)

    def test_off_grid_finalization_uses_its_actual_tick_without_adding_a_frame(self):
        episode,task,state=completed();assessment=copy.deepcopy(state['task_diagnostics'])
        assessment['sim_time']=.42;assessment['geometry_quality']['native'].update(sim_time=.42,sequence=21)
        episode['terminal_assessment']=dict(schema='dorobot.g1-pick-place-terminal.v1',sim_time=.42,sequence=21,assessment=assessment,final_reason='Physical completion',requested_success=None)
        state['task_diagnostics']['done']=False
        validate_grasp_terminal(episode,task,state)
        for patch in (dict(sim_time=.39),dict(sim_time=.52),dict(sequence=19),dict(schema='unknown'),dict(final_reason='')):
            changed=copy.deepcopy(episode);changed['terminal_assessment'].update(patch)
            with self.subTest(patch=patch),self.assertRaises(ValueError):validate_grasp_terminal(changed,task,state)

    def test_physical_failure_cannot_be_promoted_by_review_annotations(self):
        episode,task,state=completed()
        for result in (False,None):
            episode.update(success=result,review=dict(decision='accepted',outcome='success',notes='Override'))
            with self.subTest(success=result),self.assertRaises(ValueError):validate_grasp_terminal(episode,task,state)

    def test_terminal_geometry_and_all_physical_completion_flags_are_required(self):
        episode,task,state=completed()
        for key,value in (('success',False),('released',False),('lift_verified',False),('body_stable',False),('held_seconds',.2)):
            changed=copy.deepcopy(state);changed['task_diagnostics'][key]=value
            with self.subTest(key=key),self.assertRaises(ValueError):validate_grasp_terminal(episode,task,changed)
        state['task_diagnostics']['geometry_quality']['violation_latched']=True
        with self.assertRaises(ValueError):validate_grasp_terminal(episode,task,state)

    def test_other_tasks_retain_their_existing_manual_review_behavior(self):
        validate_grasp_terminal(dict(success=False),dict(workflow=dict(success=dict(kind='manual'))),None)

    def test_new_completion_timestamp_respects_episode_origin_and_deadline(self):
        episode,task,state=completed();task['workflow']['success']['timeout_seconds']=15.
        state['sim_time']=40.;state['sequence']=2000
        assessment=state['task_diagnostics'];assessment.update(sim_time=40.,sim_seconds=20.,current_completion_sim_time=32.)
        assessment['geometry_quality']['native'].update(sim_time=40.,sequence=2000)
        # A manually recorded tail after completion does not move the actual
        # completion time: this task started at20 and completed at32 (<35).
        validate_grasp_terminal(episode,task,state)
        for value in (None,19.,35.1,41.):
            assessment['current_completion_sim_time']=value
            with self.subTest(completion=value),self.assertRaises(ValueError):validate_grasp_terminal(episode,task,state)


if __name__=='__main__':unittest.main()
