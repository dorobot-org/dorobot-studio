"""Portable variant selection and historical dataset compatibility; no device required."""
import unittest
from unittest.mock import Mock, patch

import native_collision_build as build
from native_simulation import (PROTOCOL, NativeSimulation, NativeValidationError, NativeObservationStopped,
                              SOLVER_OBSERVATION_SCHEMA, OBSERVATION_TERMINAL_EVIDENCE, _check_observation_result)
from physics_contract import CONTACT_VARIANT, normalize_physics_contract, physics_contract, require_physics_contract


class ContactPhysicsContracts(unittest.TestCase):
    def test_numerical_identity_is_explicit_and_fixed_only(self):
        old = physics_contract()
        new = physics_contract(variant=CONTACT_VARIANT)
        self.assertNotEqual(new, old)
        self.assertEqual(new, normalize_physics_contract(new))
        for original in (old, physics_contract(legacy=True), None):
            with self.assertRaises(ValueError):
                require_physics_contract(original, new)
        with self.assertRaises(ValueError):
            physics_contract('floating', variant=CONTACT_VARIANT)
        forged = {**new, 'engine': {**new['engine'], 'collision_patch_sha256': '0' * 64}}
        with self.assertRaises(ValueError):
            normalize_physics_contract(forged)

    def test_unknown_or_stale_variant_never_spawns_original_binary(self):
        with patch('native_simulation.subprocess.Popen') as spawn, patch.object(build, 'current', return_value=False):
            with self.assertRaises(ValueError):
                NativeSimulation(variant='unknown')
            with self.assertRaises(RuntimeError):
                NativeSimulation(variant=CONTACT_VARIANT)
            with self.assertRaises(ValueError):
                NativeSimulation(variant=CONTACT_VARIANT, _command=['other'])
            spawn.assert_not_called()

    def test_variant_mismatch_is_rejected_before_any_pipe_write(self):
        owner = Mock()
        owner._physics_build = None
        with self.assertRaises(NativeValidationError):
            NativeSimulation.request(owner, 'init', {'physics_build': build.required_physics_build()})
        owner._requests.put_nowait.assert_not_called()
        owner._physics_build = build.required_physics_build()
        with self.assertRaises(NativeValidationError):
            NativeSimulation.request(owner, 'init', {})
        owner._requests.put_nowait.assert_not_called()
        owner._physics_build_verified = False
        owner.request.return_value = {'physics_build': None}
        with self.assertRaises(RuntimeError):
            NativeSimulation.request(owner, 'init', {'physics_build': owner._physics_build})
        owner.request.assert_called_once_with('physics_build', timeout=None)
        owner._abort.assert_called_once()
        owner._requests.put_nowait.assert_not_called()

    def test_observer_requires_compiled_capability_and_explicit_session(self):
        owner = Mock()
        spec = dict(schema=SOLVER_OBSERVATION_SCHEMA)
        owner._physics_build = None
        with self.assertRaises(NativeValidationError):
            NativeSimulation.request(owner, 'solver_observation_info', spec)
        owner._physics_build = build.required_physics_build()
        owner._observation_verified = False
        with self.assertRaises(NativeValidationError):
            NativeSimulation.request(owner, 'slew_observed', {'observation': {'schema': 'old'}})
        owner.request.assert_not_called()
        owner.request.return_value = dict(schema='dorobot.nexus-solver-observation.v1', backend='webgpu',
                                          max_steps=8, physics_build=owner._physics_build)
        with self.assertRaises(RuntimeError):
            NativeSimulation.request(owner, 'slew_observed', {'observation': spec})
        owner.request.assert_called_once_with('solver_observation_capability', timeout=None)
        owner._abort.assert_called_once()

        owner.request.return_value['schema'] = SOLVER_OBSERVATION_SCHEMA
        with self.assertRaises(RuntimeError):
            NativeSimulation.request(owner, 'slew_observed', {'observation': spec})
        owner._requests.put_nowait.assert_not_called()
        owner.request.return_value['terminal_evidence']=OBSERVATION_TERMINAL_EVIDENCE
        with self.assertRaises(RuntimeError):
            NativeSimulation.request(owner, 'slew_observed', {'observation': spec})
        owner._requests.put_nowait.assert_not_called()

    def observation(self, executed, observed, terminal):
        return dict(schema=SOLVER_OBSERVATION_SCHEMA, requested_substeps=8, executed_substeps=executed,
                    observed_substeps=observed, start_tick=8, last_completed_physics_tick=8+executed,
                    substeps=[{'tick': 9+i} for i in range(observed)], buffer_descriptors=[],
                    snapshot=None if terminal else {}, complete=not terminal, owner_invalidated=terminal,
                    stopped={'tick': 8+executed, 'phase': 'read_solver_rows', 'reason': 'invalid row'} if terminal else None)

    def test_only_a_complete_contiguous_interval_is_accepted_on_success(self):
        _check_observation_result(self.observation(8, 8, False))
        for invalid in (self.observation(3, 2, True), self.observation(8, 7, False),
                        {**self.observation(8, 8, False), 'substeps': [{'tick': 9}]*8}):
            with self.assertRaises(RuntimeError):
                _check_observation_result(invalid)

    def test_terminal_runtime_error_retains_all_verified_samples_and_closes_owner(self):
        for executed, observed in [(0, 0), (1, 0), (3, 2), (3, 3), (8, 8)]:
            result=self.observation(executed, observed, True)
            owner=Mock()
            owner._id=0
            owner._physics_build=build.required_physics_build()
            owner._observation_verified=True
            owner._responses.get.return_value=({'protocol': PROTOCOL, 'id': 1, 'ok': False,
                'error': {'kind': 'runtime', 'message': 'stopped', 'observation': result}}, None)
            with self.assertRaises(NativeObservationStopped) as error:
                NativeSimulation.request(owner, 'slew_observed', {'observation': {'schema': SOLVER_OBSERVATION_SCHEMA}})
            self.assertIs(error.exception.result, result)
            owner._abort.assert_called_once()
            owner._responses.get.assert_called_once()
            owner._requests.put_nowait.assert_called_once()
            owner.request.assert_not_called()

    def test_terminal_clock_and_evidence_cannot_invent_a_missing_sample(self):
        base=self.observation(3, 2, True)
        for invalid in ({**base, 'observed_substeps': 3}, {**base, 'last_completed_physics_tick': 22},
                        {**base, 'snapshot': {}}, {**base, 'owner_invalidated': False},
                        {**base, 'stopped': {**base['stopped'], 'tick': 12}}):
            with self.assertRaises(RuntimeError):
                _check_observation_result(invalid, terminal=True)
        stopped={**base['stopped'], 'tick': 12, 'failed_step_completion_unconfirmed': True}
        _check_observation_result({**base, 'stopped': stopped}, terminal=True)


if __name__ == '__main__':
    unittest.main()
