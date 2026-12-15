"""Real isolated paths: Windows spellings accepted, outside/link targets refused."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from local_paths import confined_path, same_real_path
from rendering import SceneDescription
import assets
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from studio_robotics_display import LocalDisplayInputs


def extended(path):
    return '\\\\?\\' + str(path) if os.name == 'nt' else str(path)


class DisplayLocalPathsTest(unittest.TestCase):
    def setUp(self):
        base=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/display-path-tests'
        base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base)
        self.addCleanup(self.temp.cleanup)
        self.base=Path(self.temp.name)
        self.root=self.base/'project';self.root.mkdir()
        self.outside=self.base/'project-sibling';self.outside.mkdir()
        self.urdf=self.root/'robot.urdf';self.urdf.write_text('<robot name="fixture"/>')
        self.meshes=self.root/'meshes';self.meshes.mkdir()
        (self.outside/'external.urdf').write_text('<robot name="outside"/>')

    def test_equivalent_spellings_accept_real_in_root_files_and_reject_real_external_files(self):
        roots=[str(self.root),extended(self.root)]
        files=[str(self.urdf),extended(self.urdf)]
        if os.name == 'nt':
            roots.append(str(self.root).upper());files.append(extended(self.urdf).upper())
        for root in roots:
            for file in files:
                self.assertTrue(same_real_path(confined_path(file,root),self.urdf))
            for file in [str(self.outside/'external.urdf'),extended(self.outside/'external.urdf')]:
                with self.assertRaisesRegex(ValueError,'outside'):confined_path(file,root)

    def test_scene_description_and_local_display_inputs_share_the_same_boundary(self):
        with patch.object(assets,'ROOT',self.root):
            scene=SceneDescription('fixture',dict(robot_urdf=extended(self.urdf),robot_mesh_root=str(self.meshes)),{})
            options,meshes=scene.robot_assets()
            self.assertTrue(same_real_path(options['urdf_path'],self.urdf))
            self.assertTrue(same_real_path(meshes,self.meshes))
            scene.assets['robot_mesh_root']=extended(self.outside)
            with self.assertRaisesRegex(ValueError,'belong to the project'):scene.robot_assets()
        recipe=self.root/'recipe.json';recipe.write_text('{}')
        pose=self.root/'pose.bin';pose.write_bytes(b'fixture')
        first=dict(pid=42,slot=1,size=[320,240],identity=dict(recipe_path=extended(recipe),
            pose_path=str(pose),interest_path=extended(self.root/'view-interest')))
        with patch.dict(os.environ,DOROBOT_ROBOTICS_DATA_ROOT=extended(self.root)):
            inputs=LocalDisplayInputs(first)
            self.assertTrue(same_real_path(inputs.recipe_path,recipe))
            with self.assertRaisesRegex(ValueError,'outside'):inputs.checked(self.outside/'external.urdf')
            first['identity']['interest_path']=str(self.outside/'view-interest')
            with self.assertRaisesRegex(ValueError,'outside'):LocalDisplayInputs(first)

    def test_real_link_or_junction_escape_is_refused_for_existing_and_future_files(self):
        link=self.root/'redirect'
        if os.name == 'nt':
            # Both targets are isolated fixture descendants. No user paths or
            # deletion shell is involved; rmtree removes junctions as links.
            result=subprocess.run(['cmd','/d','/c','mklink','/J',str(link),str(self.outside)],
                capture_output=True,timeout=5)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertTrue(link.is_junction())
        else:link.symlink_to(self.outside,target_is_directory=True)
        for spelling in [str(link/'external.urdf'),extended(link/'external.urdf')]:
            with self.assertRaisesRegex(ValueError,'outside'):confined_path(spelling,self.root)
        with self.assertRaisesRegex(ValueError,'outside'):
            confined_path(link/'future-interest',self.root,strict=False)
        with patch.object(assets,'ROOT',self.root):
            scene=SceneDescription('fixture',dict(robot_urdf=str(self.urdf),robot_mesh_root=str(link)),{})
            with self.assertRaisesRegex(ValueError,'belong to the project'):scene.robot_assets()
        with patch.dict(os.environ,DOROBOT_ROBOTICS_DATA_ROOT=str(self.root)):
            with self.assertRaisesRegex(ValueError,'outside'):LocalDisplayInputs.checked(link/'external.urdf')


if __name__=='__main__':unittest.main()
