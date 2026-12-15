"""Independent geometric/energy checks for the portable robot controller."""
import math
import unittest
import xml.etree.ElementTree as ET

import numpy as np

from kinematics import URDFKinematics
from nexus_model import home_position, joint_limits, scene_document
from spatial import (axis_rotation, rotation_from_rpy, rotation_from_wxyz,
                     rotation_vector, wxyz_from_rotation)


class SpatialTests(unittest.TestCase):
    def test_known_axes_and_half_turn(self):
        quarter = rotation_from_wxyz([math.sqrt(.5), 0, 0, math.sqrt(.5)])
        np.testing.assert_allclose(quarter @ [1, 0, 0], [0, 1, 0], atol=1e-14)
        for axis in np.eye(3):
            half = axis_rotation(axis, math.pi)
            np.testing.assert_allclose(rotation_from_wxyz(wxyz_from_rotation(half)), half, atol=1e-14)
            self.assertAlmostEqual(np.linalg.norm(rotation_vector(half)), math.pi)
        np.testing.assert_allclose(rotation_from_rpy([0, 0, math.pi/2]), quarter, atol=1e-14)

    def test_invalid_rotations_are_rejected(self):
        for value in (np.diag([1., 1., -1.]), np.eye(3)*2, np.full((3, 3), np.nan)):
            with self.assertRaises(ValueError):
                wxyz_from_rotation(value)
        with self.assertRaises(ValueError):
            rotation_from_wxyz([2, 0, 0, 0])


class KinematicsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.robot = URDFKinematics(scene_document())
        cls.limits = joint_limits()
        cls.home = {name: home_position(name) for name in cls.limits}

    def test_planar_arm_has_known_forward_pose_and_inverse(self):
        robot = URDFKinematics(ET.fromstring('''<robot name="two-link">
          <link name="world"/><link name="a"/><link name="b"/><link name="tip"/>
          <joint name="a" type="revolute"><parent link="world"/><child link="a"/><axis xyz="0 0 1"/></joint>
          <joint name="b" type="revolute"><parent link="a"/><child link="b"/><origin xyz="1 0 0"/><axis xyz="0 0 1"/></joint>
          <joint name="tip" type="fixed"><parent link="b"/><child link="tip"/><origin xyz="1 0 0"/></joint>
        </robot>'''))
        pose, _ = robot.forward({'a': math.pi/2, 'b': -math.pi/2}, 'tip')
        np.testing.assert_allclose(pose[:3, 3], [1, 1, 0], atol=1e-14)
        answer = robot.solve({'a': .2, 'b': .2}, 'tip', ['a', 'b'], [[-math.pi, math.pi]]*2,
                             [1, 1, 0], iterations=150)
        self.assertLess(answer.position_error, .0003)

    def test_g1_jacobians_match_finite_displacements(self):
        epsilon = 1e-6
        for side in ('left', 'right'):
            dofs = [name for name in self.limits if name.startswith(side) and 'finger' not in name
                    and any(part in name for part in ('shoulder', 'elbow', 'wrist'))]
            kwargs = dict(local_point=(.12, 0, 0), dofs=dofs)
            link = f'{side}_dex1_base_link'
            pose, jacobian = self.robot.forward(self.home, link, **kwargs)
            for index, name in enumerate(dofs):
                minus, plus = dict(self.home), dict(self.home)
                minus[name] -= epsilon
                plus[name] += epsilon
                before, _ = self.robot.forward(minus, link, **kwargs)
                after, _ = self.robot.forward(plus, link, **kwargs)
                linear = (after[:3, 3]-before[:3, 3])/(2*epsilon)
                angular = rotation_vector(after[:3, :3] @ before[:3, :3].T)/(2*epsilon)
                np.testing.assert_allclose(jacobian[:, index], np.r_[linear, angular], atol=2e-9)

    def test_static_holding_torque_matches_potential_energy_gradient(self):
        # Energy differentiation checks sign, world-axis orientation, link COMs,
        # and both prismatic fingers independently of the torque formula.
        def potential(joints):
            value = 0.
            for link, (mass, com) in self.robot.inertials.items():
                pose, _ = self.robot.forward(joints, link, local_point=com)
                value += mass*9.81*pose[2, 3]
            return value

        dofs = [name for name in self.limits if 'finger' in name or 'elbow' in name
                or 'shoulder_pitch' in name]
        for offset in (0., .13):
            joints = dict(self.home)
            joints['left_shoulder_roll_joint'] += offset
            joints['right_elbow_joint'] += offset
            torque = self.robot.gravity_torques(joints, dofs)
            for name in dofs:
                before, after = dict(joints), dict(joints)
                before[name] -= 1e-6
                after[name] += 1e-6
                derivative = (potential(after)-potential(before))/(2e-6)
                self.assertAlmostEqual(torque[name], derivative, delta=2e-7, msg=name)


if __name__ == '__main__':
    unittest.main()
