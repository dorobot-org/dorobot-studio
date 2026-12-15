"""PPO inheritance reads declarative sidecars, never model or simulator code."""
import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from assets import ROOT
from physics_contract import physics_contract
from workflow_resources import checkpoint_models, registered_models


class RLTrainingMetadata(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/workflow-redesign/rl-metadata-tests';scratch.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.temp.cleanup);self.root=Path(self.temp.name)
        directory=self.root/'jobs/imported';directory.mkdir(parents=True)
        (directory/'policy.zip').write_bytes(b'Not a loadable model; metadata must not inspect its weights')
        self.task=dict(actions=12,upper_feedback='targets',arm_config=[2.,.2,.35,1.28,0.],command=[.3,0.,0.])
        self.recipe=dict(n_steps=128,batch_size=64,n_epochs=5,learning_rate=.0003,gamma=.99,gae_lambda=.95,clip_range=.2,ent_coef=.005)
        self.contract=dict(contract='dorobot.g1-flat-locomotion.v2',physics_contract=physics_contract('floating'),
            task=copy.deepcopy(self.task),ppo=copy.deepcopy(self.recipe),inference_only=True,
            quality_status='unverified_actor_import',training_step=0,seed=42)
        self.path=directory/'policy.json';self.path.write_text(json.dumps(self.contract),encoding='utf-8')
        self.job=dict(id='imported',kind='locomotion_import',status='completed',config={})

    def test_training_contract_is_exact_and_does_not_promote_import_quality(self):
        before=self.path.read_bytes();job_before=copy.deepcopy(self.job)
        model=checkpoint_models(self.root,[self.job])[0]
        self.assertEqual(model['task_config'],self.task);self.assertEqual(model['training_recipe'],self.recipe)
        self.assertEqual(model['seed'],42);self.assertTrue(model['inference_only'])
        self.assertEqual(model['quality_status'],'unverified_actor_import');self.assertEqual(model['training_step'],0)
        model['task_config']['arm_config'][0]=99.;model['training_recipe']['learning_rate']=.1
        self.assertEqual(self.path.read_bytes(),before);self.assertEqual(self.job,job_before)

    def test_inventory_in_fresh_process_does_not_import_learning_or_simulator_modules(self):
        code=('import json,sys\nfrom unittest.mock import patch\nfrom workflow_resources import checkpoint_models\n'
              'with patch("native_simulation.NativeSimulation",side_effect=AssertionError("Simulator allocation")):\n'
              ' rows=checkpoint_models(sys.argv[1],[json.loads(sys.argv[2])])\n'
              'assert rows[0]["task_config"]["actions"]==12\n'
              'assert not any(n in sys.modules for n in ("torch","stable_baselines3","locomotion","nexus3d","mujoco"))')
        result=subprocess.run([sys.executable,'-c',code,str(self.root),json.dumps(self.job)],
            cwd=Path(__file__).parent,capture_output=True,text=True,timeout=10)
        self.assertEqual(result.returncode,0,result.stdout+result.stderr)

    def test_actor_only_deployment_does_not_advertise_a_ppo_training_recipe(self):
        folder=self.root/'modules/actor-only';folder.mkdir(parents=True);(folder/'model').mkdir()
        (folder/'model/policy.json').write_text(json.dumps({k:v for k,v in self.contract.items() if k!='ppo'}),encoding='utf-8')
        manifest=dict(runner='g1-locomotion',checkpoint_relative='model/actor.safetensors',title='Actor',task={'id':'walk'},
            model={'contract_relative':'model/policy.json'})
        (folder/'manifest.json').write_text(json.dumps(manifest),encoding='utf-8')
        (folder/'module.json').write_text(json.dumps({'enabled':False}),encoding='utf-8')
        model=registered_models(self.root)[0]
        self.assertEqual(model['task_config'],self.task);self.assertEqual(model['training_recipe'],{})


if __name__=='__main__':unittest.main()
