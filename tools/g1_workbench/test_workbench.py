"""Behavioral checks: measured physics, rigid mounts, bad controls and durable episode recovery."""
from test_support import requires_gpu_test
import json
from pathlib import Path
import tempfile
import unittest
import numpy as np
from assets import ROOT
from dataset import Store
from simulation import Simulation, CAMERAS


@requires_gpu_test
class Physics(unittest.TestCase):
    def setUp(self): self.sim=Simulation(render=False)
    def tearDown(self): self.sim.close()

    def test_command_is_atomic_and_measured_motion_is_rate_limited(self):
        s=self.sim; before=s.goal.copy()
        with self.assertRaises(ValueError): s.command({'left_elbow_joint':1.0,'left_wrist_pitch_joint':999.})
        np.testing.assert_array_equal(before,s.goal)
        initial=s.observation()[3]; s.command({'left_elbow_joint':1.0}); s.step()
        self.assertLessEqual(abs(s.action()[3]-before[s.names.index('left_elbow_joint')]),.02001)
        for _ in range(100): s.step()
        self.assertGreater(s.observation()[3]-initial,.1)
        self.assertTrue(np.isfinite(s.physics.positions).all())

    def test_wrist_camera_rigid_attachment_and_target_visibility(self):
        s=self.sim
        def relative(side):
            wrist=s.physics.transforms[f'{side}_wrist_yaw_link']; camera=s.physics.transforms[f'{side}_wrist_camera_optical']
            r=wrist[:3,:3]
            return r.T@(camera[:3,3]-wrist[:3,3]),r.T@camera[:3,:3]
        before={side:relative(side) for side in ('left','right')}
        s.command({'left_wrist_yaw_joint':.4,'right_wrist_yaw_joint':-.4})
        for _ in range(80):s.step()
        for side in ('left','right'):
            after=relative(side)
            # Nexus exposes float32 measured transforms. The independently
            # verified URDF FK error is <=4.7e-7 m; use the explicit adapter
            # precision contract (1e-6 m / matrix component), not float64 noise.
            for a,b in zip(before[side],after): np.testing.assert_allclose(a,b,rtol=0,atol=1e-6)
            camera=s.physics.transforms[f'{side}_wrist_camera_optical']
            point=camera[:3,:3].T@(np.array(s.pose(side)['position'])-camera[:3,3])
            k=np.array(s.assembly['cameras'][f'{side}_wrist']['intrinsics']); pixel=k@point; pixel/=pixel[2]
            self.assertGreater(point[2],0)
            self.assertTrue(0<pixel[0]<640 and 0<pixel[1]<480,pixel)

    def test_gripper_coupling_and_measured_stroke(self):
        s=self.sim
        positions=[]
        for value in (-.02,.0245):
            s.command({'left_gripper':value})
            for _ in range(100):s.step()
            a=s.physics.transforms['left_dex1_finger_link_1'][:3,3]
            b=s.physics.transforms['left_dex1_finger_link_2'][:3,3]
            positions.append((a-b).copy())
            q=[s.physics.positions[s.names.index(f'left_dex1_finger_joint_{i}')] for i in (1,2)]
            self.assertLess(abs(q[0]-q[1]),.0005) # Soft physical coupling, sub-millimeter tolerance.
        self.assertGreater(float(np.linalg.norm(positions[1]-positions[0])),.07)


@requires_gpu_test
class Recording(unittest.TestCase):
    def test_saved_and_interrupted_episodes_and_model_mismatch(self):
        base=ROOT/'tmp/g1-workbench/tests'; base.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=base) as directory:
            store=Store(directory); store.save_task('test','Test','Reach the red target with the left gripper.')
            sim=Simulation(render=False)
            try:
                images={n:np.zeros((480,640,3),np.uint8) for n in CAMERAS}
                depths={n:np.full((480,640),.2,np.float32) for n in CAMERAS}
                store.begin('test','test',sim.digest)
                for _ in range(3): store.append(sim.state(),images,depths);sim.step(.1)
                store.finish(True)
                self.assertTrue(store.validate('test')['valid'])
                with self.assertRaises(ValueError):store.begin('test','test','changed-model')
                store.begin('test','test',sim.digest)
                recovered=Store(directory)
                self.assertIsNone(recovered.active)
                interrupted=[e for e in recovered.episodes() if e['status']=='recording'][0]
                with self.assertRaises(ValueError): recovered.update_episode(interrupted['id'],'saved')
                recovered.update_episode(interrupted['id'],'discarded')
                self.assertEqual(recovered.validate('test')['episodes'],1)
                eid=next(e['id'] for e in store.episodes() if e['status']=='saved')
                (Path(directory)/'episodes'/eid/'000001-head.png').write_bytes(b'invalid png')
                self.assertFalse(recovered.validate('test')['valid'])
            finally:sim.close()


if __name__=='__main__':unittest.main()
