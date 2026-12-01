import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

import robot_profiles as profiles
from prepare_ur3_assets import DECLARATION,OUTPUT,checked_file


class RobotProfiles(unittest.TestCase):
    def test_morphology_and_order_are_distinct_not_padded(self):
        g1=profiles.get_profile(profiles.G1_ID);ur3=profiles.get_profile(profiles.UR3_ID)
        self.assertEqual((g1['action_dimension'],ur3['action_dimension']),(16,14))
        self.assertEqual(g1['action_names'][-2:],['left_gripper','right_gripper'])
        self.assertEqual(ur3['action_names'][-2:],['left_gripper','right_gripper'])
        self.assertEqual(ur3['action_units'],['rad']*12+['m','m'])
        self.assertEqual(ur3['camera_channels'],['head','left_wrist','right_wrist'])
        self.assertEqual(profiles.validate_action_layout(profiles.UR3_ID,ur3['action_names']),ur3['action_names'])
        for names in (g1['action_names'],ur3['action_names'][::-1],ur3['action_names']+[0,0]):
            with self.assertRaisesRegex(ValueError,'layout differs'):profiles.validate_action_layout(profiles.UR3_ID,names)

    def test_prepared_arms_are_not_a_runnable_assembly(self):
        with patch.object(profiles,'_prepared_ur3',return_value=True):
            ur3=profiles.get_profile(profiles.UR3_ID)
            self.assertTrue(ur3['arm_geometry_ready']);self.assertFalse(ur3['available'])
            self.assertFalse(ur3['complete_assembly_ready'])
            with self.assertRaisesRegex(ValueError,'not qualified'):profiles.require_runnable_profile(profiles.UR3_ID)
        with self.assertRaises(ValueError):profiles.get_profile('ur3e')
        a=profiles.get_profile(profiles.G1_ID);a['action_names'].clear()
        self.assertEqual(len(profiles.get_profile(profiles.G1_ID)['action_names']),16)

    def test_catalogue_has_no_physics_training_ros_or_asset_tool_imports(self):
        code="import sys;sys.path.insert(0,sys.argv[1]);import robot_profiles as p;p.catalogue();assert not {'numpy','torch','gymnasium','nexus','xacro','trimesh','collada','yaml'}&set(sys.modules)"
        result=subprocess.run([sys.executable,'-I','-S','-c',code,str(Path(__file__).resolve().parent)],capture_output=True,text=True)
        self.assertEqual(result.returncode,0,result.stderr)

    def test_pinned_sources_include_only_ur3_geometry_with_license(self):
        source=json.loads(DECLARATION.read_text(encoding='utf-8'))
        self.assertEqual(source['revision'],'0eb1a861f7772fceb38510d90fa2f98ec668070c')
        paths={i['path'] for i in source['files']}
        self.assertIn('LICENSE',paths)
        self.assertEqual(sum(p.startswith('meshes/ur3/visual/') for p in paths),7)
        self.assertEqual(sum(p.startswith('meshes/ur3/collision/') for p in paths),7)
        self.assertFalse(any(p.startswith('meshes/') and not p.startswith('meshes/ur3/') for p in paths))
        for item in source['files']:
            self.assertIn(source['revision'],item['url']);self.assertEqual(len(item['sha256']),64)

    @unittest.skipUnless((OUTPUT/'prepared.json').is_file(),'Prepared local UR3 cache is optional')
    def test_actual_prepared_urdf_has_two_complete_official_six_axis_chains(self):
        self.assertTrue(profiles.get_profile(profiles.UR3_ID)['arm_geometry_ready'])
        record=json.loads((OUTPUT/'prepared.json').read_text(encoding='utf-8'))
        root=ET.fromstring(checked_file(OUTPUT/'dual_ur3_arms.urdf',record['urdf_sha256']))
        joints=[j for j in root.findall('joint') if j.get('type')!='fixed']
        self.assertEqual([j.get('name') for j in joints],list(profiles.UR3_ACTION_NAMES[:-2]))
        for side in ('left','right'):
            self.assertIsNotNone(root.find(f"link[@name='{side}_tool0']"))
            self.assertIsNotNone(root.find(f"link[@name='{side}_flange']"))
        for mesh in root.iter('mesh'):
            relative=mesh.get('filename');self.assertTrue(relative.startswith('meshes/'))
            self.assertTrue((OUTPUT/relative).is_file());self.assertTrue(relative.endswith('.stl'))
        for side in ('left','right'):
            self.assertEqual(root.find(f"joint[@name='{side}_wrist_3_joint']").get('type'),'continuous')
        self.assertFalse(record['runnable'])

    @unittest.skipUnless((OUTPUT/'gripper-preview.json').is_file(),'Prepared local gripper cache is optional')
    def test_official_gripper_mimic_chain_stays_explicit_not_independent_fake_actions(self):
        record=json.loads((OUTPUT/'gripper-preview.json').read_text(encoding='utf-8'))
        root=ET.fromstring(checked_file(OUTPUT/'dual_ur3_grippers_preview.urdf',record['urdf_sha256']))
        movable=[j for j in root.findall('joint') if j.get('type')!='fixed']
        self.assertEqual(len(movable),24)
        self.assertEqual(sum(j.find('mimic') is None for j in movable),14)
        for side in ('left','right'):
            mimics=[j.find('mimic') for j in movable if j.get('name').startswith(side+'_robotiq') and j.find('mimic') is not None]
            self.assertEqual(len(mimics),5)
            self.assertTrue(all(m.get('joint')==side+'_robotiq_85_left_knuckle_joint' for m in mimics))
            self.assertEqual(sorted(float(m.get('multiplier','1')) for m in mimics),[-1.,-1.,-1.,1.,1.])
        self.assertIsNone(root.find('ros2_control'))
        self.assertFalse(record['complete_assembly']);self.assertFalse(record['runnable'])


if __name__=='__main__':unittest.main()
