"""CPU-only synthetic data fixtures using read-only 9bfd assets; no capture/training qualification."""
import copy
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import numpy as np

from assets import ROOT
from ur3_hand_e_model import HandECandidateModel,PROFILE_ID,ACTION_NAMES,PHYSICAL_NAMES,SLIDERS
from ur3_hand_e_adapter import ASSEMBLY_SHA256
from robot_contracts import (freeze_robot_contract,resolve_robot_contract,camera_shapes,camera_calibration,
    data_physics,hand_e_bundle_payload,verify_hand_e_bundle_assets,model_for_profile)
from physics_contract import physics_contract,CONTACT_VARIANT
from scene_profiles import observation_contract
from environment_catalog import load_environment,environment_contract
from dataset import Store,validate_state
from vla import action_label,export
from train_bundle import verify_bundle

ASSET=ROOT/'tmp/ur3-hande-product/qualification/a'/ASSEMBLY_SHA256


@unittest.skipUnless((ASSET/'assembly.json').is_file(),'Explicit local 9bfd assets are required; no discovery/fallback')
class HandEDataFixtures(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.model=HandECandidateModel(ASSET);cls.robot=freeze_robot_contract(cls.model)

    def setUp(self):
        base=ROOT/'tmp/ur3-hande-data/fixtures';base.mkdir(parents=True,exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.area.cleanup)
        self.root=Path(self.area.name)

    def frame(self,tick=0):
        requested=self.model.targets([0.]*12+[.03,.04]);names=list(reversed(PHYSICAL_NAMES))
        measured=dict(requested);measured[SLIDERS['left'][0]]=-.000009;measured[SLIDERS['left'][1]]=.006
        return dict(fixture=True,fixture_origin='Synthetic CPU data; not native capture',
            robot_profile_id=PROFILE_ID,robot_contract=copy.deepcopy(self.robot),model_sha256=self.model.digest,
            action_names=list(ACTION_NAMES),joint_names=names,joint_positions=[measured[n] for n in names],
            joint_velocities=[0.]*16,target_positions=[requested[n] for n in names],
            commanded_positions=[requested[n] for n in names],motor_targets=[requested[n] for n in names],
            observation=self.model.observe(measured)['state'],action=self.model.observe(requested)['state'],
            hand_e_measured=dict(raw_fingers={'left':dict(positions_m=[-.000009,.006])}),
            sequence=tick,sim_time=tick*.1,physics_contract=physics_contract('fixed',variant=CONTACT_VARIANT),
            environment_contract=environment_contract(load_environment('flat')),world_from_objects={},
            observation_profile=observation_contract('nexus-balanced-rgbd-v2'),
            sensor_sampling_contract=copy.deepcopy(self.model.sensor_sampling),camera_calibration=camera_calibration({'robot_contract':self.robot}),
            world_from_optical={name:np.eye(4).tolist() for name in self.model.sensor_sampling},
            end_effectors={side:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for side in ('left','right')},
            renderer={'backend':'cpu-fixture'})

    def test_exact_contract_and_camera_parser_do_not_enable_runtime_factory(self):
        value={'robot_contract':self.robot}
        self.assertEqual(resolve_robot_contract(value,verify_model=True,prepared_model=self.model),self.robot)
        self.assertEqual(camera_shapes(value),{n:(480,640) for n in self.model.sensor_sampling})
        self.assertEqual(camera_calibration(value),self.model.sensor_sampling)
        with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
            with self.assertRaises(ValueError):model_for_profile(PROFILE_ID)
        for key in ('model_sha256','sensor_sampling_contract','action_names','action_units'):
            bad=copy.deepcopy(value)
            bad['robot_contract'][key]='unknown' if key=='model_sha256' else []
            with self.subTest(key=key),self.assertRaises(ValueError):resolve_robot_contract(bad)

    def test_fourteen_labels_use_both_fingers_and_native_name_order(self):
        frame=self.frame();before=copy.deepcopy(frame)
        label=action_label(frame,'requested_target')
        self.assertEqual(label.shape,(14,));self.assertEqual(label.dtype,np.float32)
        np.testing.assert_allclose(label[-2:],[.03,.04],atol=1e-8,rtol=0)
        self.assertEqual(frame,before)
        self.assertAlmostEqual(frame['observation'][-2],.044009)
        self.assertEqual(frame['joint_positions'][frame['joint_names'].index(SLIDERS['left'][0])],-.000009)
        self.assertEqual(action_label(frame,'slewed_command').shape,(14,))

    def test_requested_target_rejects_partial_other_model_and_out_of_bounds_without_clipping(self):
        for mutate in (lambda f:f['joint_names'].__setitem__(0,'unknown'),lambda f:f['target_positions'].pop(),
                lambda f:f['target_positions'].__setitem__(0,float('nan')),
                lambda f:f['target_positions'].__setitem__(f['joint_names'].index(SLIDERS['left'][0]),-.000009),
                lambda f:f.__setitem__('action_names',list(ACTION_NAMES[:-2]))):
            frame=self.frame();mutate(frame)
            with self.assertRaises(ValueError):action_label(frame,'requested_target')
        with self.assertRaises(ValueError):action_label(self.frame(),'requested_target',robot_model=type('Wrong',(),{'profile':'g1','digest':'f'*64})())

    def test_contact_physics_is_explicit_and_measurements_remain_unclipped(self):
        frame=self.frame();validate_state(frame,self.model.digest,robot_contract=self.robot)
        for physics in (None,physics_contract(),physics_contract(legacy=True)):
            bad=copy.deepcopy(frame);bad['physics_contract']=physics
            with self.subTest(physics=physics),self.assertRaises(ValueError):data_physics(bad)
            with self.assertRaises(ValueError):validate_state(bad,self.model.digest,robot_contract=self.robot)
        bad=copy.deepcopy(frame);bad['camera_calibration']['head']['width']=320
        with self.assertRaises(ValueError):validate_state(bad,self.model.digest,robot_contract=self.robot)
        for field in ('joint_positions','joint_velocities','commanded_positions','target_positions','motor_targets'):
            bad=copy.deepcopy(frame);bad[field]=bad[field][:-1]
            with self.subTest(field=field),self.assertRaises(ValueError):validate_state(bad,self.model.digest,robot_contract=self.robot)
        bad=copy.deepcopy(frame);bad['joint_names'][0]=bad['joint_names'][1]
        with self.assertRaises(ValueError):validate_state(bad,self.model.digest,robot_contract=self.robot)
        for field in ('joint_positions','joint_velocities','commanded_positions','target_positions','motor_targets','observation','action'):
            for value in (True,'0',float('nan')):
                bad=copy.deepcopy(frame);bad[field][0]=value
                with self.subTest(field=field,value=value),self.assertRaises(ValueError):validate_state(bad,self.model.digest,robot_contract=self.robot)

    def test_asset_manifest_is_relative_complete_and_rejects_unknown_payload(self):
        manifest,payload=hand_e_bundle_payload({'robot_contract':self.robot},prepared_model=self.model)
        self.assertTrue(any(n.endswith('/UR-LICENSE') for n in payload))
        self.assertFalse(any('tmp/' in n or Path(n).is_absolute() or '..' in Path(n).parts for n in payload))
        root=self.root/'package';root.mkdir()
        for name,raw in payload.items():
            path=root/name;path.parent.mkdir(parents=True,exist_ok=True);path.write_bytes(raw)
        value=dict(robot_contract=self.robot,robot_asset_manifest=manifest)
        self.assertEqual(verify_hand_e_bundle_assets(root,value).digest,self.model.digest)
        bad=copy.deepcopy(value);bad['robot_asset_manifest']['directory']='../../escape'
        with self.assertRaises(ValueError):verify_hand_e_bundle_assets(root,bad)
        for field in ('bytes','sha256'):
            bad=copy.deepcopy(value);name=next(iter(bad['robot_asset_manifest']['files']))
            bad['robot_asset_manifest']['files'][name][field]=0 if field=='bytes' else 'f'*64
            with self.subTest(field=field),self.assertRaises(ValueError):verify_hand_e_bundle_assets(root,bad)
        bad=copy.deepcopy(value);bad['robot_asset_manifest']['files']['../private-config.json']={'bytes':2,'sha256':'f'*64}
        with self.assertRaises(ValueError):verify_hand_e_bundle_assets(root,bad)
        with patch('pathlib.Path.is_junction',autospec=True,side_effect=lambda p:p==root/manifest['directory']),patch('ur3_hand_e_model.HandECandidateModel') as constructor:
            with self.assertRaisesRegex(ValueError,'linked paths'):verify_hand_e_bundle_assets(root,value)
            constructor.assert_not_called()
        extra=root/manifest['directory']/'private-config.json';extra.write_text('{}')
        with self.assertRaisesRegex(ValueError,'unknown or missing'):verify_hand_e_bundle_assets(root,value)

    def test_store_and_offline_package_roundtrip_are_fixture_only_and_package_root_independent(self):
        store=Store(self.root/'data')
        # Only resource location is supplied explicitly. Readiness/factory/physics are never patched.
        import robot_contracts
        original=robot_contracts.data_model
        def selected(value,**kw):return original(value,prepared_model=kw.get('prepared_model') or self.model)
        with patch.object(robot_contracts,'data_model',side_effect=selected):
            task=store.save_task('hande-fixture','CPU fixture','Fixture: preserve both arms and all cameras.',
                robot_contract=self.robot,physics_contract=physics_contract('fixed',variant=CONTACT_VARIANT))
            for episode in range(2):
                store.begin(task['id'],'cpu-fixture',self.model.digest,robot_contract=self.robot,
                    physics_contract=task['physics_contract'],sensor_sampling_contract=self.model.sensor_sampling)
                for tick in range(2):
                    frame=self.frame(tick)
                    images={n:np.zeros((480,640,3),np.uint8) for n in self.model.sensor_sampling}
                    depths={n:np.zeros((480,640),np.float32) for n in self.model.sensor_sampling}
                    store.append(frame,images,depths)
                store.finish(True,None)
            validation=store.validate(task['id'])
            self.assertTrue(validation['valid'],validation['errors']);self.assertEqual(validation['samples'],4)
            out=self.root/'export';out.mkdir()
            export(dict(output=str(out),task_id=task['id'],steps=2),store,validation,prepared_model=self.model)
        extracted=self.root/'extracted';extracted.mkdir()
        with zipfile.ZipFile(out/'training-bundle.zip') as archive:
            self.assertNotIn('data/g1_workbench/assembly.json',archive.namelist())
            self.assertFalse(any('custom-dex1' in n or n.endswith('.step') for n in archive.namelist()))
            archive.extractall(extracted)
        spec,_=verify_bundle(extracted)
        self.assertEqual(spec['action_names'],list(ACTION_NAMES));self.assertTrue(spec['validation']['smoke_only'])
        # Separate interpreter resolves its own extracted model; no local canonical cache or simulation is needed.
        code="import sys;sys.path.insert(0,sys.argv[1]);from train_bundle import verify_bundle;from vla import action_label;s,_=verify_bundle(sys.argv[2]);assert len(s['action_names'])==14;assert not any(n in sys.modules for n in ('torch','lerobot','mujoco'));print('fixture-only package verified')"
        probe=subprocess.run([sys.executable,'-I','-c',code,str(extracted/'tools/g1_workbench'),str(extracted)],cwd=extracted,capture_output=True,text=True,timeout=30)
        self.assertEqual(probe.returncode,0,probe.stderr)

    def canonical_validation_probe(self,bundle):
        command=[sys.executable,str(ROOT/'tools/g1_workbench/manage.py'),'train-bundle',str(bundle),'--validate-only']
        actual=subprocess.run(command,cwd=ROOT,capture_output=True,text=True,timeout=30)
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertTrue(json.loads(actual.stdout)['valid'])
        # Instrument only the subprocess transport in a fresh interpreter so
        # an audit hook covers the canonical validation child implementation.
        # The real uninstrumented canonical command above is also executed.
        code='''import os,sys,runpy
from pathlib import Path
from unittest.mock import patch
project=Path(sys.argv[1]);bundle=Path(sys.argv[2]);sys.path.insert(0,str(project/'tools/g1_workbench'))
forbidden=os.path.normcase(str(project/'.cache/robot-profiles'))+os.sep
def audit(event,args):
 if event=='open' and isinstance(args[0],(str,bytes,os.PathLike)):
  name=os.path.normcase(os.path.abspath(os.fsdecode(args[0])))
  if name.startswith(forbidden):raise AssertionError('Canonical local robot cache was read')
sys.addaudithook(audit)
import manage
def validation_child(command,**kw):
 assert Path(command[1])==project/'tools/g1_workbench/train_bundle.py'
 assert '--validate-only' in command
 previous=sys.argv;sys.argv=command[1:]
 try:
  try:runpy.run_path(command[1],run_name='__main__')
  except SystemExit as error:return error.code or 0
 finally:sys.argv=previous
sys.argv=['manage.py','train-bundle',str(bundle),'--validate-only']
with patch.object(manage.subprocess,'call',side_effect=validation_child):
 assert manage.main()==0
'''
        guarded=subprocess.run([sys.executable,'-I','-c',code,str(ROOT),str(bundle)],cwd=ROOT,capture_output=True,text=True,timeout=30)
        self.assertEqual(guarded.returncode,0,guarded.stderr)
        self.assertTrue(json.loads(guarded.stdout)['valid'])
        return dict(actual_argv=command,actual_exit=actual.returncode,audit_child_exit=guarded.returncode,
            actual_stdout=actual.stdout,actual_stderr=actual.stderr,audit_child_stdout=guarded.stdout,audit_child_stderr=guarded.stderr,
            audit_scope='Fresh interpreter canonical manage dispatch; only child process transport instrumented; project robot-cache open forbidden')

    def test_canonical_cross_root_validation_and_release_use_same_prepared_context(self):
        self.test_store_and_offline_package_roundtrip_are_fixture_only_and_package_root_independent()
        self.cross_root_evidence={'non_release':self.canonical_validation_probe(self.root/'extracted')}
        from data_releases import DataWorkspace
        from training_batches import PreparedSampler
        from vla import selected_frames
        store=Store(self.root/'data');workspace=DataWorkspace(store.root)
        for index,episode in enumerate(store.episodes()):
            workspace.review_episode(episode['id'],dict(decision='accepted',outcome='unknown',notes='Synthetic CPU fixture, no measured task outcome',source_group='fixture-'+str(index)))
        release=workspace.build_release(dict(task_id='hande-fixture',release_id='fixture-release'),prepared_model=self.model)
        validation=workspace.validate_release(release['id'],prepared_model=self.model)
        self.assertTrue(validation['valid'],validation['errors'])
        sampler=PreparedSampler(selected_frames(store,validation['training'],workspace.release(release['id'])),
            'requested_target',prepared_model=self.model)
        self.assertTrue(all(labels.shape[1]==14 for labels in sampler.labels))
        from vla import run
        validation_out=self.root/'vla-validation'
        run(dict(kind='validate',output=str(validation_out),data_root=str(store.root),task_id='hande-fixture'),prepared_model=self.model)
        self.assertTrue(json.loads((validation_out/'validation.json').read_text())['valid'])
        self.assertNotIn(str(self.model.asset_root),(validation_out/'config.json').read_text())
        out=self.root/'release-export';out.mkdir()
        export(dict(output=str(out),task_id='hande-fixture',release_id=release['id'],steps=2),store,validation,prepared_model=self.model)
        extracted=self.root/'release-extracted';extracted.mkdir()
        with zipfile.ZipFile(out/'training-bundle.zip') as archive:archive.extractall(extracted)
        self.cross_root_evidence['release']=self.canonical_validation_probe(extracted)
        raw=json.dumps(json.loads((extracted/'training-spec.json').read_text(encoding='utf8')))
        self.assertNotIn(str(self.model.asset_root),raw)

    def test_explicit_prepared_context_cannot_change_model_or_runtime_readiness(self):
        from training_batches import PreparedSampler
        from vla import run
        frame=self.frame();episode=dict(robot_contract=self.robot)
        other=copy.copy(self.model);other.digest='f'*64
        with self.assertRaises(ValueError):resolve_robot_contract({'robot_contract':self.robot},verify_model=True,prepared_model=other)
        with self.assertRaises(ValueError):PreparedSampler([(self.root,episode,[frame])],'requested_target',prepared_model=other)
        # The data context is never permission to start a real training job.
        store=Store(self.root/'rejection-data');task=dict(id='fixture',instruction='CPU rejection fixture',robot_contract=self.robot,
            physics_contract=physics_contract('fixed',variant=CONTACT_VARIANT))
        with patch('vla.setup_policy',side_effect=AssertionError('A learner was allocated')) as learner:
            with self.assertRaises(ValueError):run(dict(kind='vla_train',output=str(self.root/'rejected'),data_root=str(store.root),
                task_id='fixture',task_snapshot=task),prepared_model=self.model)
            learner.assert_not_called()


if __name__=='__main__':unittest.main()
