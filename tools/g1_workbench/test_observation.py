"""Floating-base pose reconstruction and timed observation, without a GPU/server."""
import json
from unittest.mock import MagicMock
import unittest
import numpy as np
from assets import ASSETS
from observation import RecordedPlayback
from rendering import OrbitView, SceneDescription, SceneSnapshot
from nexus_model import model_contract,home_position
from physics_contract import physics_contract
from scene_profiles import observation_contract


class FloatingRenderer(unittest.TestCase):
    def test_world_pelvis_pose_is_used_without_changing_scalar_joint_contract(self):
        import native_sensor as nexus3d
        from render_nexus import _NexusScene
        from nexus_model import model_contract,forward_kinematics
        from spatial import rotation_from_wxyz
        contract,digest=model_contract('floating')
        description=SceneDescription(digest,{'urdf':ASSETS/'g1_workbench.urdf'},
            json.loads((ASSETS/'assembly.json').read_text())['cameras'],
            base_mode='floating',observation_profile='nexus-balanced-v1')
        # Execute the real scene adapter against the public Nexus pose API,
        # replacing device allocation/readback only. No GPU or physics steps.
        renderer=_NexusScene.__new__(_NexusScene)
        renderer.scene=description;renderer.nx=nexus3d;renderer.real_robot=True;renderer.urdf_options={}
        renderer.handles={'pelvis':1,'left_dex1_base_link':2}
        renderer.environment_contract=None;renderer.environment_handles={}
        renderer.state=MagicMock();renderer.viewer=MagicMock();renderer.marker=3
        renderer.last_pose_key=None;renderer.cameras={'overview':0}
        rgb=np.zeros((960,1280,3),np.uint8)
        projection=MagicMock(width=1280,height=960);projection.remap.return_value=(rgb,None,None)
        renderer.projections={'overview':projection}
        from scene_profiles import OBSERVATION_PROFILES
        renderer.recipe=OBSERVATION_PROFILES['nexus-balanced-v1'];renderer.floor=None;renderer.grid={};renderer.overview_floor=None
        renderer.viewer.render_sensor_camera.return_value=(rgb,None,None)
        pose=np.array([[0.,-1.,0.,.3],[1.,0.,0.,-.2],[0.,0.,1.,1.1],[0.,0.,0.,1.]])
        joints={name:0. for name in contract['controller']}
        self.assertEqual(len(joints),33);self.assertNotIn('floating_base',joints)
        snapshot=SceneSnapshot(digest,1,.1,joints,{'pelvis':pose.tolist()},{},None)
        before=dict(joints)
        renderer.render(snapshot,'overview',OrbitView(),depth=False)
        expected=forward_kinematics(joints,'floating',pose)
        calls={call.args[2]:call.args for call in renderer.state.set_body_pose.call_args_list}
        for name,handle in renderer.handles.items():
            args=calls[handle]
            np.testing.assert_allclose(args[3],expected[name][:3,3],atol=1e-8)
            np.testing.assert_allclose(rotation_from_wxyz(args[4]),expected[name][:3,:3],atol=1e-8)
        self.assertEqual(snapshot.joint_positions,before)
        renderer.viewer.sync.assert_called_once_with(renderer.state)


class Timeline(unittest.TestCase):
    def frames(self):
        contract,digest=model_contract('floating')
        names=list(contract['controller'])
        return [dict(model_sha256=digest,base_mode='floating',sim_time=t,sequence=i,
                     physics_contract=physics_contract('floating'),
                     observation_profile=observation_contract('nexus-balanced-v1'),
                     joint_names=names,joint_positions=[home_position(name) for name in names],
                     world_from_links={'pelvis':np.eye(4).tolist()})
                for i,t in enumerate((.02,.12,.22))]

    def test_pause_resume_timing_does_not_reintegrate_physics(self):
        renderer=MagicMock()
        playback=RecordedPlayback(self.frames(),{},job_id='test',episode=0,renderer_factory=lambda _:renderer)
        try:
            self.assertEqual(playback.scene.observation_profile,'nexus-balanced-v1')
            self.assertNotIn('mjcf',playback.scene.assets)
            self.assertFalse(playback.advance(.05)); self.assertEqual(playback.index,0)
            self.assertFalse(playback.advance(.05)); self.assertEqual(playback.index,1)
            self.assertTrue(playback.advance(.1)); self.assertEqual(playback.index,2)
            self.assertEqual(playback.state()['mode'],'recorded-observation')
        finally:playback.close()
        renderer.close.assert_called_once()

    def test_observation_environment_summary_follows_viewed_world(self):
        from environment_catalog import load_environment,environment_contract
        from runtime import Runtime
        room=load_environment('workshop-four-stations');frames=self.frames()
        for frame in frames:frame['environment_contract']=environment_contract(room)
        playback=RecordedPlayback(frames,{},job_id='room',episode=0,renderer_factory=lambda _:MagicMock())
        try:
            summary=Runtime.environment_summary(playback)
            self.assertEqual(summary['id'],frames[0]['environment_contract']['id'])
            self.assertEqual(len(summary['stations']),4)
            summary['stations'].clear()
            self.assertEqual(len(playback.environment['stations']),4)
        finally:playback.close()

    def test_invalid_timestamps_are_rejected_before_allocating_a_renderer(self):
        frames=self.frames(); frames[1]['sim_time']=frames[0]['sim_time']
        factory=MagicMock()
        with self.assertRaisesRegex(ValueError,'timestamp'):
            RecordedPlayback(frames,{},job_id='test',episode=0,renderer_factory=factory)
        factory.assert_not_called()

    def test_legacy_or_mixed_engine_frames_never_allocate_renderer(self):
        for field,value in [('physics_contract',None),('physics_contract',physics_contract('fixed')),
                            ('model_sha256','old-mujoco-model')]:
            with self.subTest(field=field,value=value):
                frames=self.frames()
                if value is None:frames[1].pop(field)
                else:frames[1][field]=value
                factory=MagicMock()
                with self.assertRaises(ValueError):
                    RecordedPlayback(frames,{},job_id='test',episode=0,renderer_factory=factory)
                factory.assert_not_called()

    def test_state_only_trajectory_uses_explicit_nexus_display_profile(self):
        # Locomotion logs measured state rather than a camera dataset. Missing
        # image metadata does not reinterpret the mandatory physics contract.
        frames=self.frames()
        for frame in frames:frame.pop('observation_profile')
        renderer=MagicMock()
        playback=RecordedPlayback(frames,{},job_id='states-only',episode=0,renderer_factory=lambda _:renderer)
        try:
            self.assertEqual(playback.scene.observation_profile,'nexus-balanced-v1')
            snapshot=playback.render_snapshot()
            snapshot.world_from_links['pelvis'][0][3]=99
            self.assertEqual(frames[0]['world_from_links']['pelvis'][0][3],0.)
        finally:playback.close();playback.close()
        renderer.close.assert_called_once()


if __name__=='__main__':unittest.main()
