"""Spawn-boundary qualification tests; synthetic bytes, no model or native scene.

Only expensive bundle/asset validation is replaced with a fixture authority. The
production worker, launch proof verification, hashes and training checks run.
"""
import copy
import json
import multiprocessing as mp
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from assets import ROOT
from hand_e_adapters import _ISSUER, _Qualification
from ur3_hand_e_model import PROFILE_ID


def qualification_worker_fixture(pipe, root, checkpoint, device, task, scene, proof):
    """Execute the real worker gate in a fresh spawn interpreter."""
    import hand_e_adapters
    import policy_session
    spec = json.loads((Path(root)/'training-spec.json').read_text(encoding='utf-8'))
    def reconstruct(bundle_root, verified_spec, prepared, output):
        if Path(bundle_root) != Path(root) or verified_spec != spec:
            raise AssertionError('Child reconstructed a different fixture authority')
        return _Qualification(_ISSUER, root, spec['task'], prepared, output)
    def loader_reached(_):
        raise ValueError('QUALIFIED_CPU_LOADER_REACHED')
    with patch('train_bundle.verify_bundle', return_value=(spec, [], None)) as verify, \
            patch.object(hand_e_adapters, 'qualification_for_bundle', side_effect=reconstruct), \
            patch.object(hand_e_adapters, 'validate_task'), \
            patch('robot_contracts.require_hand_e_scene'), \
            patch.object(policy_session, 'validate_contract', return_value=('vla', spec['task'])), \
            patch.object(policy_session, 'resolve_robot_contract', return_value={'profile_id': PROFILE_ID}), \
            patch('robot_profiles.require_policy_profile', return_value={'fixture_runtime_assets': True}) as profile_gate, \
            patch.object(policy_session.traceback, 'print_exc'), \
            patch.dict(sys.modules, torch=SimpleNamespace(set_num_threads=loader_reached)):
        policy_session.worker(pipe, checkpoint, 'fixture-model', device, task, scene, proof)
        # An accepted launch must reconstruct the independently verified bundle.
        if proof is not None and verify.called:
            verify.assert_called_once_with(Path(root), return_prepared_model=True)
        if proof is None:profile_gate.assert_called_once_with(PROFILE_ID)
        else:profile_gate.assert_not_called()


class HandEQualificationLaunch(unittest.TestCase):
    def setUp(self):
        base = ROOT/'tmp/ur3-hande-inference/qualification-worker-tests'
        base.mkdir(parents=True, exist_ok=True)
        area = tempfile.TemporaryDirectory(dir=base)
        self.addCleanup(area.cleanup)
        self.root = Path(area.name)
        self.output = self.root/'qualification'
        self.checkpoint = self.output/'policy'
        self.checkpoint.mkdir(parents=True)
        self.task = dict(id='fixture', instruction='Observe the fixture.', robot_profile_id=PROFILE_ID)
        self.scene = dict(fixture_scene='prepared-scene-a')
        self.spec = dict(task=self.task, validation={'dataset_sha256': 'dataset-a'},
                         release_id='five-anchors', dataset_release_sha256='release-a')
        self.write(self.root/'training-spec.json', self.spec)
        self.write(self.root/'bundle-manifest.json', {'fixture': True})
        execution = dict(device='cpu')
        self.config = dict(kind='vla_train', device='cpu', steps=2, batch_size=1, microbatch_size=1,
                           data_root=str(self.root/'workbench-data'), output=str(self.output),
                           qualification_only=True, task_snapshot=self.task)
        self.summary = dict(requested_steps=2, completed_steps=2, training_step=2,
            batch_size=1, microbatch_size=1, samples=2, requested_samples=2, cancelled=False,
            checkpoint=str(self.checkpoint), execution=execution)
        self.manifest = dict(task=self.task, device='cpu', execution=execution, completed_steps=2,
            training_step=2, cancelled=False, dataset_sha256='dataset-a', dataset_release_id='five-anchors',
            dataset_release_sha256='release-a', training_recipe=dict(batch_size=1, microbatch_size=1,
                additional_steps=2, requested_samples=2))
        self.write(self.output/'config.json', self.config)
        self.write(self.output/'training-summary.json', self.summary)
        self.write(self.checkpoint/'g1-contract.json', self.manifest)
        self.metrics = [dict(step=i, lifetime_step=i, batch_size=1, microbatch_size=1,
                             loss=.1, gradient_norm=1., learning_rate=.0001) for i in (1, 2)]
        self.write(self.output/'metrics.json', self.metrics)
        (self.checkpoint/'model.safetensors').write_bytes(b'synthetic checkpoint bytes; never loaded')
        self.context = _Qualification(_ISSUER, self.root, self.task, None, self.output)

    @staticmethod
    def write(path, value):
        path.write_text(json.dumps(value), encoding='utf-8')

    def proof(self):
        with patch('hand_e_adapters.validate_task'), patch('robot_contracts.require_hand_e_scene'):
            return self.context.policy_launch_claims(self.checkpoint, self.task, self.scene, 'cpu')

    def child(self, proof, **changes):
        context = mp.get_context('spawn')
        parent, child = context.Pipe()
        params = dict(checkpoint=self.checkpoint, device='cpu', task=self.task, scene=self.scene)
        params.update(changes)
        process = context.Process(target=qualification_worker_fixture,
            args=(child, self.root, params['checkpoint'], params['device'], params['task'], params['scene'], proof))
        process.start()
        child.close()
        messages = []
        try:
            while parent.poll(20):
                value = parent.recv()
                messages.append(value)
                if value['kind'] == 'error':break
            self.assertTrue(messages and messages[-1]['kind'] == 'error', messages)
            return messages[-1]['error']
        finally:
            parent.close()
            process.join(5)
            if process.is_alive():process.terminate(); process.join(5)
            self.assertEqual(process.exitcode, 0)

    def test_valid_frozen_launch_reaches_cpu_loader_in_spawned_worker(self):
        self.assertEqual(self.child(self.proof()), 'QUALIFIED_CPU_LOADER_REACHED')

    def test_parent_passes_frozen_claims_to_the_production_worker(self):
        from policy_session import PolicySession, worker
        proof = self.proof()
        with patch('policy_session.validate_contract'), patch('hand_e_adapters.validate_task'), \
                patch('robot_contracts.require_hand_e_scene'), patch('policy_session.mp.get_context') as spawn, \
                patch('policy_session.resolve_robot_contract', return_value={'action_names': list(range(14))}), \
                patch('policy_session.threading.Thread'):
            spawn.return_value.Pipe.return_value = (SimpleNamespace(close=lambda: None), SimpleNamespace(close=lambda: None))
            session = PolicySession(self.checkpoint, 'fixture-model', 'cpu', self.task,
                expected_scene=self.scene, _adapter_qualification=self.context)
            call = spawn.return_value.Process.call_args
            self.assertIs(call.kwargs['target'], worker)
            self.assertEqual(call.kwargs['args'][-1], proof)
            self.assertEqual(session.status, 'loading')

    def test_hashes_cannot_replace_independent_bundle_and_release_validation(self):
        from hand_e_adapters import verify_policy_launch_claims
        proof = self.proof()
        with patch('train_bundle.verify_bundle', side_effect=ValueError('Fixture bundle integrity failed')):
            with self.assertRaisesRegex(ValueError, 'bundle integrity failed'):
                verify_policy_launch_claims(proof, self.checkpoint, self.task, self.scene, 'cpu')
        with patch('train_bundle.verify_bundle', return_value=(self.spec, [], None)), \
                patch('hand_e_adapters.qualification_for_bundle', side_effect=ValueError('Fixture release unreviewed')):
            with self.assertRaisesRegex(ValueError, 'release unreviewed'):
                verify_policy_launch_claims(proof, self.checkpoint, self.task, self.scene, 'cpu')

    def test_ordinary_worker_uses_runtime_gate_and_serialized_approval_flags_stay_rejected(self):
        self.assertEqual(self.child(None), 'QUALIFIED_CPU_LOADER_REACHED')
        for invalid in (True, {'approved': True}, b'{', b'{"schema":"approved"}'):
            with self.subTest(proof=invalid):
                self.assertIn('qualification', self.child(invalid))

    def test_launch_rejects_changed_checkpoint_task_scene_and_device(self):
        proof = self.proof()
        for changes in (dict(checkpoint=self.output/'another-policy'), dict(device='cuda'),
                        dict(task=dict(self.task, instruction='Different task.')),
                        dict(scene=dict(fixture_scene='different-scene'))):
            with self.subTest(changes=changes):
                self.assertIn('launch identity', self.child(proof, **changes))

    def test_frozen_proof_rejects_weight_or_bundle_bytes_changed_after_parent_validation(self):
        proof = self.proof()
        path = self.checkpoint/'model.safetensors'
        original = path.read_bytes()
        path.write_bytes(original+b'changed')
        self.assertIn('proof bytes changed', self.child(proof))
        path.write_bytes(original)
        self.write(self.root/'bundle-manifest.json', {'fixture': 'changed'})
        self.assertIn('proof bytes changed', self.child(proof))

    def test_proof_does_not_authorize_resumed_cancelled_or_non_cpu_training(self):
        proof = self.proof()
        for filename, original, changes in (
                ('training-summary.json', self.summary, dict(completed_steps=1)),
                ('training-summary.json', self.summary, dict(cancelled=True)),
                ('training-summary.json', self.summary, dict(execution={'device': 'cuda'})),
                ('policy/g1-contract.json', self.manifest, dict(source_checkpoint='other-policy')),
                ('policy/g1-contract.json', self.manifest, dict(dataset_sha256='other-dataset')),
                ('config.json', self.config, dict(checkpoint='other-policy'))):
            path = self.output/filename
            self.write(path, dict(original, **changes))
            with self.subTest(file=filename, changes=changes):
                self.assertNotEqual(self.child(proof), 'QUALIFIED_CPU_LOADER_REACHED')
            self.write(path, original)
        metrics = copy.deepcopy(self.metrics)
        metrics[1]['loss'] = float('nan')
        self.write(self.output/'metrics.json', metrics)
        self.assertIn('finite actual CPU update records', self.child(proof))


if __name__ == '__main__':unittest.main()
