"""CPU metadata/asset rejection fixtures; no native physics, rendering or training."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

import prepare_ur3_hand_e as prepare
from ur3_hand_e_model import (ROOT,PROFILE_ID,ACTION_NAMES,PHYSICAL_NAMES,CAMERAS,
    READINESS,HandECandidateModel,canonical,sha,validate_prepared,safe_file)


class HandEAssetContracts(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/ur3-hande-product/unit-fixtures';base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name);self.model=self.root/'candidate';self.model.mkdir()
        robot=ET.Element('robot',name='candidate-fixture')
        ET.SubElement(robot,'link',name='world')
        for name in PHYSICAL_NAMES:
            ET.SubElement(robot,'link',name=name+'_link')
            finger=name.endswith('_finger_joint');node=ET.SubElement(robot,'joint',name=name,type='prismatic' if finger else 'revolute')
            ET.SubElement(node,'parent',link='world');ET.SubElement(node,'child',link=name+'_link')
            ET.SubElement(node,'limit',lower='0' if finger else '-6.283185307179586',upper='.025' if finger else '6.283185307179586',effort='8',velocity='.075')
        (self.model/'dual_ur3_hand_e.urdf').write_bytes(ET.tostring(robot))
        self.design=json.loads(prepare.DESIGN.read_text(encoding='utf-8'));sensor=prepare.sampling(self.design)
        controller=dict(id='unit-fixture',qualified=False)
        contract=dict(schema='dorobot.dual-ur3-hand-e-candidate.v1',profile_id=PROFILE_ID,
            action_names=list(ACTION_NAMES),action_units=['rad']*12+['m']*2,state_dimension=14,physical_state_dimension=16,
            physical_state_names=list(PHYSICAL_NAMES),physical_state_units=['rad']*12+['m']*4,qualified=False,readiness=READINESS,
            controller=controller,controller_sha256=sha(canonical(controller)),sensor_sampling=sensor,
            camera_calibration_sha256=sha(canonical(sensor)),physics_identity=dict(status='unqualified',production_recipe=None))
        urdf=sha((self.model/'dual_ur3_hand_e.urdf').read_bytes())
        self.record=dict(schema='dorobot.dual-ur3-hand-e-assets.v1',profile_id=PROFILE_ID,qualified=False,readiness=READINESS,
            urdf_sha256=urdf,files={'dual_ur3_hand_e.urdf':urdf},contract=contract,sensor_sampling=sensor)
        self.save()

    def save(self):prepare.write_json(self.model/'assembly.json',self.record)

    def test_fourteen_targets_preserve_all_sixteen_asymmetric_measured_coordinates(self):
        model=HandECandidateModel(self.model)
        measured=model.targets([0.]*12+[.05,.025])
        self.assertEqual(len(measured),16);self.assertEqual(measured['right_left_finger_joint'],.0125)
        measured['left_left_finger_joint']=.005;measured['left_right_finger_joint']=.015
        before=deepcopy(measured);state=model.observe(measured)
        self.assertEqual(len(state['state']),14);self.assertEqual(len(state['physical_positions']),16)
        self.assertAlmostEqual(state['state'][-2],.03)
        self.assertAlmostEqual(state['measured_sliders']['left']['opening_midpoint_x_m'],-.005)
        self.assertEqual(measured,before);self.assertFalse(model.qualified)
        self.assertEqual(len(model.arm('left')['joint_names']),6)
        self.assertNotEqual(model.arm('left')['device_tcp_link'],model.arm('left')['contact_link'])

    def test_invalid_action_shape_nonfinite_bool_and_bounds_never_become_another_profile(self):
        model=HandECandidateModel(self.model)
        for action in (None,[0.]*12,[0.]*16,[float('nan')]+[0.]*13,[True]+[0.]*13,[7.]+[0.]*13,[0.]*12+[-.001,.05],[0.]*12+[.051,.05]):
            with self.subTest(action=action),self.assertRaises(ValueError):model.targets(action)
        measured=model.targets([0.]*12+[.05,.05]);measured.pop('left_left_finger_joint')
        with self.assertRaisesRegex(ValueError,'sixteen'):model.observe(measured)
        with self.assertRaisesRegex(ValueError,'Both'):model.width_from_joint_state('left',measured)
        with self.assertRaisesRegex(ValueError,'Unknown'):model.arm('middle')

    def test_candidate_hash_camera_and_readiness_are_semantic_rejections(self):
        for field,value in [('action_names',list(reversed(ACTION_NAMES))),('physical_state_dimension',14),('qualified',True),('camera_calibration_sha256','f'*64)]:
            original=deepcopy(self.record);self.record['contract'][field]=value;self.save()
            with self.subTest(field=field),self.assertRaises(ValueError):validate_prepared(self.model)
            self.record=original
        self.record['readiness']=dict(READINESS,runtime=True);self.save()
        with self.assertRaisesRegex(ValueError,'readiness'):validate_prepared(self.model)
        self.record['readiness']=READINESS;self.save()
        (self.model/'dual_ur3_hand_e.urdf').write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError,'checksum'):validate_prepared(self.model)

    def test_safe_path_rejection_only_uses_the_created_isolated_fixture(self):
        for relative in ('../outside','meshes/../../outside','C:/outside','meshes\\outside'):
            with self.subTest(relative=relative),self.assertRaises(ValueError):safe_file(self.model,relative)
        self.assertTrue((self.model/'assembly.json').is_file())

    def test_fixed_identity_calibration_matches_existing_native_sampling_contract(self):
        sensor=prepare.sampling(self.design)
        for name,link in CAMERAS.items():
            self.assertEqual(sensor[name]['link'],link);p=sensor[name]['projection']
            self.assertEqual((p['width'],p['height'],p['native_width'],p['native_height']),(640,480,640,480))
            self.assertEqual(p['intrinsics'],p['native_intrinsics']);self.assertIn('depth/segmentation nearest',p['mapping'])
            self.assertEqual(p['depth_axis'],'optical +Z')
        changed=deepcopy(self.design);changed['camera']['K'][0][2]=300.
        with self.assertRaisesRegex(ValueError,'identity calibration'):prepare.sampling(changed)

    def test_failed_stage_preserves_pointer_and_cleans_only_its_owned_fixture(self):
        # Real publication-stage lifecycle with an injected build failure; no GPU.
        source=self.root/'source';source.mkdir();(source/'LICENSE').write_bytes(b'fixture')
        declaration=dict(repository='fixture',revision='fixture',files=[dict(path='LICENSE',sha256=sha(b'fixture'))],arm_declaration='arms.json')
        prepare.write_json(self.root/'arms.json',declaration);prepare.write_json(self.root/'sources.json',declaration)
        prepare.write_json(self.root/'design.json',self.design)
        output=self.root/'publication';output.mkdir();(output/'current.json').write_bytes(b'previous pointer')
        with patch.object(prepare,'ROOT',self.root),patch.object(prepare,'DECLARATION',self.root/'sources.json'),patch.object(prepare,'DESIGN',self.root/'design.json'),patch.object(prepare,'asset_versions',return_value={}),patch.object(prepare,'build',side_effect=RuntimeError('injected build failure')):
            with self.assertRaisesRegex(RuntimeError,'injected'):prepare.prepare(output,arm_source=source,hande_source=source)
        self.assertEqual((output/'current.json').read_bytes(),b'previous pointer')
        self.assertEqual([p.name for p in output.iterdir()],['current.json'])

    def test_catalogue_remains_preparing_and_factory_rejects_even_prepared_assets(self):
        import robot_profiles as profiles
        from robot_contracts import model_for_profile
        with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
            profile=profiles.get_profile(PROFILE_ID)
        self.assertEqual(profile['status'],'preparing');self.assertFalse(profile['available']);self.assertFalse(profile['complete_assembly_ready'])
        for capability in ('assembly_runtime','capture_contract','manual_capture','automatic_teacher','policy_adapter'):
            self.assertFalse(profile['readiness'][capability])
        self.assertTrue(profile['readiness']['training_adapter'])
        self.assertEqual(profile['action_names'],list(ACTION_NAMES))
        self.assertEqual(profile['physical_state_dimension'],16);self.assertIsNone(profile['physics_recipe'])
        with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
            with self.assertRaises(ValueError):profiles.require_runnable_profile(PROFILE_ID)
        for require_ready in (True,False):
            with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
                with self.assertRaises((ValueError,FileNotFoundError)):model_for_profile(PROFILE_ID,require_ready=require_ready)

    def test_lightweight_catalogue_import_has_no_asset_or_device_dependency(self):
        code="import sys;sys.path.insert(0,sys.argv[1]);import robot_profiles as p;v=p.get_profile(p.UR3_HAND_E_ID);assert not {'numpy','scipy','xacro','trimesh','collada','torch','mujoco','native_simulation','render_nexus'}&set(sys.modules)"
        result=subprocess.run([sys.executable,'-I','-S','-c',code,str(Path(__file__).parent)],capture_output=True,text=True)
        self.assertEqual(result.returncode,0,result.stderr)

    def test_sources_are_pinned_bsd_and_exclude_step_and_experimental_outputs(self):
        declaration=json.loads(prepare.DECLARATION.read_text(encoding='utf-8'))
        self.assertEqual(declaration['revision'],'2aa9724d6f74a24595ae1eadd9eae0176d447966')
        self.assertEqual(len(declaration['files']),10)
        self.assertEqual({n['path'] for n in declaration['files'] if n['path'].endswith('LICENSE')},{'LICENSE','grippers/LICENSE'})
        for item in declaration['files']:
            self.assertEqual(item['url'],f"https://raw.githubusercontent.com/{declaration['repository']}/{declaration['revision']}/{item['path']}")
            self.assertNotIn('tmp/',item['url']);self.assertFalse(item['path'].lower().endswith(('.step','.stp')))
        self.assertEqual(self.design['coupler']['kind'],'independently-authored-solid-cylinder-envelope')
        self.assertFalse(self.design['hardware_fit_verified']);self.assertIsNone(self.design['physics']['production_recipe'])

    def test_authored_source_identity_normalizes_lf_but_vendor_checks_remain_raw(self):
        lf=self.root/'source-lf.json';crlf=self.root/'source-crlf.json'
        lf.write_bytes(b'{\n  "fixture": true\n}\n');crlf.write_bytes(lf.read_bytes().replace(b'\n',b'\r\n'))
        self.assertEqual(prepare.source_sha(lf),prepare.source_sha(crlf))
        self.assertNotEqual(sha(lf.read_bytes()),sha(crlf.read_bytes()))
        with self.assertRaisesRegex(ValueError,'checksum'):prepare.checked_file(crlf,sha(lf.read_bytes()))


if __name__=='__main__':unittest.main()
