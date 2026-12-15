"""Engine-contract and training adapter checks, without a GPU or model download.

The fake backend proves only public API/control semantics. It is deliberately
not a physics-quality, stability, or cross-simulator performance test.
"""
from test_support import requires_gpu_test
import unittest
import importlib.util
from native_simulation import current as native_simulation_current
import json
from pathlib import Path
import numpy as np
from physics_contract import physics_contract,normalize_physics_contract,require_physics_contract


class Contracts(unittest.TestCase):
    def test_missing_fields_stay_legacy_and_cannot_resume_on_nexus(self):
        for mode in ('fixed','floating'):
            old=normalize_physics_contract(None,mode)
            self.assertEqual(old['engine']['id'],'mujoco')
            with self.assertRaisesRegex(ValueError,'mismatch'):
                require_physics_contract(old,physics_contract(mode),mode)
            self.assertEqual(require_physics_contract(old,None,mode),old)

    def test_backend_is_not_a_model_contract_and_unknown_fields_are_rejected(self):
        value=physics_contract()
        self.assertNotIn('backend',value['engine'])
        for invalid in (dict(value,backend='cuda'),dict(value,controller='unknown'),dict(value,timestep=True),
                        dict(value,base_mode='floating'),dict(value,engine=dict(value['engine'],backend='metal'))):
            with self.assertRaises(ValueError):normalize_physics_contract(invalid)
        copied=normalize_physics_contract(value);copied['engine']['id']='changed'
        self.assertEqual(value['engine']['id'],'dimforge.nexus')


class PublicPhysics:
    def __init__(self,base_mode,timestep):
        from nexus_model import scene_document
        self.names=[j.attrib['name'] for j in scene_document(base_mode).findall('joint') if j.attrib['type']!='fixed']
        self.ranges=np.array([[-3.,3.]]*len(self.names));self.digest='f'*64
        self.identity=dict(id='test-only-public-interface',backend='none');self.calls=[];self.closed=False
        self.reset()
    def set_gains(self,kp,kd,effort):self.gains=tuple(np.array(a) for a in (kp,kd,effort))
    def reset(self,joint_positions=None,base_yaw=0.):
        self.positions=np.array([(joint_positions or {}).get(n,0.) for n in self.names])
        self.velocities=np.zeros(len(self.names));self.targets=self.positions.copy();self.commanded=self.positions.copy()
        self.time=0.;self.sequence=0
        c,s=np.cos(base_yaw),np.sin(base_yaw);pose=np.eye(4);pose[:3,:3]=[[c,-s,0],[s,c,0],[0,0,1]];pose[2,3]=.79
        self.transforms={n:pose.copy() for n in ('pelvis','head_camera_optical','left_wrist_camera_optical','right_wrist_camera_optical')}
        self.linear_velocities={'pelvis':np.zeros(3)};self.angular_velocities={'pelvis':np.zeros(3)}
    def command(self,values):
        self.calls.append(dict(values));self.targets=np.array([values[n] for n in self.names]);self.commanded=self.targets.copy()
    def step(self,dt):
        self.velocities=(self.targets-self.positions)/dt;self.positions=self.targets.copy();self.time+=dt;self.sequence+=1
    def close(self):self.closed=True


class LocomotionPublicBoundary(unittest.TestCase):
    def test_native_pd_uses_full_joint_commands_and_body_frame_velocity(self):
        from locomotion_env import LocomotionEnv,LEGS
        env=LocomotionEnv(dict(episode_seconds=.2),physics_factory=PublicPhysics)
        try:
            observation,_=env.reset(seed=5,options={'command':[.3,0,0]})
            self.assertEqual(observation.shape,(395,));self.assertTrue(np.isfinite(observation).all())
            self.assertEqual(len(env.physics.gains[0]),33)
            rotation=np.array([[0.,-1.,0.],[1.,0.,0.],[0.,0.,1.]])
            env.physics.transforms['pelvis'][:3,:3]=rotation
            env.physics.linear_velocities['pelvis']=np.array([0.,.3,0.])
            env.physics.angular_velocities['pelvis']=np.array([0.,0.,.2])
            np.testing.assert_allclose(env.velocity(),[0,0,.2,.3,0,0],atol=1e-8)
            _,_,fallen,timeout,info=env.step(np.zeros(18))
            self.assertFalse(fallen);self.assertFalse(timeout);self.assertEqual(len(env.physics.calls),1)
            self.assertEqual(set(env.physics.calls[0]),set(env.names));self.assertAlmostEqual(info['tracking_error'],0.)
            snapshot=env.snapshot();self.assertEqual(snapshot['physics_contract'],physics_contract('floating'))
            self.assertEqual(snapshot['sim_time'],.02);self.assertEqual(len(snapshot['joint_positions']),33)
            for _ in range(9):_,_,fallen,timeout,_=env.step(np.zeros(18))
            self.assertTrue(timeout);self.assertFalse(fallen)
        finally:env.close()
        self.assertTrue(env.physics.closed)

    def test_nonfinite_action_rejected_before_native_command_and_fall_reported(self):
        from locomotion_env import LocomotionEnv
        env=LocomotionEnv(physics_factory=PublicPhysics)
        try:
            with self.assertRaises(ValueError):env.step(np.full(18,np.nan))
            self.assertEqual(env.physics.calls,[])
            env.physics.transforms['pelvis'][2,3]=.3
            _,_,fallen,timeout,info=env.step(np.zeros(18))
            self.assertTrue(fallen);self.assertFalse(timeout);self.assertEqual(env.last_reason,'fall')
        finally:env.close()


@unittest.skipUnless(native_simulation_current(), 'Pinned Rust simulation executable is missing or stale')
@requires_gpu_test
class NexusHeadlessIntegration(unittest.TestCase):
    def test_real_floating_adapter_emits_measured_finite_state(self):
        from locomotion_env import LocomotionEnv,scene_fingerprint
        env=LocomotionEnv(dict(episode_seconds=.2))
        try:
            observation,_=env.reset(seed=472)
            for _ in range(10):observation,reward,fallen,timeout,info=env.step(np.zeros(18))
            state=env.snapshot()
            self.assertEqual(state['physics_engine']['id'],'dimforge.nexus')
            self.assertEqual(state['model_sha256'],scene_fingerprint()[0])
            self.assertEqual(observation.shape,(395,));self.assertTrue(np.isfinite(observation).all())
            self.assertEqual(len(state['joint_positions']),33);self.assertEqual(state['sequence'],10)
            self.assertAlmostEqual(state['sim_time'],.2);self.assertTrue(timeout)
            self.assertEqual(set(state['world_from_optical']),{'head','left_wrist','right_wrist'})
            # Falling is a measured outcome, not something this API smoke hides.
            report=dict(scope='Real Nexus floating adapter 0.2-second smoke, not a walking quality test',
                        physics_engine=state['physics_engine'],physics_contract=state['physics_contract'],
                        model_sha256=state['model_sha256'],finite=True,fallen=fallen,timeout=timeout,info=info)
            root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/nexus-training-verification'
            root.mkdir(parents=True,exist_ok=True)
            (root/'locomotion-adapter.json').write_text(json.dumps(report,indent=2,allow_nan=False),encoding='utf-8')
        finally:env.close()


if __name__=='__main__':unittest.main()
