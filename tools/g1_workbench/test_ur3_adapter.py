"""Morphology and calibration boundaries; native dynamics evidence is separate."""
import copy
import unittest
import numpy as np

from robot_profiles import UR3_ID, get_profile
from ur3_model import OUTPUT, arm_probe_model
from ur3_sensors import candidate_contract, measured_optical_poses


class SensorContract(unittest.TestCase):
    def test_external_camera_and_wrist_cameras_have_explicit_distinct_parent_poses(self):
        contract = candidate_contract()
        self.assertFalse(contract['qualified'])
        self.assertEqual(contract['cameras']['head']['parent'],'simulation_world')
        parents = {name: np.eye(4) for name in ('simulation_world','left_tool0','right_tool0')}
        poses = measured_optical_poses(parents,contract)
        self.assertEqual(set(poses),{'head','left_wrist','right_wrist'})
        for name in poses:
            np.testing.assert_allclose(poses[name][:3,3],contract['cameras'][name]['position'])
        # Move only one measured wrist: external/other wrist observations stay
        # fixed. This guards accidental binding to the user's orbit camera.
        moved = copy.deepcopy(parents); moved['left_tool0'][0,3] = .2
        moved_poses = measured_optical_poses(moved,contract)
        np.testing.assert_allclose(moved_poses['head'],poses['head'])
        np.testing.assert_allclose(moved_poses['right_wrist'],poses['right_wrist'])
        np.testing.assert_allclose(moved_poses['left_wrist'][:3,3]-poses['left_wrist'][:3,3],[.2,0,0])
        # The external optical axis looks down toward the central work surface.
        self.assertLess(poses['head'][2,2],0.)

    def test_unavailable_profile_cannot_inherit_probe_or_camera_readiness(self):
        profile = get_profile(UR3_ID)
        self.assertFalse(profile['available'])
        self.assertFalse(profile['complete_assembly_ready'])
        self.assertFalse(profile['sensor_candidate_qualified'])
        self.assertEqual(profile['action_dimension'],14)

    def test_invalid_parent_pose_rejected_without_mutating_snapshot(self):
        parents = {name: np.eye(4) for name in ('simulation_world','left_tool0','right_tool0')}
        parents['left_tool0'][0,0] = 2.
        original = copy.deepcopy(parents)
        with self.assertRaisesRegex(ValueError,'measured rigid'):
            measured_optical_poses(parents)
        for key in parents:
            np.testing.assert_array_equal(parents[key],original[key])


@unittest.skipUnless((OUTPUT/'prepared.json').is_file(),'Prepared UR3 cache is optional')
class ArmModel(unittest.TestCase):
    def test_probe_is_12_axis_and_never_the_complete_14_action_profile(self):
        model = arm_probe_model()
        self.assertEqual(len(model.controller),12)
        self.assertEqual(model.contract['action_dimension'],12)
        self.assertEqual(model.contract['complete_profile_action_dimension'],14)
        self.assertEqual(model.profile,'dual-ur3-arms-probe-v1')
        self.assertEqual(len(model.arm('left')[0]),6)
        self.assertEqual(model.arm('left')[1],'left_tool0')
        self.assertNotIn('gripper',model.contract['action_names'])
        self.assertEqual(arm_probe_model().digest,model.digest)


if __name__ == '__main__': unittest.main()
