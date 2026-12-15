"""CPU placement regressions using pinned assets; no renderer or physics starts."""
import copy
import hashlib
import json
from pathlib import Path
import unittest
from unittest.mock import Mock
import xml.etree.ElementTree as ET

import numpy as np
from environment_catalog import load_environment
from native_ppo_profiles import PPO_RUNNERS
from nexus_model import stl_mesh,xyz
from spatial import rotation_from_wxyz,transform
from studio_rl_preview import StudioRLPreview,_preview_root
from zealot_walk23_scene import render_frame,walk23_visuals


class NoRenderer:
    def __init__(self,scene):self.scene=scene
    def info(self):return {'backend':'CPU test stub'}
    def close(self):pass


class StudioRLPreviewTests(unittest.TestCase):
    def test_pinned_preview_places_every_body_and_head_once_without_rotating_or_starting_physics(self):
        for profile in PPO_RUNNERS:
            with self.subTest(profile=profile):
                preview=StudioRLPreview(load_environment('flat'),profile,renderer_factory=NoRenderer)
                self.addCleanup(preview.close)
                placement=json.loads(preview.path.with_name('g1-23-import.json').read_bytes())
                rest={}
                def visit(body,parent):
                    pose=parent@transform(xyz(body.get('pos')),rotation_from_wxyz(
                        [float(v) for v in body.get('quat','1 0 0 0').split()]))
                    rest[body.get('name')]=pose
                    for child in body.findall('body'):visit(child,pose)
                visit(ET.parse(preview.path).find('worldbody/body'),np.eye(4))
                self.assertEqual(len(rest),24)
                shift=np.array([0.,0.,placement['spawn_root_z']])
                for name,local in rest.items():
                    world=np.asarray(preview.transforms[name])
                    np.testing.assert_allclose(world[:3,3],local[:3,3]+shift,atol=1e-12)
                    np.testing.assert_allclose(world[:3,:3],local[:3,:3],atol=1e-12)
                camera=preview.assembly['cameras']['head']
                local_camera=transform(camera['position'],np.asarray(camera['rotation']))
                optical=np.asarray(preview.optical['head'])
                rest_camera=rest[camera['parent']]@local_camera
                np.testing.assert_allclose(optical[:3,3],rest_camera[:3,3]+shift,atol=1e-12)
                np.testing.assert_allclose(optical[:3,:3],rest_camera[:3,:3],atol=1e-12)
                state=preview.state();snapshot=preview.render_snapshot()
                self.assertFalse(state['physics_started'])
                self.assertFalse(preview.prepare()['physics_started'])
                self.assertEqual(state['mode'],'asset-preview')
                self.assertEqual((snapshot.sequence,snapshot.sim_time),(0,0.))
                self.assertEqual(len(preview.joints),23)
                self.assertFalse(any(preview.joints.values()))
                self.assertEqual(snapshot.world_from_links,preview.transforms)
                self.assertEqual(snapshot.world_from_optical,preview.optical)

                foot_minima={};mesh_minimum=float('inf')
                for visual in walk23_visuals(preview.scene_description):
                    if visual['kind']!='mesh':continue
                    params=visual['parameters']
                    vertices,_=stl_mesh(Path(preview.scene_description.assets['robot_mesh_root'])/params['filename'],
                        tuple(map(float,params.get('scale','1 1 1').split())))
                    matrix=np.asarray(snapshot.world_from_links[visual['link']])@visual['pose']
                    world=vertices@matrix[:3,:3].T+matrix[:3,3]
                    minimum=float(world[:,2].min());mesh_minimum=min(mesh_minimum,minimum)
                    if 'ankle_roll' in visual['link']:foot_minima[visual['link']]=minimum
                self.assertEqual(len(foot_minima),2)
                self.assertAlmostEqual(mesh_minimum,-.0004091450572,places=8)
                for minimum in foot_minima.values():
                    # Pinned visual STL extends 0.409 mm below the exact source
                    # collision spheres. Reject the missing or doubled spawn.
                    self.assertAlmostEqual(minimum,-.0004091450572,places=8)

    def test_invalid_or_mismatched_placement_is_rejected_without_a_fallback(self):
        asset=b'<fixture-body/>'
        digest=hashlib.sha256(asset).hexdigest()
        identity={'robot':{'sha256':digest,'urdf_sha256':'fixture-urdf'}}
        valid={'schema':'dorobot.zealot-official23-import.v2','source_sha256':'fixture-urdf',
               'asset_sha256':digest,'spawn_root_z':.8}
        path=Mock();path.read_bytes.return_value=asset
        invalid=[[],None,{},dict(valid,schema='unknown'),dict(valid,source_sha256='another-robot'),
                 dict(valid,asset_sha256='another-asset')]
        invalid.extend(dict(valid,spawn_root_z=v) for v in [None,True,'0.8',0,-.8,float('nan'),float('inf')])
        for value in invalid:
            with self.subTest(value=value):
                path.with_name.return_value.read_bytes.return_value=json.dumps(value).encode()
                with self.assertRaisesRegex(ValueError,'RL preview'):_preview_root(path,identity)
        path.with_name.return_value.read_bytes.return_value=json.dumps(valid).encode()
        path.read_bytes.return_value=b'<changed-body/>'
        with self.assertRaisesRegex(ValueError,'pinned body import'):_preview_root(path,identity)
        path.read_bytes.return_value=asset
        path.with_name.return_value.read_bytes.return_value=b'{broken-json'
        with self.assertRaises(json.JSONDecodeError):_preview_root(path,identity)
        path.with_name.return_value.read_bytes.side_effect=FileNotFoundError('missing import fixture')
        with self.assertRaises(FileNotFoundError):_preview_root(path,identity)

    def test_live_frame_retains_measured_world_pose_without_preview_translation(self):
        frame={'body_names':['pelvis','left_ankle_roll_link'],
               'body_positions':[[2.,-3.,.75],[2.1,-2.9,.04]],
               'body_rotations_xyzw':[[0.,0.,2**-.5,2**-.5],[0.,0.,0.,1.]],
               'fell':False,'terminal':False}
        original=copy.deepcopy(frame)
        # scene_digest accepts this detached identity; no native session exists.
        result=render_frame(frame,{'fixture':'measured-world-state'})
        self.assertEqual(frame,original)
        for name,position,xyzw in zip(frame['body_names'],frame['body_positions'],frame['body_rotations_xyzw']):
            expected=transform(position,rotation_from_wxyz([xyzw[3],*xyzw[:3]]))
            np.testing.assert_allclose(result['world_from_links'][name],expected,atol=1e-12)


if __name__=='__main__':unittest.main()
