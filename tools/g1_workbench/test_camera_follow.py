"""Finite presentation-only camera motion checks; no service, policy or GPU."""
import copy
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock

import numpy as np
from nexus_model import model_contract,home_position
from observation import LiveModuleView,RecordedPlayback
from physics_contract import physics_contract
from rendering import OrbitView
from runtime import Runtime


class CameraFollow(unittest.TestCase):
    def frame(self,x=0.,y=0.,z=.75,yaw=0.,stamp=.1):
        contract,digest=model_contract('floating')
        pose=np.eye(4);c,s=np.cos(yaw),np.sin(yaw)
        pose[:3,:3]=[[c,-s,0],[s,c,0],[0,0,1]];pose[:3,3]=[x,y,z]
        names=list(contract['controller'])
        return dict(model_sha256=digest,base_mode='floating',sim_time=stamp,sequence=round(stamp*100),
            physics_contract=physics_contract('floating'),joint_names=names,
            joint_positions=[home_position(n) for n in names],world_from_links={'pelvis':pose.tolist()},
            world_from_optical={name:np.eye(4).tolist() for name in ('head','left_wrist','right_wrist')})

    def live(self,frame=None):
        renderer=MagicMock();renderer.info.return_value={}
        live=LiveModuleView(frame or self.frame(),{},renderer_factory=lambda _:renderer)
        self.addCleanup(live.close)
        return live

    def runtime(self,live=None):
        r=Runtime.__new__(Runtime)
        r.sim=SimpleNamespace(camera=OrbitView());r.observer=None;r.policy=None;r.agent=None;r.replay=None
        r.modules=SimpleNamespace(active=None,future=None,view=live)
        r.store=SimpleNamespace(active=None);r.lease=None;r.running=False;r.error=None;r.sequences={}
        r.native_motion=None;r.native_result=None;r.overview_owner=None;r.overview_revision=0
        return r

    def test_long_motion_tracks_xy_without_yaw_height_or_sensor_changes(self):
        live=self.live();initial=copy.deepcopy(live.frames[0])
        z=live.camera.lookat[2];angles=(live.camera.azimuth,live.camera.elevation,live.camera.distance)
        for index,(x,y) in enumerate(((3.,2.),(9.6,-1.))):
            frame=self.frame(x,y,1.5,yaw=1.2,stamp=index+1.)
            original=copy.deepcopy(frame)
            live.update(frame)
            np.testing.assert_allclose(live.camera.lookat,[x,y,z])
            self.assertEqual((live.camera.azimuth,live.camera.elevation,live.camera.distance),angles)
            self.assertEqual(frame,original)
            self.assertEqual(live.render_snapshot().world_from_optical,original['world_from_optical'])
        self.assertEqual(initial['world_from_links']['pelvis'][0][3],0.)

    def test_relative_orbit_request_cannot_restore_an_old_robot_center(self):
        live=self.live();r=self.runtime(live)
        old=r.overview_state()
        live.update(self.frame(4.,-2.,1.3,1.,stamp=1.))
        result=r.command('view',dict(azimuth=45.,elevation=-25.,distance=7.,
            follow_offset=[.3,-.2,old['lookat'][2]]))['overview_view']
        np.testing.assert_allclose(result['lookat'],[4.3,-2.2,old['lookat'][2]])
        self.assertEqual(result['distance'],7.)
        self.assertEqual(result['azimuth'],45.)
        self.assertGreater(result['revision'],old['revision'])

    def test_follow_toggle_freezes_world_then_restores_saved_pan_offset(self):
        live=self.live();r=self.runtime(live)
        r.command('view',dict(follow_offset=[.4,-.5,.9],distance=6.))
        off=r.command('view',dict(follow_robot=False))['overview_view']
        live.update(self.frame(6.,2.,2.,stamp=1.))
        self.assertEqual(r.overview_state()['lookat'],off['lookat'])
        on=r.command('view',dict(follow_robot=True))['overview_view']
        np.testing.assert_allclose(on['lookat'],[6.4,1.5,.9])
        self.assertEqual(on['distance'],6.)

    def test_stale_absolute_target_and_invalid_follow_requests_are_atomic(self):
        r=self.runtime(self.live());initial=r.overview_state()
        for payload in (dict(azimuth=8.,lookat=[0,0,1]),dict(follow_robot='true'),
                        dict(follow_robot=False,follow_offset=[0,0,1]),
                        dict(distance=8.,follow_offset=[0,float('nan'),1])):
            with self.subTest(payload=payload),self.assertRaises(ValueError):r.command('view',payload)
            self.assertEqual(r.overview_state(),initial)

    def test_free_camera_pan_updates_offset_and_unload_clears_follow_metadata(self):
        live=self.live();r=self.runtime(live);base=r.sim.camera.lookat.copy()
        live.update(self.frame(3.,2.,stamp=1.))
        r.command('view',dict(follow_robot=False,lookat=[3.5,1.,1.2]))
        r.command('view',dict(follow_robot=True))
        live.update(self.frame(4.,3.,stamp=2.))
        np.testing.assert_allclose(r.overview_state()['lookat'],[4.5,2.,1.2])
        live.close();r.modules.view=None
        state=r.overview_state()
        self.assertFalse(state['follow_robot']);self.assertFalse(state['follow_available'])
        self.assertIsNone(state['follow_offset']);self.assertIsNone(state['follow_anchor'])
        np.testing.assert_allclose(r.sim.camera.lookat,base)
        self.assertFalse(live.camera_follow_state()['follow_available'])

    def test_follow_unavailable_for_live_fixed_scene_or_recorded_observation(self):
        r=self.runtime()
        with self.assertRaises(ValueError):r.command('view',dict(follow_robot=True))
        renderer=MagicMock()
        recorded=RecordedPlayback([self.frame()],{},job_id='test',episode=0,renderer_factory=lambda _:renderer)
        self.addCleanup(recorded.close);r.observer=recorded
        with self.assertRaises(ValueError):r.command('view',dict(follow_robot=True))
        self.assertFalse(r.overview_state()['follow_available'])

    def test_owner_tokens_and_revisions_protect_unload_and_same_module_reload(self):
        r=self.runtime();sim=r.overview_state()
        live=self.live();r.modules.view=live;loaded=r.overview_state()
        self.assertNotEqual(loaded['camera_owner'],sim['camera_owner'])
        self.assertGreater(loaded['revision'],sim['revision'])
        with self.assertRaisesRegex(ValueError,'owner changed'):
            r.command('view',dict(camera_owner=sim['camera_owner'],follow_robot=False,lookat=[99,0,1]))
        live.update(self.frame(3.,0.,stamp=1.));moved=r.overview_state()
        self.assertEqual(moved['camera_owner'],loaded['camera_owner'])
        self.assertGreater(moved['revision'],loaded['revision'])
        r.modules.view=None;unloaded=r.overview_state()
        self.assertNotEqual(unloaded['camera_owner'],sim['camera_owner'])
        self.assertGreater(unloaded['revision'],moved['revision'])
        with self.assertRaisesRegex(ValueError,'owner changed'):
            r.command('view',dict(camera_owner=loaded['camera_owner'],azimuth=9.))
        r.modules.view=self.live();reloaded=r.overview_state()
        self.assertNotEqual(reloaded['camera_owner'],loaded['camera_owner'])
        self.assertGreater(reloaded['revision'],unloaded['revision'])
        updated=r.command('view',dict(camera_owner=reloaded['camera_owner'],follow_offset=[1.,0.,.8]))
        self.assertEqual(updated['overview_view']['lookat'],[1.,0.,.8])


if __name__=='__main__':unittest.main()
