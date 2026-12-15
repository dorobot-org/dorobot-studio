"""CPU tests for passive observation after success or timeout."""
import unittest

from grasp_task import GraspEvaluator,observation_context
from test_grasp_task import MeasuredSimulation
from task_workflows import default_workflow


class PassiveTimeBudget(unittest.TestCase):
    def setUp(self):
        self.sim=MeasuredSimulation()
        self.task=dict(id='grasp',instruction='Pick up and place the block.',
            environment_contract=self.sim.environment_contract,workflow=default_workflow('pick-place-left'))
        self.e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
    def sample(self,t,p=(.3,.16,.74),**kwargs):
        self.sim.measured(t,p,**kwargs);return self.e.update(self.sim)
    def complete(self):
        self.sample(.1,(.3,.2,.78),bilateral=True,open_jaws=False)
        for i in range(2,6):result=self.sample(i*.1)
        self.assertTrue(result['success']);return result

    def test_timeout_cannot_become_success_under_force_score(self):
        self.sample(.1,(.3,.2,.78),bilateral=True,open_jaws=False)
        for i in range(2,151):result=self.sample(i*.1,(.3,.24,.74))
        self.assertTrue(result['done']);self.assertFalse(result['success'])
        for i in range(151,160):self.sample(i*.1)
        result=self.e.update(self.sim,force_score=True)
        self.assertTrue(result['done']);self.assertFalse(result['success'])
        self.assertIsNone(result['first_completion_sim_time'])

    def test_continuing_manual_scores_motion_after_earlier_success_and_cancels_it(self):
        first=self.complete()
        for i in range(6,81):result=self.sample(i*.1)
        self.assertAlmostEqual(self.e.previous_time,8.)
        self.sim.measured(8.02,(.31,.16,.74));result=self.e.update(self.sim,force_score=True)
        self.assertAlmostEqual(result['object_speed_mps'],.5)
        self.assertIsNone(result['success']);self.assertFalse(result['done'])
        self.assertEqual(result['first_completion_sim_time'],first['sim_time'])
        self.assertIsNone(result['current_completion_sim_time'])

    def test_success_maintained_past_deadline_can_be_cancelled_but_not_reearned(self):
        self.complete()
        for i in range(6,152):result=self.sample(i*.1)
        self.assertTrue(result['success'])
        result=self.sample(15.2,(.3,.24,.74));self.assertFalse(result['success'])
        for i in range(153,161):result=self.sample(i*.1)
        self.assertFalse(result['success']);self.assertIsNone(result['current_completion_sim_time'])
        self.assertIsNotNone(result['first_completion_sim_time'])

    def test_recovery_before_deadline_requires_new_complete_hold(self):
        self.complete();self.assertIsNone(self.sample(.6,(.3,.24,.74))['success'])
        self.assertIsNone(self.sample(.7)['success'])
        self.assertIsNone(self.sample(.8)['success'])
        self.assertIsNone(self.sample(.9)['success'])
        result=self.sample(1.);self.assertTrue(result['success'])
        self.assertAlmostEqual(result['current_completion_sim_time'],1.)

    def test_nonzero_manual_clock_deadline_is_relative_and_late_completion_rejected(self):
        self.sim.measured(20.,(.3,.2,.74));self.e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
        self.sample(20.1,(.3,.2,.78),bilateral=True,open_jaws=False)
        for i in range(2,151):result=self.sample(20+i*.1,(.3,.24,.74))
        self.assertEqual(result['completion_deadline_sim_time'],35.)
        for i in range(151,160):result=self.sample(20+i*.1)
        self.assertFalse(self.e.update(self.sim,force_score=True)['success'])

    def test_missing_scores_cannot_turn_a_long_interval_into_a_stable_hold(self):
        self.complete();result=self.sample(8.,(.31,.16,.74))
        self.assertTrue(result['score_sample_gap']);self.assertIsNone(result['success'])
        self.assertEqual(result['held_seconds'],0.);self.assertIsNone(result['current_completion_sim_time'])

    def test_post_timeout_scores_keep_ten_hz_cache_and_terminal_can_force_current_measurement(self):
        for i in range(151):self.sample(i*.1,(.3,.24,.74))
        self.sample(15.02,(.301,.24,.74));self.assertAlmostEqual(self.e.previous_time,15.)
        forced=self.e.update(self.sim,force_score=True)
        self.assertAlmostEqual(self.e.previous_time,15.02)
        self.assertAlmostEqual(forced['contact_sample']['sim_time'],15.02)


if __name__=='__main__':unittest.main()
