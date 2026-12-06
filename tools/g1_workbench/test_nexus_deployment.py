"""Finite real Nexus model-package/worker verification, not policy-quality QA."""
from test_support import requires_gpu_test
import importlib.util
from native_simulation import current as native_simulation_current
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import numpy as np


class Messages:
    def __init__(self):
        self.sent=[];self.closed=False
        self.input=iter([dict(kind='predict',generation=0,value=dict(sequence=0,initial=True)),
                         dict(kind='predict',generation=0,value=dict(sequence=1)),None])
    def send(self,value):self.sent.append(value)
    def recv(self):return next(self.input)
    def close(self):self.closed=True


@unittest.skipUnless(native_simulation_current(), 'Pinned Rust simulation executable is missing or stale')
@requires_gpu_test
class NexusDeployment(unittest.TestCase):
    def test_real_locomotion_package_parity_and_worker_contract_gate(self):
        from locomotion import run
        from stable_baselines3 import PPO
        from task_packages import export_task_package,ModuleRegistry,load_locomotion_actor
        from module_runtime import locomotion_worker
        from physics_contract import physics_contract
        root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/nexus-deployment-verification'
        root.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='deploy-fixture-',dir=root) as folder:
            output=Path(folder)
            run(dict(kind='locomotion_train',output=str(output/'training'),device='cpu',steps=128,
                     num_envs=1,n_steps=32,batch_size=32,n_epochs=1,checkpoint_every=128,
                     seed=32811,task=dict(episode_seconds=.2)))
            source=output/'training/policy.zip'
            exported=export_task_package(dict(checkpoint=str(source),output=str(output/'export'),
                id='nexus-locomotion-fixture',title='Nexus deployment fixture',description='Finite CPU model; no quality claim'))
            registry=ModuleRegistry(output/'registry');entry=registry.import_package(exported['package'])
            registry.set_enabled(entry['id'],True);entry=registry.resolve(entry['id'])
            actor=load_locomotion_actor(entry['checkpoint']);model=PPO.load(source,device='cpu')
            rng=np.random.default_rng(193);maximum=0.
            for observation in [np.zeros(395,np.float32),*rng.normal(0,.3,(5,395)).astype(np.float32)]:
                expected,_=model.predict(observation,deterministic=True)
                maximum=max(maximum,float(np.max(np.abs(expected-actor.predict(observation)))))
            self.assertLess(maximum,2e-4)
            self.assertEqual(actor.contract['physics_contract'],physics_contract('floating'))
            self.assertEqual(entry['manifest']['model']['controller_parameters'],actor.contract['controller_parameters'])
            pipe=Messages();locomotion_worker(pipe,entry['checkpoint'],'','cpu',None)
            self.assertTrue(pipe.closed)
            self.assertFalse([m for m in pipe.sent if m['kind']=='error'],pipe.sent)
            frames=[m['action'] for m in pipe.sent if m['kind']=='action']
            self.assertEqual(len(frames),2);self.assertEqual(frames[0]['sim_time'],0.)
            self.assertAlmostEqual(frames[1]['sim_time'],.02)
            self.assertEqual(frames[1]['physics_contract'],physics_contract('floating'))
            contract_path=Path(entry['checkpoint']).with_name('policy.json')
            contract=json.loads(contract_path.read_text(encoding='utf-8'));contract['controller_parameters']['kp'][0]+=1
            contract_path.write_text(json.dumps(contract),encoding='utf-8')
            rejected=Messages()
            with patch('task_packages.load_locomotion_actor',side_effect=AssertionError('weights loaded before controller validation')) as loader:
                locomotion_worker(rejected,entry['checkpoint'],'','cpu',None)
                loader.assert_not_called()
            self.assertTrue(any(m['kind']=='error' and 'gains/effort' in m['error'] for m in rejected.sent),rejected.sent)
            report=dict(scope='Actual Nexus CPU128-step model export/import/safe-actor/module smoke; not task-quality acceptance',
                        physics_contract=actor.contract['physics_contract'],physics_engine=frames[1]['physics_engine'],
                        training_step=128,actor_parity_cases=6,actor_parity_maximum_error=maximum,
                        actual_module_frames=len(frames),last_sim_time=frames[-1]['sim_time'],controller_mismatch_rejected_before_weights=True,
                        package_manifest=entry['manifest'],fixture_models='Removed with owned temporary test directory')
            (root/'deployment.json').write_text(json.dumps(report,indent=2,allow_nan=False),encoding='utf-8')


if __name__=='__main__':unittest.main()
