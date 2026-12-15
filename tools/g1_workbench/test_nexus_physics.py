"""Detached adapter semantics only; native physics is verified separately."""
import copy
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

import numpy as np
from nexus_physics import NexusPhysics


class DetachedAdapter(unittest.TestCase):
    def setUp(self):
        self.physics = NexusPhysics.__new__(NexusPhysics)
        self.physics._owner = threading.current_thread()
        self.physics._closed = False
        self.physics.names = ['left_finger_joint']
        self.physics.link_names = ['pelvis']
        self.physics.base_mode = 'fixed'
        self.physics.timestep = .0025
        self.physics.ranges = np.array([[0., .2]])
        self.physics.kp, self.physics.kd, self.physics.effort = map(np.array, ([200.], [4.], [20.]))
        self.snapshot = dict(positions=[.05], velocities=[.01], commanded=[.1], motor_targets=[.12],
            link_positions=[[1., 2., 3.]], link_quaternions=[[1., 0., 0., 0.]],
            link_linear_velocities=[[.1, .2, .3]], link_angular_velocities=[[.4, .5, .6]],
            objects={'fixture': np.eye(4).tolist()}, time=.02, sequence=1)
        self.physics._native = SimpleNamespace(request=Mock(return_value=copy.deepcopy(self.snapshot)))
        self.physics._snapshot(copy.deepcopy(self.snapshot))

    def home_physics(self):
        physics=NexusPhysics.__new__(NexusPhysics)
        physics._owner=threading.current_thread();physics._closed=False
        physics.base_mode='fixed';physics.timestep=.0025
        physics.names=['left_elbow_joint','left_wrist_roll_joint','left_finger_joint']
        physics.positions=np.array([.1,.2,.03]);physics.targets=physics.positions.copy()
        physics.ranges=np.array([[-1.,1.],[-1.,1.],[0.,.1]])
        physics.kp=np.array([80.,25.,200.]);physics.effort=np.array([25.,25.,20.])
        physics._kinematics=SimpleNamespace(gravity_torques=Mock(return_value={'left_finger_joint':.5}))
        physics.gravity_torques=Mock(side_effect=lambda side:{'left_elbow_joint':-2.,'left_wrist_roll_joint':.2,'left_finger_joint':9.,'missing_joint':1.} if side=='left' else {})
        physics.robot_model=SimpleNamespace(profile='g1-test')
        physics._native=SimpleNamespace(request=Mock(return_value={}),close=Mock())
        physics._snapshot=Mock()
        return physics

    def test_home_arm_feedforward_is_explicit_bounded_and_restores_finger_only_default(self):
        physics=self.home_physics()
        def torques():
            physics.step_position_slew(physics.targets,[1.,1.,.04])
            return physics._native.request.call_args.args[1]['torque']
        self.assertEqual(torques(),[0.,0.,.5]);physics.gravity_torques.assert_not_called()
        previous=physics.set_home_gravity_compensation(True)
        self.assertIs(previous,False);self.assertEqual(torques(),[-2.,0.,.5])
        physics.set_home_gravity_compensation(previous)
        self.assertEqual(torques(),[0.,0.,.5])

    def test_home_gravity_effort_rejection_native_failure_and_close_clear_scope(self):
        physics=self.home_physics();physics.set_home_gravity_compensation(True)
        physics.gravity_torques.side_effect=lambda side:{'left_elbow_joint':26.}
        with self.assertRaisesRegex(ValueError,'effort limit'):physics.step_position_slew(physics.targets,[1.,1.,.04])
        self.assertFalse(physics._home_gravity_compensation);physics._native.request.assert_not_called()
        physics.gravity_torques.side_effect=lambda side:{}
        physics.set_home_gravity_compensation(True);physics._native.request.side_effect=RuntimeError('native error')
        with self.assertRaisesRegex(RuntimeError,'native error'):physics.step_position_slew(physics.targets,[1.,1.,.04])
        self.assertFalse(physics._home_gravity_compensation)
        physics.set_home_gravity_compensation(True);physics.close()
        self.assertFalse(physics._home_gravity_compensation);self.assertTrue(physics._closed)

    def test_snapshot_preserves_native_measured_state_and_detaches_arrays(self):
        incoming = copy.deepcopy(self.snapshot)
        self.physics._snapshot(incoming)
        incoming['positions'][0] = 99.
        incoming['objects']['fixture'][0][3] = 99.
        np.testing.assert_allclose(self.physics.positions, [.05])
        np.testing.assert_allclose(self.physics.transforms['pelvis'][:3, 3], [1., 2., 3.])
        np.testing.assert_allclose(self.physics.motor_targets, [.12])
        self.assertEqual(self.physics.world_from_objects['fixture'][0,3], 0.)
        self.assertEqual(self.physics.time, .02)

    def test_one_step_request_represents_all_substeps_and_reads_native_clock(self):
        self.physics.step(.02)
        self.physics._native.request.assert_called_once_with('step', dict(dt=.02))
        self.assertEqual(self.physics.sequence, 1)
        self.assertEqual(self.physics.time, .02)
        np.testing.assert_allclose(self.physics.positions, [.05])

    def test_slew_sends_one_gravity_estimate_and_rust_advances_targets(self):
        gravity = Mock(return_value={'left_finger_joint': .5})
        self.physics._kinematics = SimpleNamespace(gravity_torques=gravity)
        self.physics.step_position_slew([.15], [.04], .02)
        self.physics._native.request.assert_called_once_with('slew',
            dict(targets=[.15], rates=[.04], dt=.02, torque=[.5]))
        gravity.assert_called_once()
        np.testing.assert_allclose(self.physics.commanded, [.1])

    def test_command_and_gains_do_not_change_measured_positions(self):
        targets = dict(commanded=[.15], motor_targets=[.15])
        self.physics._native.request.return_value = targets
        self.physics.command({'left_finger_joint': .15})
        np.testing.assert_allclose(self.physics.positions, [.05])
        self.physics.set_gains([100.], [2.], [10.])
        np.testing.assert_allclose(self.physics.kp, [100.])
        np.testing.assert_allclose(self.physics.positions, [.05])

    def test_object_poses_exist_only_on_reset_and_validate_before_native_mutation(self):
        self.physics.environment_document=dict(objects=[dict(id='block',motion='dynamic'),dict(id='table',motion='fixed')])
        pose=np.eye(4);pose[2,3]=.74
        self.physics.reset(object_poses={'block':pose})
        self.physics._native.request.assert_called_once_with('reset',dict(base_yaw=0.,object_poses={'block':pose.tolist()}))
        for objects in ({'table':pose},{'unknown':pose},{'block':np.ones((4,4))},{'block':np.full((4,4),float('nan'))}):
            self.physics._native.request.reset_mock()
            with self.assertRaises(ValueError):self.physics.reset(object_poses=objects)
            self.physics._native.request.assert_not_called()

    def reported_profile(self):
        return dict(schema='dorobot.post-state-measurement.v1',
            source='nexus-c94e14b-host-serial-kinematics-post-state-v1',
            phase='post-integrate-and-final-velocity-solve', velocity_frame='world',
            linear_velocity_point='center-of-mass; upstream solver convention',physics_mutated=False)

    def test_absent_profile_stays_unreported_and_does_not_relabel_input(self):
        original=copy.deepcopy(self.snapshot)
        self.physics.identity={'id':'dimforge.nexus'}
        self.physics._snapshot(self.snapshot)
        self.assertEqual(self.physics.measurement,
            dict(schema='dorobot.native-measurement-unreported.v1',reported=False))
        self.assertEqual(self.physics.identity['measurement'],self.physics.measurement)
        self.assertEqual(self.snapshot,original)
        self.assertNotIn('source',self.physics.measurement)
        self.assertNotIn('phase',self.physics.measurement)

    def test_reported_profile_is_detached_and_visible_in_identity(self):
        del self.physics.measurement
        self.physics.identity={'id':'dimforge.nexus'}
        incoming=copy.deepcopy(self.snapshot);incoming['measurement']=self.reported_profile()
        self.physics._snapshot(incoming)
        self.assertEqual(self.physics.identity['measurement'],self.reported_profile())
        incoming['measurement']['source']='mutated-by-caller'
        self.assertEqual(self.physics.measurement,self.reported_profile())
        self.physics.identity['measurement']['source']='identity-mutated'
        self.assertEqual(self.physics.measurement,self.reported_profile())

    def test_profile_cannot_silently_upgrade_or_disappear_in_one_session(self):
        upgraded=copy.deepcopy(self.snapshot);upgraded['measurement']=self.reported_profile()
        with self.assertRaisesRegex(RuntimeError,'changed within'):
            self.physics._snapshot(upgraded)
        del self.physics.measurement
        self.physics._snapshot(upgraded)
        with self.assertRaisesRegex(RuntimeError,'changed within'):
            self.physics._snapshot(self.snapshot)

    def test_engine_and_snapshot_profile_disagreement_is_rejected(self):
        del self.physics.measurement
        self.physics.identity={'measurement':self.reported_profile()}
        with self.assertRaisesRegex(RuntimeError,'engine and snapshot'):
            self.physics._snapshot(self.snapshot)

    def test_unknown_or_malformed_profile_is_rejected_without_mutation(self):
        from nexus_physics import native_measurement_profile
        for profile in ({},[],{'source':'post'},dict(self.reported_profile(),physics_mutated=0),
                        dict(self.reported_profile(),phase='pre-step'),
                        dict(self.reported_profile(),extra='unversioned')):
            before=copy.deepcopy(profile)
            with self.assertRaisesRegex(RuntimeError,'Unknown or malformed'):
                native_measurement_profile(profile)
            self.assertEqual(profile,before)


if __name__ == '__main__':
    unittest.main()
