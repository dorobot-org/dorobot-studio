"""Measured-metric gate checks without physics, GPU, training or services."""
import unittest
import numpy as np
from locomotion import contact_summary, evaluation_protocol, measured_quality
from locomotion_env import task_templates, validated_config


class LocomotionQualityTests(unittest.TestCase):
    def samples(self, velocity=(0.,0.,0.,.3,0.,0.), seconds=10., drift=0.):
        return [dict(body_velocity=list(velocity),pelvis_position=[drift,0.,.78],
                     pelvis_height=.78,tilt_degrees=2.,pd_saturation_fraction=0.) for _ in range(int(seconds*50))]

    def test_yaw_failure_is_not_hidden_by_small_planar_error(self):
        result=measured_quality(self.samples(velocity=(0,0,.8,.3,0,0),drift=3),[.3,0,0],True,10.,[0,0,.78],0.,{})
        self.assertAlmostEqual(result['planar_velocity_rmse_m_s'],0.)
        self.assertAlmostEqual(result['yaw_rate_rmse_rad_s'],.8)
        self.assertFalse(result['motion_tracking_pass'])
        self.assertIn('yaw_rate_error',result['failure_reasons'])

    def test_short_survival_is_explicitly_unqualified(self):
        result=measured_quality(self.samples(seconds=1,drift=.3),[.3,0,0],True,1.,[0,0,.78],0.,{})
        self.assertFalse(result['motion_tracking_pass'])
        self.assertIn('insufficient_duration',result['failure_reasons'])

    def test_moving_in_wrong_direction_fails_and_ideal_walk_is_only_tracking_certified(self):
        result=measured_quality(self.samples(velocity=(0,0,0,-.3,0,0),drift=-3),[.3,0,0],True,10.,[0,0,.78],0.,{})
        self.assertIn('planar_velocity_error',result['failure_reasons'])
        self.assertIn('insufficient_forward_progress',result['failure_reasons'])
        result=measured_quality(self.samples(drift=3),[.3,0,0],True,10.,[0,0,.78],0.,{})
        self.assertTrue(result['motion_tracking_pass'])
        self.assertFalse(result['gait_certified'])

    def test_stationary_turn_requires_low_translation_drift(self):
        result=measured_quality(self.samples(velocity=(0,0,.5,0,0,0),drift=.6),[0,0,.5],True,10.,[0,0,.78],0.,{})
        self.assertIn('stationary_drift',result['failure_reasons'])

    def test_case_matrix_is_separate_from_frozen_training_task(self):
        task={'episode_seconds':1.,'command':[.3,0,0]}
        protocol=evaluation_protocol({'evaluation_cases':[{'name':'turn','command':[0,0,.5],'seconds':10}]},task,2)
        self.assertEqual(protocol[0]['command'],[0,0,.5])
        self.assertEqual(protocol[0]['seconds'],10.)
        self.assertEqual(task['episode_seconds'],1.)
        for config in ({'evaluation_cases':[]},{'evaluation_cases':[{'command':[float('nan'),0,0]}]},
                       {'evaluation_cases':[{'seconds':0}]},{'evaluation_cases':[{'command':[0,0,3]}]}):
            with self.assertRaises(ValueError):evaluation_protocol(config,task,1)

    def test_contact_report_distinguishes_unavailable_and_sparse_support(self):
        self.assertFalse(contact_summary([{'available':False}])['available'])
        sample={'available':True,'feet':{side:dict(in_contact=True,static_support_contact=True,normal_impulse=.1)
                                         for side in ('left','right')}}
        result=contact_summary([sample])
        self.assertTrue(result['available'])
        self.assertEqual(result['double_support_samples'],1)
        self.assertEqual(result['both_airborne_samples'],0)

    def test_heading_error_unwraps_across_pi_from_initial_orientation(self):
        samples=self.samples(velocity=(0,0,.5,0,0,0))
        for index,sample in enumerate(samples):
            yaw=3.13+.5*(index+1)*.02
            sample['pelvis_yaw']=float((yaw+np.pi)%(2*np.pi)-np.pi)
        result=measured_quality(samples,[0,0,.5],True,10.,[0,0,.78],3.13,{})
        self.assertAlmostEqual(result['heading_tracking_rmse_rad'],0.,places=12)
        self.assertTrue(result['motion_tracking_pass'])

    def test_templates_are_candidate_recipes_and_running_is_not_mislabeled(self):
        templates=task_templates()
        candidates={recipe['id']:recipe for recipe in templates}
        self.assertEqual(len(candidates),len(templates))
        self.assertEqual(set(candidates),{'rl-standing','rl-velocity','rl-turning','rl-acceleration-running',
            'rl-zealot-reference','rl-zealot-walk23','rl-zealot-straight23','rl-zealot-stand23'})
        for recipe in templates:
            self.assertFalse(recipe['trained_model_available'])
            if recipe['id'] in ('rl-standing','rl-velocity','rl-turning'):
                self.assertTrue(recipe['available'])
                validated_config(recipe['task'])
                self.assertFalse({'actions','upper_feedback','arm_config'} & set(recipe['task']))
        self.assertFalse(candidates['rl-acceleration-running']['available'])
        templates[0]['task']['reward']['yaw']=99
        self.assertEqual(task_templates()[0]['task']['reward']['yaw'],2.)


if __name__=='__main__':unittest.main()
