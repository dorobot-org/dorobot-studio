"""Presentation mesh/material integrity and calibrated-sensor isolation."""
from test_support import requires_gpu_test
import copy
import hashlib
import importlib.util
from native_simulation import current as native_simulation_current
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import numpy as np
from PIL import Image
import presentation_materials as materials
from presentation_geometry import beveled_box
from assets import ROOT


class PresentationMaterials(unittest.TestCase):
    def test_open_room_filter_keeps_walls_and_never_changes_source_objects(self):
        for semantic in ('roof','ceiling','light-fixture','navigation-marking','wall','floor','worktable'):
            item={'semantic':semantic};before=copy.deepcopy(item)
            self.assertEqual(materials.visible(item),semantic not in ('roof','ceiling','light-fixture','navigation-marking'))
            self.assertEqual(item,before)

    def test_material_maps_are_pinned_and_metal_has_distinct_surface_response(self):
        for item in materials.library().values():
            for name in ('normal','roughness'):
                asset=materials.DIRECTORY/item[name]
                self.assertEqual(hashlib.sha256(asset.read_bytes()).hexdigest(),item['map_metadata'][name]['sha256'])
                with Image.open(asset) as image:self.assertGreaterEqual(min(image.size),1024)
        self.assertGreater(materials.surface_parameters('metal')['metallic'],.9)
        self.assertEqual(materials.surface_parameters('wood')['metallic'],0)
        self.assertTrue(materials.environment_light().is_file())

    def test_coordinate_bridge_and_primitive_normals_preserve_geometry(self):
        from presentation_scene import RENDER_FROM_WORLD,primitive_mesh
        np.testing.assert_allclose(RENDER_FROM_WORLD@np.array([0.,0.,1.,1.]),[0.,1.,0.,1.],atol=1e-15)
        self.assertAlmostEqual(np.linalg.det(RENDER_FROM_WORLD[:3,:3]),1.)
        for kind,spec in [('sphere',dict(radius=.1)),('cylinder',dict(radius=.1,length=.3))]:
            mesh,normals=primitive_mesh(kind,spec);vertices=np.asarray(mesh.vertices)
            np.testing.assert_allclose(np.linalg.norm(normals,axis=1),1.,atol=1e-12)
            for triangle in mesh.triangles:
                a,b,c=vertices[triangle];normal=np.cross(b-a,c-a)
                self.assertGreater(np.dot(normal,(a+b+c)/3),0)

    def test_overview_clip_preserves_room_precision_and_close_inspection(self):
        from presentation_scene import overview_near_clip
        self.assertEqual(overview_near_clip(15.5),.08)
        self.assertEqual(overview_near_clip(5.),.05)
        self.assertEqual(overview_near_clip(.3),.01)
        self.assertLess(overview_near_clip(2.5),2.5*.02)

    def test_native_build_rejects_source_changes_before_publishing_cache(self):
        import presentation_native as native
        with patch.object(native,'current',return_value=False), \
             patch.object(native,'fingerprint',side_effect=['before','after']), \
             patch.object(native.shutil,'which',return_value='mise'), \
             patch.object(native.subprocess,'run'), \
             patch.object(native.shutil,'copyfile') as publish:
            with self.assertRaisesRegex(RuntimeError,'source changed'):
                native.ensure_built()
            publish.assert_not_called()

    def test_vendored_shader_and_notice_changes_invalidate_native_cache(self):
        import presentation_native as native
        scratch=ROOT/'tmp/g1-workbench/presentation-material-tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as folder:
            root=Path(folder);crate=root/'crates/nexus-presentation'
            for name in ('crates/nexus-presentation/Cargo.toml','crates/nexus-presentation/Cargo.lock','crates/nexus-presentation/build.rs','crates/nexus-presentation/src/lib.rs','vendor/kiss3d/src/ssao.wgsl','vendor/kiss3d/LICENSE'):
                path=root/name;path.parent.mkdir(parents=True,exist_ok=True);path.write_text('original')
            grid=root/'crates/nexus-editor-grid/Cargo.toml';grid.parent.mkdir(parents=True);grid.write_text('original')
            with patch.object(native,'ROOT',root),patch.object(native,'CRATE',crate):
                original=native.fingerprint()
                shader=root/'vendor/kiss3d/src/ssao.wgsl';shader.write_text('fixed normal reconstruction')
                self.assertNotEqual(original,native.fingerprint())
                shader.write_text('original');self.assertEqual(original,native.fingerprint())
                (root/'vendor/kiss3d/LICENSE').write_text('updated notice')
                self.assertNotEqual(original,native.fingerprint())

    def test_native_build_preserves_mise_managed_cargo_home(self):
        import presentation_native as native
        for configured in ({'CARGO_HOME':'managed-cargo-home'},{}):
            with self.subTest(configured=configured),patch.object(native,'current',return_value=False), \
                 patch.object(native,'fingerprint',side_effect=['before','after']), \
                 patch.object(native.shutil,'which',return_value='mise'),patch.object(native.subprocess,'run') as build:
                with self.assertRaisesRegex(RuntimeError,'source changed'):native.ensure_built(environment=configured)
                self.assertEqual(build.call_args.kwargs['env']['CARGO_HOME'],configured.get('CARGO_HOME',str(ROOT/'.cache/cargo-presentation')))

    def test_bevels_have_outward_nondegenerate_faces_and_keep_contact_bounds(self):
        for size in ([1.6,.8,.06],[.08,.08,.68],[.005,.1,.1]):
            mesh=beveled_box(size,.004,(.5,.5));points=np.asarray(mesh.vertices)
            np.testing.assert_allclose(points.max(axis=0),np.asarray(size)/2)
            np.testing.assert_allclose(points.min(axis=0),-np.asarray(size)/2)
            for triangle in mesh.triangles:
                a,b,c=points[triangle];normal=np.cross(b-a,c-a)
                self.assertGreater(np.linalg.norm(normal),1e-12)
                self.assertGreater(np.dot((a+b+c)/3,normal),0)
            self.assertEqual(len(mesh.uvs),len(mesh.vertices))
            self.assertTrue(((np.asarray(mesh.uvs)>=0)&(np.asarray(mesh.uvs)<=1)).all())

    def test_clamped_sampler_tiles_cover_full_floor_with_metric_uvs(self):
        mesh=beveled_box([14.,12.,.2],0,(2.,2.));points=np.asarray(mesh.vertices);uvs=np.asarray(mesh.uvs)
        area=0
        for triangle in mesh.triangles:
            p=points[triangle]
            if (abs(p[:,2]-.1)<1e-8).all():
                area+=np.linalg.norm(np.cross(p[1]-p[0],p[2]-p[0]))/2
                np.testing.assert_allclose((uvs[triangle][1:]-uvs[triangle][0])*2,p[1:,:2]-p[0,:2],atol=1e-9)
        self.assertAlmostEqual(area,14*12)

    def test_pinned_assets_are_bounded_original_images_and_not_loaded_each_frame(self):
        material=materials.library();self.assertIs(materials.library(),material)
        self.assertEqual(set(material),{'wood','concrete','fabric','metal','wall'})
        self.assertLess(sum(len(item['data']) for item in material.values()),4*1024*1024)
        for item in material.values():
            self.assertEqual(hashlib.sha256(item['data']).hexdigest(),item['sha256'])
            self.assertEqual(item['license'],'CC0-1.0')
            with Image.open(materials.DIRECTORY/item['base_color']) as image:
                self.assertLessEqual(max(image.size),2048)

    def test_bad_asset_hash_and_escaping_path_fail_before_native_upload(self):
        scratch=ROOT/'tmp/g1-workbench/presentation-material-tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            directory=Path(directory);(directory/'color.jpg').write_bytes(b'example')
            entry=dict(base_color='color.jpg',sha256='0'*64)
            def manifest():
                (directory/'materials.json').write_text(json.dumps(dict(schema='dorobot.material-library.v1',materials={'test':entry})))
            with patch.object(materials,'DIRECTORY',directory):
                try:
                    materials.library.cache_clear();manifest()
                    with self.assertRaisesRegex(ValueError,'checksum'):materials.library()
                    entry['base_color']='../outside.jpg';manifest()
                    with self.assertRaisesRegex(ValueError,'escapes'):materials.library()
                finally:materials.library.cache_clear()

    def test_presentation_geometry_never_mutates_environment_or_collision_contract(self):
        from environment_catalog import load_environment,environment_contract
        from presentation_materials import material_for,mesh_for
        room=load_environment();before=copy.deepcopy(room);contract=environment_contract(room)
        triangles=0
        for item in room['objects']:
            for index,spec in enumerate(item['visuals']):
                key=material_for(item,index);material=materials.library()[key] if key else None
                mesh=mesh_for(spec,material,semantic=item['semantic'])
                if mesh is None:continue
                points=np.asarray(mesh.vertices);triangles+=len(mesh.triangles)
                uv=np.asarray(mesh.uvs)
                self.assertTrue(np.isfinite(uv).all() and ((uv>=0)&(uv<=1)).all())
                if spec['kind']=='box':
                    self.assertTrue((np.abs(points)<=np.asarray(spec['size'])/2+1e-10).all())
                for triangle in mesh.triangles:
                    p=points[triangle];normal=np.cross(p[1]-p[0],p[2]-p[0])
                    self.assertGreater(np.linalg.norm(normal),1e-12)
                    if spec['kind']=='box':self.assertGreater(np.dot(normal,p.mean(axis=0)),0)
        self.assertLess(triangles,20000)
        self.assertEqual(room,before);self.assertEqual(environment_contract(room),contract)


@requires_gpu_test
class NativePresentationLighting(unittest.TestCase):
    def test_ssao_radius_is_bounded_applied_per_profile_and_defaults_remain_compatible(self):
        from presentation_native import load
        renderer=load().PresentationRenderer(128,128)
        def render(appearance):
            renderer.render(128,128,[0.,0.,3.],[0.,0.,0.],[0.,1.,0.],.7,.01,10.,appearance=appearance)
            return renderer.info()['ssao_radius_m']
        try:
            self.assertAlmostEqual(renderer.info()['ssao_radius_m'],.18)
            day=dict(lights=[],ssao_radius_m=.06);night=dict(lights=[])
            renderer.configure_lighting(day=day,night=night)
            # Reporting is the actual applied radius, not a queued profile value.
            self.assertAlmostEqual(renderer.info()['ssao_radius_m'],.18)
            self.assertAlmostEqual(render('day'),.06)
            self.assertAlmostEqual(render('night'),.18)
            generation=renderer.info()['scene_generation']
            for invalid in (float('nan'),float('inf'),float('-inf'),-.1,0.,.004,1.001):
                with self.subTest(radius=invalid),self.assertRaisesRegex(ValueError,'SSAO radius'):
                    renderer.configure_lighting(day=day,night=dict(lights=[],ssao_radius_m=invalid))
                self.assertEqual(renderer.info()['scene_generation'],generation)
                self.assertAlmostEqual(renderer.info()['ssao_radius_m'],.18)
            self.assertAlmostEqual(render('day'),.06) # Rejection preserved both profiles.
            for boundary in (.005,1.):
                renderer.configure_lighting(day=dict(lights=[],ssao_radius_m=boundary),night=night)
                self.assertAlmostEqual(render('day'),boundary)
        finally:renderer.close()
        self.assertTrue(renderer.info()['closed'])
        self.assertIsNone(renderer.info()['ssao_radius_m'])


@unittest.skipUnless(native_simulation_current(),'Pinned Rust sensor executable missing or stale')
@requires_gpu_test
class NativePresentation(unittest.TestCase):
    def test_textured_room_resize_and_day_night_leave_legacy_sensors_exact(self):
        from assets import ASSETS
        from environment_catalog import load_environment,environment_contract
        from environment_runtime import object_matrix
        from nexus_model import model_contract,forward_kinematics,scene_document,home_position
        from rendering import SceneDescription,SceneSnapshot,OrbitView,renderer_provenance
        from render_nexus import NexusRenderer
        _,digest=model_contract();room=load_environment()
        q={j.attrib['name']:home_position(j.attrib['name']) for j in scene_document().findall('joint') if j.attrib['type']!='fixed'}
        poses=forward_kinematics(q);cameras=json.loads((ASSETS/'assembly.json').read_text(encoding='utf-8'))['cameras']
        scene=SceneDescription(digest,{'urdf':ASSETS/'g1_workbench.urdf'},cameras,environment=room,overview_width=640,overview_height=480)
        snapshot=SceneSnapshot(digest,0,0.,q,{k:v.tolist() for k,v in poses.items()},
            {name:poses[name+'_camera_optical'].tolist() for name in cameras},None,
            environment=dict(contract=environment_contract(room),world_from_objects={o['id']:object_matrix(o).tolist() for o in room['objects']}))
        renderer=NexusRenderer(scene)
        try:
            provenance=renderer_provenance(renderer.info())
            before={name:renderer.render_channels(snapshot,name,OrbitView(),depth=True,segmentation=True) for name in cameras}
            for appearance,size in [('day',(640,480)),('night',(960,540)),('day',(640,480))]:
                view=OrbitView(lookat=np.array([-3.,2.8,.65]),distance=2.5,elevation=-27.,appearance=appearance,viewport_size=size)
                frame,overview_labels=renderer.render_channels(snapshot,'overview',view,depth=True,segmentation=True)
                valid_ids=set(renderer.info()['segmentation_ids'].values())|{0,10001,10002,10003}
                self.assertTrue(set(np.unique(overview_labels))<=valid_ids)
                self.assertEqual(frame.rgb.shape,(size[1],size[0],3))
                self.assertEqual(renderer.info()['overview_presentation']['live_cameras'],1)
            self.assertEqual(renderer.info()['native_camera_count'],4)
            self.assertEqual(set(renderer.info()['presentation_profile']['assets']),{'wood','fabric','metal','concrete','wall'})
            for name,(first,labels) in before.items():
                last,after=renderer.render_channels(snapshot,name,view,depth=True,segmentation=True)
                np.testing.assert_array_equal(first.rgb,last.rgb);np.testing.assert_array_equal(first.depth,last.depth)
                np.testing.assert_array_equal(labels,after)
            self.assertEqual(provenance,renderer_provenance(renderer.info()))
        finally:renderer.close()


if __name__=='__main__':unittest.main()
