"""Policy boundary adaptation at actual actuator bounds; no engine/model."""
import copy
import unittest
from unittest.mock import patch
import numpy as np
from nexus_model import joint_limits,home_position
from policy_actions import project_policy_action,_limit_contract,SCHEMA
from simulation import Simulation,ACTION_NAMES


class PolicyActions(unittest.TestCase):
    def setUp(self):
        _limit_contract.cache_clear()
        self.action=np.asarray([home_position(n) for n in ACTION_NAMES[:14]]+[.015,.015])
    def tearDown(self):_limit_contract.cache_clear()

    def test_legal_targets_are_unchanged_and_all_returned_evidence_is_detached(self):
        before=self.action.copy();result=project_policy_action(self.action)
        np.testing.assert_array_equal(result['action'],self.action);np.testing.assert_array_equal(self.action,before)
        self.assertEqual(result['projection']['schema'],SCHEMA);self.assertFalse(result['projection']['clipped'])
        self.assertEqual(result['projection']['max_abs_delta'],0.);self.assertEqual(result['projection']['clipped_indices'],[])
        result['action'][0]=999.;self.assertNotEqual(result['projection']['bounded_action'][0],999.)
        self.assertEqual(project_policy_action(before)['action'],before.tolist())

    def test_float32_boundary_and_one_micrometre_gripper_overshoot_execute_without_weakening_manual_command(self):
        canonical=joint_limits();action=self.action.astype(np.float32)
        action[0]=canonical[ACTION_NAMES[0]][0];action[14]=.024501
        original=action.copy();result=project_policy_action(action)
        self.assertEqual(result['projection']['clipped_indices'],[0,14]);self.assertGreater(result['projection']['max_abs_delta'],0.)
        np.testing.assert_array_equal(action,original)
        sim=Simulation.__new__(Simulation);sim.names=list(canonical);sim.ranges=np.asarray(list(canonical.values()));sim.goal=np.asarray([home_position(n) for n in sim.names])
        with self.assertRaises(ValueError):sim.apply_action(action)
        sim.apply_action(result['action'])
        self.assertEqual(sim.goal[sim.names.index(ACTION_NAMES[0])],canonical[ACTION_NAMES[0]][0])
        self.assertEqual(sim.goal[sim.names.index('left_dex1_finger_joint_1')],.0245)
        self.assertEqual(sim.goal[sim.names.index('left_dex1_finger_joint_2')],.0245)

    def test_gripper_limits_intersect_both_fingers_and_cache_cannot_be_mutated(self):
        canonical=copy.deepcopy(joint_limits());canonical['left_dex1_finger_joint_1']=[-.01,.03];canonical['left_dex1_finger_joint_2']=[-.015,.02]
        with patch('nexus_model.joint_limits',return_value=canonical):
            action=self.action.copy();action[14]=.021;result=project_policy_action(action)
            self.assertEqual(result['action'][14],.02)
            self.assertAlmostEqual(result['projection']['max_range_fraction'],.001/.03)
            contract=_limit_contract()
            with self.assertRaises(TypeError):contract[0][0]=999.

    def test_sanity_envelope_includes_exact_one_span_but_rejects_extreme_finite_predictions(self):
        lower,upper=map(np.asarray,_limit_contract());span=upper-lower
        at_edge=upper+span;result=project_policy_action(at_edge)
        np.testing.assert_array_equal(result['action'],upper);self.assertAlmostEqual(result['projection']['max_range_fraction'],1.)
        for value in (at_edge+1e-6*span,np.full(16,1e100),lower-span-1e-6*span):
            with self.assertRaisesRegex(ValueError,'sanity envelope'):project_policy_action(value)

    def test_invalid_types_shapes_and_nonfinite_values_are_rejected(self):
        malformed=[0.,None,[0.]*15,[[0.] for _ in range(16)],['0.']*16,[True]*16,np.zeros(16,dtype=bool)]
        for value in (float('nan'),float('inf'),float('-inf')):
            action=self.action.copy();action[0]=value;malformed.append(action)
        for action in malformed:
            with self.subTest(action_type=type(action)):
                with self.assertRaises(ValueError):project_policy_action(action)


if __name__=='__main__':unittest.main()
