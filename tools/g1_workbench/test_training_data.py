"""Finite dataset/package/checkpoint boundary checks; no model training or service."""
from test_support import requires_gpu_test
import json
from pathlib import Path
import tempfile
import unittest
import zipfile
import numpy as np
from PIL import Image

from assets import ROOT
from checkpoints import checkpoint_steps,publish_checkpoint
from dataset import Store,atomic_json
from simulation import Simulation,CAMERAS
from scene_profiles import observation_contract
from physics_contract import physics_contract
from train_bundle import verify_bundle
from vla import export,run,validate_statistics,validate_checkpoint_task,evaluation_side,validate_job_parameters


@requires_gpu_test
class DatasetTraining(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=base)
        self.root=Path(self.temporary.name);self.store=Store(self.root/'data')
        # Preserve the v1 export/legacy fixtures explicitly. New-task v2
        # defaults and v1/v2 rejection are verified as separate contracts.
        self.store.save_task('reach','Reach','Move the left gripper to the red target.',
            observation_profile=observation_contract('nexus-balanced-v1'))
        self.sim=Simulation(render=False,observation_profile='nexus-balanced-v1')
        images={camera:np.full((480,640,3),127,np.uint8) for camera in CAMERAS}
        depth={camera:np.full((480,640),.2,np.float32) for camera in CAMERAS}
        self.store.begin('reach','test-only',self.sim.digest)
        for _ in range(3):
            state=self.sim.state();state['world_from_optical']=self.sim.render_snapshot().world_from_optical
            self.store.append(state,images,depth);self.sim.step(.1)
        self.episode=self.store.finish(True);self.directory=self.store.root/'episodes'/self.episode['id']

    def tearDown(self):
        self.sim.close();self.temporary.cleanup()

    def test_bad_time_action_order_and_depth_are_rejected(self):
        path=self.directory/'000001.json';original=path.read_bytes()
        for field,value in [('sim_time',float('nan')),('action_names',list(reversed(self.sim.state()['action_names'])))]:
            state=json.loads(original);state[field]=value;path.write_text(json.dumps(state),encoding='utf-8')
            self.assertFalse(self.store.validate('reach')['valid'])
            path.write_bytes(original)
        np.savez_compressed(self.directory/'000001-depth.npz',**{camera:np.zeros((480,640),np.float64) for camera in CAMERAS})
        self.assertFalse(self.store.validate('reach')['valid'])

    def test_content_fingerprint_changes_for_valid_changed_pixels(self):
        before=self.store.validate('reach');self.assertTrue(before['valid'],before['errors'])
        Image.fromarray(np.zeros((480,640,3),np.uint8)).save(self.directory/'000001-head.png')
        after=self.store.validate('reach');self.assertTrue(after['valid'],after['errors'])
        self.assertNotEqual(before['dataset_sha256'],after['dataset_sha256'])

    def test_interrupted_discard_cannot_be_promoted_again(self):
        item=self.store.begin('reach','test-only',self.sim.digest)
        recovered=Store(self.store.root);recovered.update_episode(item['id'],'discarded')
        with self.assertRaises(ValueError):recovered.update_episode(item['id'],'saved')

    def test_validation_cancel_callback_is_respected(self):
        with self.assertRaises(InterruptedError):self.store.validate('reach',cancelled=lambda:True)

    def test_missing_legacy_profiles_validate_without_rewriting_recordings(self):
        paths=[self.store.root/'tasks/reach.json',self.directory/'episode.json',*[self.directory/f'{i:06d}.json' for i in range(3)]]
        for path in paths:
            value=json.loads(path.read_text(encoding='utf-8'));value.pop('observation_profile',None);atomic_json(path,value)
        original={path:path.read_bytes() for path in paths}
        report=self.store.validate('reach')
        self.assertTrue(report['valid'],report['errors'])
        self.assertEqual(report['observation_profile'],observation_contract('legacy-v1'))
        self.assertEqual(original,{path:path.read_bytes() for path in paths})

    def test_mixed_observation_profile_is_rejected_before_recording_or_training(self):
        for profile in ('balanced-v1','nexus-balanced-rgbd-v2'):
            with self.subTest(profile=profile):
                changed=observation_contract(profile)
                with self.assertRaisesRegex(ValueError,'profile differs'):
                    self.store.begin('reach','test-only',self.sim.digest,observation_profile=changed)
                self.assertIsNone(self.store.active)
                for path in (self.directory/'episode.json',self.directory/'000001.json'):
                    before=path.read_bytes();value=json.loads(before);value['observation_profile']=changed;atomic_json(path,value)
                    report=self.store.validate('reach');self.assertFalse(report['valid'])
                    self.assertTrue(any('observation profile' in e for e in report['errors']),report['errors'])
                    path.write_bytes(before)

    def test_profile_change_during_capture_writes_no_frame(self):
        self.store.begin('reach','test-only',self.sim.digest)
        state=self.sim.state();state['observation_profile']=observation_contract('balanced-v1')
        with self.assertRaisesRegex(ValueError,'no frame was written'):self.store.append(state,{}, {})
        self.assertEqual(self.store.active['frames'],0)
        self.assertEqual(list((self.store.root/'episodes'/self.store.active['id']).iterdir()),[self.store.root/'episodes'/self.store.active['id']/'episode.json'])

    def test_mixed_engine_rejected_without_relabeling_episodes(self):
        legacy=physics_contract(legacy=True)
        with self.assertRaisesRegex(ValueError,'physics engine/controller differs'):
            self.store.begin('reach','test-only',self.sim.digest,physics_contract=legacy)
        self.assertIsNone(self.store.active)
        for path in (self.directory/'episode.json',self.directory/'000001.json'):
            before=path.read_bytes();value=json.loads(before);value['physics_contract']=legacy;atomic_json(path,value)
            report=self.store.validate('reach');self.assertFalse(report['valid'])
            self.assertTrue(any('physics engine/controller' in e.lower() for e in report['errors']),report['errors'])
            path.write_bytes(before)

    def test_legacy_data_without_engine_fields_is_preserved_as_legacy(self):
        paths=[self.store.root/'tasks/reach.json',self.directory/'episode.json',*[self.directory/f'{i:06d}.json' for i in range(3)]]
        for path in paths:
            value=json.loads(path.read_text(encoding='utf-8'));value.pop('physics_contract',None);atomic_json(path,value)
        original={path:path.read_bytes() for path in paths}
        report=self.store.validate('reach')
        self.assertTrue(report['valid'],report['errors']);self.assertEqual(report['physics_contract'],physics_contract(legacy=True))
        self.assertEqual(original,{path:path.read_bytes() for path in paths})

    def test_frozen_selection_rejects_discarded_data(self):
        selected=[self.episode['id']]
        self.assertTrue(self.store.validate('reach',episode_ids=selected)['valid'])
        self.store.update_episode(self.episode['id'],'discarded')
        report=self.store.validate('reach',episode_ids=selected)
        self.assertFalse(report['valid'])
        self.assertTrue(any('no longer saved' in error for error in report['errors']))

    def test_changed_task_instruction_cannot_relabel_existing_training_data(self):
        original=self.store.task('reach');selected=[self.episode['id']]
        original_bytes=(self.directory/'episode.json').read_bytes()
        self.store.save_task('reach','Renamed title',original['instruction'])
        self.assertTrue(self.store.validate('reach')['valid'])
        self.store.save_task('reach','Right reach','Move the right gripper to the blue target.')
        for kind in ('validate','export','vla_train'):
            with self.subTest(kind=kind):
                with self.assertRaisesRegex(ValueError,'instruction differs from the frozen task'):
                    run(dict(kind=kind,task_id='reach',data_root=str(self.store.root),output=str(self.root/kind),
                             task_snapshot=self.store.task('reach'),episode_ids=selected))
        self.assertEqual((self.directory/'episode.json').read_bytes(),original_bytes)
        # A job already frozen before the edit still uses its original meaning.
        frozen=self.store.validate('reach',task_snapshot=original,episode_ids=selected)
        self.assertTrue(frozen['valid'],frozen['errors'])
        output=self.root/'frozen-export';output.mkdir()
        export(dict(output=str(output),task_id='reach',task_snapshot=original),self.store,frozen)
        spec=json.loads((output/'training-spec.json').read_text())
        self.assertEqual(spec['task']['instruction'],original['instruction'])
        with self.assertRaisesRegex(ValueError,'validated snapshot'):
            export(dict(output=str(output),task_id='reach'),self.store,frozen)

    def test_export_integrity_and_changed_source_detection(self):
        validation=self.store.validate('reach');out=self.root/'job';out.mkdir()
        export(dict(output=str(out),task_id='reach'),self.store,validation)
        bundle=self.root/'bundle';bundle.mkdir()
        with zipfile.ZipFile(out/'training-bundle.zip') as z:
            self.assertIsNone(z.testzip());z.extractall(bundle)
        spec,warnings=verify_bundle(bundle)
        self.assertFalse(warnings);self.assertEqual(spec['training']['device'],'auto')
        self.assertEqual(spec['validation']['dataset_sha256'],validation['dataset_sha256'])
        self.assertEqual(spec['observation_profile'],observation_contract('nexus-balanced-v1'))
        image=bundle/'workbench-data/episodes'/self.episode['id']/'000001-head.png'
        image.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError,'bundle file|checksum'):verify_bundle(bundle)
        changed=self.root/'changed';changed.mkdir()
        Image.fromarray(np.zeros((480,640,3),np.uint8)).save(self.directory/'000001-head.png')
        with self.assertRaisesRegex(ValueError,'changed during export'):
            export(dict(output=str(changed),task_id='reach'),self.store,validation)
        self.assertFalse((changed/'training-bundle.zip').exists())


class CheckpointPublication(unittest.TestCase):
    def test_checkpoint_engine_cannot_be_silently_reclassified_by_task(self):
        old=dict(id='left',instruction='Move the left gripper')
        manifest=dict(task=old)
        validate_checkpoint_task(manifest,old,'vla_train')
        new=dict(old,physics_contract=physics_contract())
        for kind,mode in [('vla_test','auto'),('vla_train','full'),('vla_train','weights')]:
            with self.subTest(kind=kind,mode=mode),self.assertRaisesRegex(ValueError,'engine/controller mismatch'):
                validate_checkpoint_task(manifest,new,kind,mode)
    def test_checkpoint_profile_mismatch_is_rejected_including_weight_warmstart(self):
        task=dict(id='left',instruction='Move the left gripper')
        manifest=dict(task=task)
        validate_checkpoint_task(manifest,task,'vla_test')
        changed=dict(task,observation_profile=observation_contract('balanced-v1'))
        for kind,mode in [('vla_test','auto'),('vla_train','full'),('vla_train','weights')]:
            with self.subTest(kind=kind,mode=mode),self.assertRaisesRegex(ValueError,'observation profile'):
                validate_checkpoint_task(manifest,changed,kind,mode)
    def test_invalid_training_parameters_are_rejected_before_model_loading(self):
        for fields in ({'steps':0},{'steps':True},{'batch_size':1.5},{'seed':-1},{'learning_rate':float('nan')},{'checkpoint_count':30}):
            with self.subTest(fields=fields),self.assertRaises(ValueError):validate_job_parameters(dict(kind='vla_train',**fields))
        for count in (0,True,1.5,101):
            with self.subTest(count=count),self.assertRaises(ValueError):validate_job_parameters(dict(kind='vla_test',episodes=count))
    def test_resume_and_test_cannot_silently_relabel_another_task(self):
        source=dict(id='left',title='Left',instruction='Move the left gripper to the target.')
        renamed=dict(source,title='Renamed title')
        for kind in ('vla_train','vla_test'):
            validate_checkpoint_task({'task':source},renamed,kind)
            for changed in (dict(source,id='right'),dict(source,instruction='Move the right gripper to the target.')):
                with self.subTest(kind=kind,changed=changed),self.assertRaisesRegex(ValueError,'frozen task'):
                    validate_checkpoint_task({'task':source},changed,kind)
        validate_checkpoint_task({'task':source},dict(source,id='new'),'vla_train','weights')
        with self.assertRaises(ValueError):validate_checkpoint_task({'task':source},dict(source,id='new'),'vla_test','weights')

    def test_reach_evaluation_respects_chinese_side_and_rejects_ambiguous_scoring(self):
        self.assertEqual(evaluation_side({'instruction':'移动右手夹爪到目标'}),'right')
        self.assertEqual(evaluation_side({'instruction':'Move the left gripper to the target.'}),'left')
        with self.assertRaises(ValueError):evaluation_side({'instruction':'Move the right gripper'},'left')
        with self.assertRaisesRegex(ValueError,'single-arm reach'):evaluation_side({'instruction':'Complete this task'})

    def test_invalid_normalizer_is_rejected(self):
        valid={key:dict(mean=[0.]*16,std=[1.]*16) for key in ('observation.state','action')}
        self.assertIs(validate_statistics(valid),valid)
        valid['action']['std'][0]=0.
        with self.assertRaises(ValueError):validate_statistics(valid)

    def test_failed_write_does_not_replace_last_complete_checkpoint(self):
        base=ROOT/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=base) as folder:
            output=Path(folder)
            def save(path):
                for name in ('config.json','model.safetensors','g1-contract.json','dataset-stats.json','trainer.pt'):(path/name).write_bytes(b'test-only')
            path=publish_checkpoint(output,'checkpoints/step-000000001',save,training_step=1,final=False)
            pointer=(output/'checkpoint.json').read_bytes()
            def fail(path):
                (path/'model.safetensors').write_bytes(b'partial');raise RuntimeError('simulated interrupted write')
            with self.assertRaises(RuntimeError):publish_checkpoint(output,'policy',fail,training_step=2,final=True)
            self.assertEqual((output/'checkpoint.json').read_bytes(),pointer)
            self.assertTrue(path.exists());self.assertFalse((output/'policy').exists())
            with self.assertRaises(ValueError):publish_checkpoint(output,'checkpoints/step-000000001',save,training_step=1,final=False)

    def test_default_checkpoint_budget_is_bounded(self):
        self.assertEqual(checkpoint_steps(1),[])
        self.assertEqual(checkpoint_steps(2),[1])
        self.assertEqual(checkpoint_steps(20000),[6666,13333])


if __name__=='__main__':unittest.main()
