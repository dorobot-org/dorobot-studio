"""Explicit actor conversion must never perform training or promote gait quality."""
from test_support import requires_gpu_test
import importlib.util
from native_simulation import current as native_simulation_current
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[2]
SOURCE=ROOT/'workbench-data/imports/gosim2026/g1_v30_final50k.safetensors'


class ImportGuards(unittest.TestCase):
    def setUp(self):
        directory=ROOT/'tmp/workflow-redesign/rl-research/import-tests'
        directory.mkdir(parents=True,exist_ok=True)
        self.folder=tempfile.TemporaryDirectory(dir=directory)
        self.root=Path(self.folder.name)

    def tearDown(self):self.folder.cleanup()

    def test_conversion_requires_explicit_safetensors_and_profile(self):
        from locomotion import run
        invalid=self.root/'old-policy.zip';invalid.write_bytes(b'not a checkpoint')
        with self.assertRaisesRegex(ValueError,'safetensors'):
            run(dict(kind='locomotion_import',output=str(self.root/'invalid'),device='cpu',checkpoint=str(invalid)))

    @unittest.skipUnless(SOURCE.is_file() and native_simulation_current(),'Optional original GOSIM fixture / Rust simulation executable missing')
    @requires_gpu_test
    def test_original_actor_parity_and_zero_optimizer_updates(self):
        import numpy as np
        import torch
        from stable_baselines3 import PPO
        from locomotion import inspect_legacy,reference_actor,run
        output=self.root/'imported'
        with patch.object(PPO,'learn',side_effect=AssertionError('Conversion must not train')), \
             patch.object(torch.optim.Adam,'step',side_effect=AssertionError('Conversion must not update weights')):
            run(dict(kind='locomotion_import',device='cpu',output=str(output),checkpoint=str(SOURCE),
                     legacy_profile='gosim-v30-12',task={'command':[.8,0.,0.],'command_jitter':[0.,0.,0.]}))
        manifest=json.loads((output/'policy.json').read_text(encoding='utf-8'))
        self.assertEqual(manifest['source']['kind'],'legacy_actor_import')
        self.assertEqual(manifest['source']['legacy_profile'],'gosim-v30-12')
        self.assertTrue(manifest['inference_only'])
        self.assertEqual(manifest['critic_state'],'untrained')
        self.assertEqual(manifest['learner_updates'],0)
        self.assertEqual(manifest['training_step'],0)
        self.assertEqual(manifest['quality_status'],'unverified_actor_import')
        self.assertNotIn('timestep',manifest['source']['original_actor_contract'])
        self.assertNotIn('reward',manifest['source']['original_actor_contract'])
        self.assertFalse(manifest['source']['provenance']['source_build_provenance_verified'])
        self.assertEqual(manifest['task']['command'],[.8,0.,0.])
        model=PPO.load(str(output/'policy.zip'),device='cpu')
        weights,_=inspect_legacy(SOURCE,'gosim-v30-12')
        observations=np.random.default_rng(2718).normal(0,.3,(17,395)).astype(np.float32)
        with torch.no_grad():actual=model.policy.get_distribution(torch.from_numpy(observations)).distribution.mean.numpy()
        np.testing.assert_allclose(actual,reference_actor(weights,observations),rtol=0,atol=2e-4)
        self.assertEqual(model.num_timesteps,0)


if __name__=='__main__':unittest.main()
