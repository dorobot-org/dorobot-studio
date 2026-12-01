"""Finite CPU PPO checkpoint lifecycle on real Nexus; no quality acceptance claim."""
from test_support import requires_gpu_test
import importlib.util
from native_simulation import current as native_simulation_current
import json
from pathlib import Path
import tempfile
import unittest


@unittest.skipUnless(native_simulation_current(), 'Pinned Rust simulation executable is missing or stale')
@requires_gpu_test
class LocomotionTraining(unittest.TestCase):
    def test_cpu_train_continue_evaluate_and_reject_legacy_contract(self):
        from locomotion import run
        from physics_contract import physics_contract
        root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/nexus-training-verification'
        root.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='ppo-fixture-',dir=root) as folder:
            output=Path(folder)
            config=dict(kind='locomotion_train',device='cpu',steps=128,num_envs=1,n_steps=32,batch_size=32,
                        n_epochs=1,checkpoint_every=128,seed=21937,task=dict(episode_seconds=.2))
            run(dict(config,output=str(output/'first')))
            first=json.loads((output/'first/policy.json').read_text(encoding='utf-8'))
            self.assertEqual(first['training_step'],128)
            self.assertEqual(first['physics_contract'],physics_contract('floating'))
            self.assertEqual(first['physics_engine']['id'],'dimforge.nexus')
            self.assertIn('estimate',first['reward_semantics']['effort'])
            run(dict(config,output=str(output/'continued'),checkpoint=str(output/'first/policy.zip')))
            continued=json.loads((output/'continued/policy.json').read_text(encoding='utf-8'))
            self.assertEqual(continued['training_step'],256)
            self.assertEqual(continued['controller_parameters'],first['controller_parameters'])
            run(dict(kind='locomotion_test',device='cpu',seed=29317,episodes=1,
                     checkpoint=str(output/'continued/policy.zip'),output=str(output/'evaluated')))
            evaluated=json.loads((output/'evaluated/evaluation.json').read_text(encoding='utf-8'))
            self.assertEqual(len(evaluated['results']),1)
            self.assertEqual(evaluated['physics_contract'],first['physics_contract'])
            rollout=json.loads((output/'evaluated/rollout-000.json').read_text(encoding='utf-8'))
            self.assertEqual(rollout[0]['physics_contract'],first['physics_contract'])
            # Corrupt only this disposable fixture metadata. No weights load or
            # silent optimizer reuse is allowed once engine provenance differs.
            sidecar=output/'continued/policy.json'
            legacy=dict(continued,physics_contract=physics_contract('floating',legacy=True))
            sidecar.write_text(json.dumps(legacy),encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'engine/controller mismatch'):
                run(dict(config,checkpoint=str(output/'continued/policy.zip'),output=str(output/'rejected')))
            report=dict(scope='Finite native-Nexus CPU PPO lifecycle, not model-quality acceptance',
                        config=config,first_step=128,continued_step=256,
                        legacy_rejected=True,evaluation=evaluated,model_checkpoints='Disposable test fixtures removed after validation')
            (root/'locomotion-training.json').write_text(json.dumps(report,indent=2,allow_nan=False),encoding='utf-8')


if __name__=='__main__':unittest.main()
