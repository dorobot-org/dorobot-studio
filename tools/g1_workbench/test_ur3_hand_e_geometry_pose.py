"""Synthetic measured-pose rejection, without prepared assets, engine or GPU."""
from copy import deepcopy
import importlib.util
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

from data_quality import validate_measured_pose
from ur3_hand_e_grasp import FINGERS, HandEBlockEvaluator, HandEBlockTeacher


def quaternion_matrix(scale):
    # Mat3::from_quat-style quadratic conversion, deliberately without unit
    # normalization. A 3.4e-6 quaternion scale error yields Gram error ~1.36e-5.
    q = np.asarray([0., np.sqrt(.5), 0., np.sqrt(.5)], dtype=np.float32) * np.float32(scale)
    x, y, z, w = q
    pose = np.eye(4)
    pose[:3, :3] = [[1-2*(y*y+z*z), 2*(x*y-z*w), 2*(x*z+y*w)],
                   [2*(x*y+z*w), 1-2*(x*x+z*z), 2*(y*z-x*w)],
                   [2*(x*z-y*w), 2*(y*z+x*w), 1-2*(x*x+y*y)]]
    return pose.tolist()


def evaluator_fixture(pose=None):
    pose = np.eye(4).tolist() if pose is None else pose
    samples = {obj: dict(available=True, source='parry-current-native-collision-proxy-sat-f64',
        signed_metric='negative_convex_mtd_positive_separating_axis_gap', sim_time=.4, sequence=20,
        pairs=[dict(link=link, object_id=obj, signed_distance_m=.001,
                    world_from_link=deepcopy(pose), world_from_object=deepcopy(pose)) for link in FINGERS])
        for obj in ('cube', 'table')}
    physics = SimpleNamespace(diagnostic_geometry=lambda links,obj: deepcopy(samples[obj]),
                              diagnostic_contacts=Mock(side_effect=AssertionError('Scoring must not continue')))
    sim = SimpleNamespace(time=.4, sequence=20, physics=physics)
    evaluator = object.__new__(HandEBlockEvaluator)
    evaluator.sim, evaluator.task = sim, {}
    evaluator.previous_time, evaluator.previous_sequence, evaluator.started = .4, 20, 0.
    evaluator.geometry_tick = evaluator.geometry_quality = evaluator.last = None
    evaluator.minimum_signed_distance = float('inf')
    evaluator.geometry_violation = False
    return evaluator, samples


class HandEMeasuredGeometryPoses(unittest.TestCase):
    def test_identity_and_near_float32_unit_rotation_are_valid_without_mutation(self):
        for pose in (np.eye(4).tolist(), quaternion_matrix(1.)):
            evaluator, samples = evaluator_fixture(pose)
            before = deepcopy(samples)
            with patch('ur3_hand_e_grasp._identity'):
                result = evaluator.update()
            self.assertTrue(result['geometry_quality']['quality_valid'])
            self.assertIsNone(result['success'])
            self.assertEqual(samples,before)
            self.assertEqual(evaluator.geometry_quality['native_samples'],before)

    def test_reported_nonunit_quaternion_matrix_is_rejected_before_score_or_action(self):
        pose = quaternion_matrix(1.+3.4e-6)
        rotation = np.asarray(pose)[:3,:3]
        error = np.max(np.abs(rotation.T@rotation-np.eye(3)))
        self.assertGreater(error,1.3e-5)
        self.assertLess(error,1.4e-5)
        evaluator, samples = evaluator_fixture()
        samples['cube']['pairs'][0]['world_from_link'] = pose
        teacher = object.__new__(HandEBlockTeacher)
        teacher.sim, teacher.evaluator = evaluator.sim, evaluator
        teacher.last_tick = teacher.last = None
        teacher._enter = Mock(side_effect=AssertionError('No command planning on invalid geometry'))
        with patch('ur3_hand_e_grasp._identity'), self.assertRaisesRegex(ValueError,'orthonormal'):
            teacher.update()
        self.assertIsNone(teacher.last)
        self.assertIsNone(evaluator.geometry_quality)
        self.assertIsNone(evaluator.geometry_tick)
        self.assertEqual(evaluator.minimum_signed_distance,float('inf'))
        teacher._enter.assert_not_called()
        evaluator.sim.physics.diagnostic_contacts.assert_not_called()

    def test_every_native_pair_and_both_pose_fields_use_the_offline_gate(self):
        for obj in ('cube','table'):
            for index in range(4):
                for field in ('world_from_link','world_from_object'):
                    evaluator, samples = evaluator_fixture()
                    samples[obj]['pairs'][index][field] = quaternion_matrix(1.+3.4e-6)
                    with self.subTest(object_id=obj,index=index,field=field):
                        with self.assertRaisesRegex(ValueError,'orthonormal'):
                            evaluator._geometry()
                        self.assertIsNone(evaluator.geometry_quality)
                        self.assertIsNone(evaluator.geometry_tick)

    def test_invalid_poses_fail_with_the_same_public_validation_error(self):
        for defect in ('missing','nonfinite','shear','reflection','gross-quaternion','boolean','homogeneous'):
            evaluator, samples = evaluator_fixture()
            pair = samples['table']['pairs'][-1]
            if defect=='missing': pair.pop('world_from_object')
            elif defect=='nonfinite': pair['world_from_object'][0][3] = float('nan')
            elif defect=='shear': pair['world_from_object'][0][1] = .01
            elif defect=='reflection': pair['world_from_object'][0][0] = -1.
            elif defect=='gross-quaternion': pair['world_from_object'] = quaternion_matrix(2.)
            elif defect=='boolean': pair['world_from_object'][0][0] = True
            else: pair['world_from_object'][3][0] = 1e-7
            with self.subTest(defect=defect):
                with self.assertRaises(ValueError) as offline:
                    validate_measured_pose(pair.get('world_from_object'),'UR3 measured object pose')
                with self.assertRaises(ValueError) as live:
                    evaluator._geometry()
                self.assertEqual(str(live.exception),str(offline.exception))
                self.assertIsNone(evaluator.geometry_quality)
                self.assertIsNone(evaluator.geometry_tick)


class HandEMatrixCapturedPoseGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        runner = Path(__file__).resolve().parents[2]/'tmp/ur3-hande-product/block-teacher-matrix-02/qualify_matrix.py'
        spec = importlib.util.spec_from_file_location('ur3_matrix_capture_fixture',runner)
        cls.runner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.runner)

    def capture_fixture(self, captured_defect=False):
        evaluator, samples = evaluator_fixture()
        task = dict(workflow=dict(template_id='ur3-hande-block-left',
                                 success=dict(kind='pick-place',max_penetration_m=.002)))
        evaluator.task = task
        def capture():
            state = dict(sequence=evaluator.sim.sequence,sim_time=evaluator.sim.time,
                         task_diagnostics=deepcopy(evaluator.sim.task_diagnostics))
            if captured_defect:
                state['task_diagnostics']['geometry_quality']['native_samples']['table']['pairs'][3][
                    'world_from_object'] = quaternion_matrix(1.+3.4e-6)
            return state,{},{}
        evaluator.sim.capture = Mock(side_effect=capture)
        return evaluator,samples,task

    def test_current_endpoint_is_evaluated_without_action_before_capture(self):
        evaluator,samples,task = self.capture_fixture()
        with patch('ur3_hand_e_grasp._identity'), patch.object(evaluator,'update',wraps=evaluator.update) as measured:
            state,images,depths = self.runner.validated_capture(evaluator.sim,evaluator,task)
        measured.assert_called_once_with(evaluator.sim,force_score=True)
        evaluator.sim.capture.assert_called_once_with()
        self.assertTrue(state['task_diagnostics']['geometry_quality']['quality_valid'])
        self.assertEqual(state['task_diagnostics']['geometry_quality']['native_samples'],samples)
        self.assertEqual((evaluator.sim.sequence,evaluator.sim.time),(20,.4))

    def test_bad_live_or_captured_pair_pose_prevents_qualification_summary(self):
        for location in ('live','captured'):
            evaluator,samples,task = self.capture_fixture(captured_defect=location=='captured')
            if location=='live':
                samples['cube']['pairs'][0]['world_from_link'] = quaternion_matrix(1.+3.4e-6)
            qualification_summary=[]
            with self.subTest(location=location), patch('ur3_hand_e_grasp._identity'):
                with self.assertRaisesRegex(ValueError,'orthonormal'):
                    captured=self.runner.validated_capture(evaluator.sim,evaluator,task)
                    qualification_summary.append(dict(passed=True,state=captured[0]))
                self.assertEqual(qualification_summary,[])
                if location=='live':evaluator.sim.capture.assert_not_called()
                else:evaluator.sim.capture.assert_called_once_with()


if __name__=='__main__':
    unittest.main()
