"""CPU geometry regression; no native/GPU process is constructed."""
import hashlib
import unittest
import numpy as np

from environment_catalog import load_environment,environment_contract,SCENE_DIRECTORY
from scene_geometry import mesh_box_intersections,inspect_robot_boxes


class GeometryTests(unittest.TestCase):
    def test_triangle_sat_distinguishes_false_aabb_contact_and_interior(self):
        # Triangle's AABB overlaps a box corner, but its diagonal lies outside.
        vertices=np.array([[0.,2.,0.],[2.,0.,0.],[2.,2.,0.]])
        self.assertEqual(mesh_box_intersections(vertices,[[0,1,2]],np.eye(4),[1.,1.,1.],np.eye(4)),0)
        vertices=np.array([[0.,0.,0.],[2.,0.,0.],[0.,2.,0.]])
        self.assertEqual(mesh_box_intersections(vertices,[[0,1,2]],np.eye(4),[1.,1.,1.],np.eye(4)),1)
        vertices[:,2]=.5
        self.assertEqual(mesh_box_intersections(vertices,[[0,1,2]],np.eye(4),[1.,1.,1.],np.eye(4)),0)

    def test_safe_layout_preserves_legacy_bytes_targets_and_capability_limits(self):
        hashes={'workcell-garment':'fb9a3d3058ff02a3b5f6009dfe1a6c07dfa1f63e0b0042cf933256abd7736db5',
                'workcell-screw':'68bb902dfa34735959b682c3124271062c923c7fe5277c097f3e7df6b1ef9961',
                'workcell-weighing':'14f1f47a55fa1b580c7929f85b91f58c87161d3237d06a58588a33a71b90764b'}
        for name,digest in hashes.items():
            # Text files may check out as CRLF; compare the frozen normalized bytes.
            source=(SCENE_DIRECTORY/(name+'.json')).read_bytes().replace(b'\r\n',b'\n')
            self.assertEqual(hashlib.sha256(source).hexdigest(),digest)
            old=load_environment(name);new=load_environment(name+'-safe-v2')
            self.assertNotEqual(environment_contract(old),environment_contract(new))
            self.assertEqual(old['stations'],new['stations'])
            for a,b in zip(old['objects'],new['objects']):
                if a['semantic']=='worktable':
                    self.assertAlmostEqual(b['position'][0]-b['colliders'][0]['size'][1]/2,.22)
                    self.assertAlmostEqual(b['position'][0]+b['colliders'][0]['size'][1]/2,.90)
                elif a['id']=='screwdriver':self.assertAlmostEqual(b['position'][0]-.05,a['position'][0])
                else:self.assertEqual(a,b)

    def test_legacy29_home_mesh_surfaces_fail_old_tables_and_clear_safe_tables(self):
        from nexus_model import scene_document,forward_kinematics,home_position,joint_limits,mesh_path,stl_mesh
        document=scene_document();poses=forward_kinematics({n:home_position(n) for n in joint_limits()})
        loader=lambda m:stl_mesh(mesh_path(m.get('filename')),tuple(map(float,m.get('scale','1 1 1').split())))
        for name in ('workcell-garment','workcell-screw','workcell-weighing'):
            old=inspect_robot_boxes(document,poses,loader,load_environment(name))
            new=inspect_robot_boxes(document,poses,loader,load_environment(name+'-safe-v2'))
            self.assertEqual({v['link'] for v in old['hits']},{f'{side}_{part}' for side in ('left','right')
                for part in ('wrist_yaw_link','dex1_base_link','wrist_camera_optical')})
            self.assertEqual(new['hits'],[])
            self.assertTrue(new['unsupported_robot_shapes'])
            self.assertEqual(new['unsupported_robot_shapes'],old['unsupported_robot_shapes'])

    def test_new_workbench_selection_uses_safe_ids_and_legacy_still_resolves(self):
        from workcell_catalog import resolve,for_environment
        for cell,name in [('cloth','garment'),('screw','screw'),('scale','weighing')]:
            station=resolve(cell)
            self.assertEqual(station['environment_id'],f'workcell-{name}-safe-v2')
            self.assertEqual(station['environment_contract'],environment_contract(load_environment(station['environment_id'])))
            self.assertNotEqual(station['environment_contract'],environment_contract(load_environment(f'workcell-{name}')))
            station['environment_contract']['sha256']='changed'
            self.assertNotEqual(resolve(cell)['environment_contract']['sha256'],'changed')
            self.assertEqual(for_environment(f'workcell-{name}'),cell)
            self.assertEqual(for_environment(f'workcell-{name}-safe-v2'),cell)

    def test_backend_capture_and_task_guards_precede_side_effects_including_direct_sampling(self):
        from types import SimpleNamespace
        from unittest.mock import MagicMock
        from runtime import Runtime
        from workflow_runtime import Workflows
        for name in ('workcell-garment','workcell-screw','workcell-weighing'):
            runtime=Runtime.__new__(Runtime)
            runtime.sim=SimpleNamespace(environment_contract=environment_contract(load_environment(name)))
            runtime.store=MagicMock()
            for operation in ('collection/start','episode/begin','agent/start','task/save'):
                with self.assertRaisesRegex(ValueError,name+'-safe-v2'):runtime._command(operation,{})
            with self.assertRaisesRegex(ValueError,name+'-safe-v2'):runtime.begin_sampling('manual')
            workflow=Workflows.__new__(Workflows);workflow.runtime=runtime
            with self.assertRaisesRegex(ValueError,name+'-safe-v2'):workflow.command('workflow/task/save',{})
            runtime.store.assert_not_called()

    def test_legacy_startup_preference_moves_to_safe_without_changing_explicit_history_id(self):
        import json,tempfile
        from pathlib import Path
        from types import SimpleNamespace
        from assets import ROOT
        from scene_runtime import Scenes
        scratch=ROOT/'tmp/scene-geometry-audit/preference-tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            path=Path(directory)/'scene-preference.json'
            path.write_text(json.dumps(dict(id='workcell-screw')),encoding='utf-8')
            scenes=Scenes(SimpleNamespace(root=Path(directory),workspace='manipulation'))
            self.assertEqual(scenes.initial['id'],'workcell-screw-safe-v2')
            self.assertEqual(load_environment('workcell-screw')['id'],'workcell-screw')
            self.assertIsNone(scenes.task(load_environment('workcell-screw')))


if __name__=='__main__':unittest.main()
