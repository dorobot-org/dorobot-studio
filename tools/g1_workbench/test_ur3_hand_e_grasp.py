"""CPU scoring/controller contracts using real prepared Hand-E kinematics.

Synthetic endpoints test rejection/continuity logic, not physical qualification.
The tests allocate no engine, renderer, service or graphics device.
"""
from copy import deepcopy
import json
from pathlib import Path
from types import SimpleNamespace
import unittest

import numpy as np

from environment_runtime import object_matrix
from pose_ik import solve_pose
from ur3_hand_e_adapter import ASSEMBLY_SHA256
from ur3_hand_e_core import HandERuntimeModel
from ur3_hand_e_grasp import (ACTIVE_FINGERS, CONTROL_DT, HandEBlockEvaluator,
                             HandEBlockTeacher, observation_context, task_contract)
from ur3_hand_e_model import ACTION_NAMES, PHYSICAL_NAMES, HandECandidateModel

ROOT = Path(__file__).resolve().parents[2]
ASSET = ROOT/'tmp/ur3-hande-product/qualification/a'/ASSEMBLY_SHA256
FORMAL = ROOT/'tmp/ur3-qualification/hand-e-prototype/contact-cpu/layout-v3-finite/load-left/synchronized-v1/formal-native-import/C1'


class Endpoints:
    """Explicit measured-state fixture; no controller pretends to be physics."""
    def __init__(self, prepared):
        self.environment = json.loads((FORMAL/'scene.json').read_text(encoding='utf-8'))
        home = json.loads((FORMAL/'home.json').read_text(encoding='utf-8'))
        self.robot_model = HandERuntimeModel(prepared, home_action=home['home_action14'],
            action_rates=[.9]*12+[.07,.07], environment_roles=home['roles'])
        self.names = list(reversed(PHYSICAL_NAMES))
        q = self.robot_model.prepared.targets(self.robot_model.home_action)
        self.time, self.sequence = 0., 0
        self.physics = SimpleNamespace(base_mode='fixed', positions=np.array([q[n] for n in self.names]),
            commanded=np.array([q[n] for n in self.names]), velocities=np.zeros(16),
            world_from_objects={o['id']: object_matrix(o) for o in self.environment['objects']})
        self.tcp = self.robot_model.adapter.kinematics.forward(q, 'left_task_contact')[0]
        self.physics.tcp_forward = lambda side: self.tcp.copy()
        self.physics.diagnostic_contacts = self.contacts
        self.physics.diagnostic_geometry = self.geometry
        self.contact_links = []
        self.gap = .001
        self.stale_contacts = False
        self.stale_geometry = False
        self.ik_calls = []
        self.ik_pose = self.ik
        self.environment_contract = __import__('environment_catalog').environment_contract(self.environment)
        self.reset_calls = []

    def action(self):
        return np.asarray(self.robot_model.logical(self.names, self.physics.commanded), dtype=np.float32)

    def contacts(self):
        return dict(available=True, sample_valid=True, source='nexus-debug-contact-impulses',
            sim_time=self.time - (CONTROL_DT if self.stale_contacts else 0.),
            sample_substep_ending_time=self.time, sample_substep_seconds=.0025,
            normal_contacts=[dict(link=n, other_object_id='cube', normal_impulse=.005) for n in self.contact_links])

    def geometry(self, links, object_id):
        return dict(available=True, source='parry-current-native-collision-proxy-sat-f64',
            signed_metric='negative_convex_mtd_positive_separating_axis_gap',
            sim_time=self.time, sequence=self.sequence - int(self.stale_geometry),
            pairs=[dict(link=n, object_id=object_id, signed_distance_m=self.gap,
                        world_from_link=self.tcp.tolist(),
                        world_from_object=self.physics.world_from_objects[object_id].tolist()) for n in links])

    def reset(self, **values):
        self.reset_calls.append(deepcopy(values))
        self.time,self.sequence=0.,0
        q=values['joint_positions']
        self.physics.positions=np.asarray([q[n] for n in self.names])
        self.physics.commanded=self.physics.positions.copy()
        for name,pose in values.get('object_poses',{}).items():
            self.physics.world_from_objects[name]=np.asarray(pose,dtype=float)

    def measure(self, point, *, bilateral=False, open_jaws=True, skip=1):
        self.sequence += skip
        self.time = self.sequence * CONTROL_DT
        self.physics.world_from_objects['cube'][:3, 3] = point
        targets = self.robot_model.prepared.targets([*self.robot_model.home_action[:12], .05 if open_jaws else .025, .05])
        self.physics.positions = np.asarray([targets[n] for n in self.names])
        self.contact_links = list(ACTIVE_FINGERS) if bilateral else []
        self.tcp[:3, 3] = np.asarray(point) + [0., 0., .0825] if open_jaws else point

    def ik(self, side, point, rotation):
        self.ik_calls.append((side, np.asarray(point).copy(), np.asarray(rotation).copy()))
        q = dict(zip(self.names, self.physics.positions))
        names, link, local = self.robot_model.arm(side)
        solution = solve_pose(self.robot_model.adapter.kinematics, q, link, names,
            [self.robot_model.adapter.bounds[n] for n in names], point, rotation, local_point=local)
        if solution.position_error > .001 or solution.rotation_error > .01:
            raise ValueError('CPU test IK failed to reach the actual measured target')
        return solution.joints


@unittest.skipUnless((ASSET/'assembly.json').is_file() and (FORMAL/'scene.json').is_file(),
                     'Explicit 9bfd prepared assets and frozen qualification bench required')
class HandEBlockContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.prepared = HandECandidateModel(ASSET)

    def setUp(self):
        self.sim = Endpoints(self.prepared)
        self.task = task_contract(self.sim)
        self.context = observation_context(self.sim, self.task)

    def evaluator(self):
        return HandEBlockEvaluator(self.sim, self.task, self.context)

    def qualify_lift(self, evaluator):
        initial = np.asarray(self.context['initial_object_pose'])[:3, 3]
        for _ in range(30):
            self.sim.measure(initial + [0., 0., .0825], bilateral=True, open_jaws=False)
            result = evaluator.update()
        self.assertTrue(result['lift_verified'])

    def test_passive_context_exact_morphology_and_no_mutation(self):
        before = deepcopy(self.sim.physics.world_from_objects)
        np.testing.assert_allclose(self.context['placement_center'], [.2, 0., .7925], rtol=0., atol=1e-12)
        self.assertEqual(self.sim.ik_calls, [])
        for name in before:
            np.testing.assert_array_equal(before[name], self.sim.physics.world_from_objects[name])
        for key, value in [('model_sha256', 'legacy-g1'), ('side', 'right')]:
            task = deepcopy(self.task)
            task[key] = value
            with self.assertRaises(ValueError):
                observation_context(self.sim, task)
        forged = deepcopy(self.context)
        forged['placement_center'][0] += .02
        with self.assertRaisesRegex(ValueError, 'actual initial'):
            HandEBlockEvaluator(self.sim, self.task, forged)

    def test_time_and_placement_alone_cannot_qualify_lift(self):
        evaluator = self.evaluator()
        for _ in range(50):
            self.sim.measure(self.context['placement_center'])
            result = evaluator.update()
        self.assertIsNone(result['success'])
        self.assertFalse(result['lift_verified'])
        self.assertEqual(result['placement_endpoints'], 0)

    def test_success_requires_bilateral_lift_then_release_retreat_and_stability(self):
        evaluator = self.evaluator()
        self.qualify_lift(evaluator)
        for _ in range(25):
            self.sim.measure(self.context['placement_center'], bilateral=True, open_jaws=False)
            result = evaluator.update()
        self.assertFalse(result['released'])
        self.assertIsNone(result['success'])
        # The falling/placing endpoint has nonzero difference velocity and cannot count.
        for _ in range(26):
            self.sim.measure(self.context['placement_center'])
            result = evaluator.update()
        self.assertTrue(result['success'])
        self.assertFalse(result['support_impulse_verified'])
        self.assertEqual(result['placement_endpoints'], 25)
        self.assertEqual(evaluator.update(), result)  # duplicate cannot add evidence
        self.sim.measure([.3, 0., .7925])
        self.assertIsNone(evaluator.update()['success'])  # moved object revokes current success

    def test_skipped_ticks_break_hold_and_reset_is_rejected(self):
        evaluator = self.evaluator()
        high = np.asarray(self.context['initial_object_pose'])[:3, 3] + [0., 0., .0825]
        for _ in range(29):
            self.sim.measure(high, bilateral=True, open_jaws=False)
            evaluator.update()
        self.sim.measure(high, bilateral=True, open_jaws=False, skip=2)
        result = evaluator.update()
        self.assertTrue(result['score_sample_gap'])
        self.assertFalse(result['lift_verified'])
        self.sim.time, self.sim.sequence = 0., 0
        with self.assertRaisesRegex(ValueError, 'reset'):
            evaluator.update()

    def test_stale_diagnostics_and_geometry_penetration_fail(self):
        for field in ('stale_contacts', 'stale_geometry'):
            with self.subTest(field=field):
                self.setUp()
                evaluator = self.evaluator()
                self.sim.measure(self.context['placement_center'])
                setattr(self.sim, field, True)
                with self.assertRaises(ValueError):
                    evaluator.update()
        self.setUp()
        evaluator = self.evaluator()
        self.sim.measure(self.context['placement_center'])
        self.sim.gap = -.0021
        result = evaluator.update()
        self.assertTrue(result['done'])
        self.assertFalse(result['success'])

    def test_teacher_replans_real_ik_from_shifted_observed_cube_without_object_writes(self):
        shifted = np.asarray(self.context['initial_object_pose']).copy()
        shifted[0, 3] += .003
        shifted[1, 3] += .002
        self.sim.physics.world_from_objects['cube'] = shifted
        context = observation_context(self.sim, self.task)
        before = shifted.copy()
        teacher = HandEBlockTeacher(self.sim, self.task, context)
        result = teacher.update()
        self.assertFalse(result['done'], result.get('reason'))
        self.assertEqual(result['phase'], 'settle')
        np.testing.assert_allclose(self.sim.ik_calls[0][1], shifted[:3, 3] + [0., 0., .0825])
        np.testing.assert_array_equal(self.sim.physics.world_from_objects['cube'], before)
        self.assertEqual((self.sim.time, self.sim.sequence), (0., 0))
        self.assertEqual(len(result['action']), 14)
        self.assertEqual(result['action'][13], .05)  # no float32 out-of-bounds opening
        np.testing.assert_array_equal(result['action'][6:12], self.sim.action()[6:12])
        self.assertEqual(teacher.update(), result)
        self.assertEqual(len(self.sim.ik_calls), 1)
        # A changed measured pose after startup drives fresh descend IK.
        point = shifted[:3, 3].copy() + [.001, -.001, 0.]
        for _ in range(20):
            self.sim.measure(point)
            result = teacher.update()
        self.assertEqual(result['phase'], 'descend', result.get('reason'))
        np.testing.assert_allclose(self.sim.ik_calls[-1][1], point)
        self.assertEqual(len(self.sim.ik_calls), 2)

    def test_closed_loop_guard_failure_never_emits_a_success_or_extra_command(self):
        teacher = HandEBlockTeacher(self.sim, self.task, self.context)
        result = teacher.update()
        self.assertEqual(result['phase'], 'settle')
        for _ in range(72):
            self.sim.measure(self.context['placement_center'])
            # A stuck physical TCP cannot pass the settle reach guard.
            self.sim.tcp[:3, 3] = [0., 0., 1.]
            result = teacher.update()
            if result['done']:
                break
        self.assertTrue(result['done'])
        self.assertFalse(result['success'])
        self.assertNotIn('action', result)
        self.assertIn('guard did not pass', result['reason'])

    def test_invalid_action_failure_is_latched(self):
        evaluator = self.evaluator()
        self.sim.measure(self.context['placement_center'])
        self.assertFalse(evaluator.update(valid_action=False)['success'])
        self.sim.measure(self.context['placement_center'])
        result = evaluator.update(valid_action=True)
        self.assertTrue(result['done'])
        self.assertFalse(result['success'])


if __name__ == '__main__':
    unittest.main()
