"""CPU-only asset identity and unchanged visual guards; no renderer/native owner."""
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np
import zealot_walk23_scene as walk
import zealot_scene as reference


def extended(path):return Path('\\\\?\\'+str(path)) if os.name=='nt' else path


class VisualPathIdentity(unittest.TestCase):
    def setUp(self):
        area=Path(__file__).resolve().parents[2]/'tmp/parallel-development/visual-path-fixtures'
        area.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=area);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)
        self.xml=self.root/'g1-23-zealot.xml';self.xml.write_text('<mujoco/>')
        self.urdf=self.root/'robot.urdf';self.urdf.write_text('<robot name="fixture"/>')
        self.mesh=self.root/'fixture.stl';self.mesh.write_bytes(b'isolated mesh bytes')
        (self.root/'sources.json').write_text(json.dumps(dict(files=[dict(path=self.mesh.name,sha256=hashlib.sha256(self.mesh.read_bytes()).hexdigest())])))
        self.patches=ExitStack();self.addCleanup(self.patches.close)
        for object,name,value in [(walk.stack,'DATA',self.root),(walk.contract,'URDF',self.urdf),(walk,'OUTPUT',self.root)]:
            self.patches.enter_context(patch.object(object,name,value))
        self.bound=self.patches.enter_context(patch.object(walk,'bindings',return_value={'visual':('pelvis',np.eye(4))}))
        self.patches.enter_context(patch.object(walk,'visual_descriptions',return_value=[dict(link='visual',kind='mesh',parameters=dict(filename=self.mesh.name),pose=np.eye(4))]))

    def scene(self,xml=None,urdf=None):
        return SimpleNamespace(assets=dict(zealot_walk23=xml or self.xml,robot_urdf=urdf or self.urdf))

    def test_dos_and_extended_spellings_accept_real_same_files_and_keep_binding(self):
        for xml in [self.xml,extended(self.xml)]:
            for urdf in [self.urdf,extended(self.urdf)]:
                result=walk.walk23_visuals(self.scene(xml,urdf))
                self.assertEqual(result[0]['link'],'pelvis')
                np.testing.assert_array_equal(result[0]['pose'],np.eye(4))

    def test_different_or_nonexistent_assets_are_rejected_before_visual_binding(self):
        wrong=self.root/'different.xml';wrong.write_bytes(self.xml.read_bytes())
        missing=self.root/'missing.xml'
        for key in ['zealot_walk23','robot_urdf']:
            for path in [wrong,extended(wrong),missing,extended(missing)]:
                with self.subTest(key=key,path=path):
                    self.bound.reset_mock();scene=self.scene();scene.assets[key]=path
                    with self.assertRaises((ValueError,FileNotFoundError)):walk.walk23_visuals(scene)
                    self.bound.assert_not_called()

    def test_valid_path_spelling_does_not_bypass_actual_mesh_hash(self):
        self.mesh.write_bytes(b'changed bytes')
        with self.assertRaises(ValueError):walk.walk23_visuals(self.scene(extended(self.xml),extended(self.urdf)))

    def test_reference25_gate_uses_same_identity_without_constructing_renderer(self):
        folder=self.root/'zealot';folder.mkdir()
        asset=folder/'reference.xml';asset.write_text('<mujoco/>')
        wrong=folder/'other.xml';wrong.write_text('<mujoco/>')
        class AfterIdentity(Exception):pass
        with patch.object(reference.stack,'STACK',self.root),patch.object(reference.contract,'ASSET',asset.name),patch.object(reference.ET,'parse',side_effect=AfterIdentity) as parse:
            for path in [asset,extended(asset)]:
                with self.assertRaises(AfterIdentity):reference.reference_visuals(SimpleNamespace(assets={'zealot_reference':path}))
            for path in [wrong,folder/'missing.xml']:
                parse.reset_mock()
                with self.assertRaises((ValueError,FileNotFoundError)):reference.reference_visuals(SimpleNamespace(assets={'zealot_reference':path}))
                parse.assert_not_called()


class ActualWalkBindings(unittest.TestCase):
    def test_real_robot_pivots_and_all_23_hinge_axes_remain_checked(self):
        owners=walk.bindings()  # Parses actual XML/URDF, checks 24 bodies/23 axes.
        self.assertIn('pelvis',owners)
        self.assertEqual(len({owner for owner,_ in owners.values()}),24)


if __name__=='__main__':unittest.main()
