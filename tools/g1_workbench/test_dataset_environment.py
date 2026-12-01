"""Frozen environments and measured object poses; no GPU, service or training."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
import zipfile
import numpy as np
from assets import ROOT
from robot_contracts import legacy_model_identity
MODEL_DIGEST=legacy_model_identity()[1]
from dataset import Store,atomic_json,task_revision
from environment_catalog import load_environment,environment_contract,normalize_environment_contract
from physics_contract import physics_contract
from scene_profiles import observation_contract
from simulation import CAMERAS,ACTION_NAMES


class DatasetEnvironment(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.root=Path(self.temp.name)
        self.store=Store(self.root/'data')
        self.flat=normalize_environment_contract(None)
        self.room=environment_contract(load_environment('workshop-four-stations'))
        self.object_ids=sorted(item['id'] for item in load_environment(self.room['id'])['objects'])
        self.images={name:np.full((480,640,3),100,np.uint8) for name in CAMERAS}
        self.depths={name:np.full((480,640),.5,np.float32) for name in CAMERAS}
        self.store.save_task('flat','Flat task','Move the left gripper.',observation_profile='nexus-balanced-v1')
        self.store.save_task('room','Room task','Move the left gripper.',environment_contract=self.room,observation_profile='nexus-balanced-v1')

    def tearDown(self):self.temp.cleanup()

    def sample(self,index,environment=None):
        environment=self.flat if environment is None else environment
        ids=[] if environment==self.flat else self.object_ids
        return dict(model_sha256=MODEL_DIGEST,sequence=index,sim_time=index*.1,action_names=ACTION_NAMES,
                    observation=[0.]*16,action=[0.]*16,observation_profile=observation_contract('nexus-balanced-v1'),
                    physics_contract=physics_contract(),environment_contract=copy.deepcopy(environment),
                    world_from_objects={name:np.eye(4).tolist() for name in ids},
                    end_effectors={side:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for side in ('left','right')},
                    renderer={'backend':'finite-fixture'})

    def record(self,task,environment):
        self.store.begin(task,'finite-test',MODEL_DIGEST,environment_contract=environment)
        for index in range(2):self.store.append(self.sample(index,environment),self.images,self.depths)
        return self.store.finish(True)

    def test_editing_existing_task_preserves_its_environment_and_original_episodes(self):
        episode=self.record('flat',self.flat)
        path=self.store.root/'episodes'/episode['id']/'episode.json';original=path.read_bytes()
        edited=self.store.save_task('flat','Renamed','Move the left gripper.',environment_contract=self.room)
        self.assertEqual(edited['environment_contract'],self.flat)
        self.assertEqual(path.read_bytes(),original)
        self.assertTrue(self.store.validate('flat')['valid'])
        self.assertEqual(self.store.task('room')['environment_contract'],self.room)

    def test_begin_rejects_other_scene_before_creating_an_episode(self):
        for task,current in [('flat',self.room),('room',self.flat),('room',None)]:
            with self.subTest(task=task,current=current),self.assertRaisesRegex(ValueError,'environment differs'):
                self.store.begin(task,'finite-test',MODEL_DIGEST,environment_contract=current)
            self.assertIsNone(self.store.active)
        self.assertEqual(list((self.store.root/'episodes').iterdir()),[])

    def test_python_distribution_version_alias_validates_without_rewriting_recordings(self):
        episode=self.record('flat',self.flat)
        directory=self.store.root/'episodes'/episode['id']
        paths=[self.store.root/'tasks/flat.json',directory/'episode.json',
               directory/'000000.json',directory/'000001.json']
        for path in paths:
            value=json.loads(path.read_text(encoding='utf-8'))
            value['physics_contract']['engine']['version']='0.3.0'
            if 'task' in value:
                value['task']['physics_contract']['engine']['version']='0.3.0'
                value['task']['revision']=task_revision(value['task'])
            if path.parent.name=='tasks':value['revision']=task_revision(value)
            atomic_json(path,value)
        original={path:path.read_bytes() for path in paths}
        report=self.store.validate('flat')
        self.assertTrue(report['valid'],report['errors'])
        self.assertEqual(report['physics_contract'],physics_contract())
        self.assertEqual({path:path.read_bytes() for path in paths},original)

    def test_header_and_every_frame_freeze_environment_and_object_states(self):
        header=self.store.begin('room','finite-test',MODEL_DIGEST,environment_contract=self.room)
        self.assertEqual(header['environment_object_ids'],self.object_ids)
        header['environment_contract']['id']='caller-mutation'
        sample=self.sample(0,self.room);before=copy.deepcopy(sample)
        self.store.append(sample,self.images,self.depths);self.assertEqual(sample,before)
        second=self.sample(1,self.room);second['world_from_objects'][self.object_ids[0]][0][3]=.125
        self.store.append(second,self.images,self.depths);episode=self.store.finish(True)
        folder=self.store.root/'episodes'/episode['id']
        first=json.loads((folder/'000000.json').read_text());last=json.loads((folder/'000001.json').read_text())
        self.assertEqual(episode['environment_contract'],self.room)
        self.assertEqual(first['environment_contract'],last['environment_contract'])
        self.assertEqual(last['world_from_objects'][self.object_ids[0]][0][3],.125)
        report=self.store.validate('room');self.assertTrue(report['valid'],report['errors'])
        self.assertEqual(report['environment_contract'],self.room)
        self.assertEqual(report['environment_object_ids'],self.object_ids)

    def test_scene_or_object_contract_errors_write_no_frame(self):
        self.store.begin('room','finite-test',MODEL_DIGEST,environment_contract=self.room)
        samples=[]
        changed=self.sample(0,self.room);changed['environment_contract']=self.flat;samples.append(changed)
        missing=self.sample(0,self.room);missing['world_from_objects'].pop(self.object_ids[0]);samples.append(missing)
        invalid=self.sample(0,self.room);invalid['world_from_objects'][self.object_ids[0]][0][0]=2;samples.append(invalid)
        nonfinite=self.sample(0,self.room);nonfinite['world_from_objects'][self.object_ids[0]][0][3]=float('nan');samples.append(nonfinite)
        for sample in samples:
            with self.subTest(sample=sample),self.assertRaises(ValueError):self.store.append(sample,{}, {})
            self.assertEqual(self.store.active['frames'],0)
            folder=self.store.root/'episodes'/self.store.active['id']
            self.assertEqual([path.name for path in folder.iterdir()],['episode.json'])

    def test_validation_rejects_mixed_frame_header_or_frozen_task_scenes(self):
        episode=self.record('room',self.room);folder=self.store.root/'episodes'/episode['id']
        for path in (folder/'episode.json',folder/'000001.json'):
            original=path.read_bytes();value=json.loads(original);value['environment_contract']=self.flat;atomic_json(path,value)
            report=self.store.validate('room');self.assertFalse(report['valid'])
            self.assertTrue(any('environment' in error.lower() for error in report['errors']),report['errors'])
            path.write_bytes(original)
        task=self.store.task('room');task['environment_contract']=self.flat
        self.assertFalse(self.store.validate('room',task_snapshot=task)['valid'])

    def test_legacy_flat_without_environment_fields_remains_valid_without_rewriting(self):
        episode=self.record('flat',self.flat);folder=self.store.root/'episodes'/episode['id']
        paths=[self.store.root/'tasks/flat.json',folder/'episode.json',folder/'000000.json',folder/'000001.json']
        for path in paths:
            value=json.loads(path.read_text());value.pop('environment_contract',None);value.pop('environment_object_ids',None);value.pop('world_from_objects',None)
            if isinstance(value.get('task'),dict):value['task'].pop('environment_contract',None)
            atomic_json(path,value)
        original={path:path.read_bytes() for path in paths}
        report=self.store.validate('flat');self.assertTrue(report['valid'],report['errors'])
        self.assertEqual(report['environment_contract'],self.flat)
        self.assertEqual(original,{path:path.read_bytes() for path in paths})

    def test_export_retains_frozen_environment_and_all_measured_object_poses(self):
        from vla import export
        episode=self.record('room',self.room);validation=self.store.validate('room')
        out=self.root/'export';out.mkdir();export(dict(output=str(out),task_id='room'),self.store,validation)
        with zipfile.ZipFile(out/'training-bundle.zip') as archive:
            spec=json.loads(archive.read('training-spec.json'))
            frame=json.loads(archive.read(f'workbench-data/episodes/{episode["id"]}/000001.json'))
            self.assertEqual(spec['task']['environment_contract'],self.room)
            self.assertEqual(spec['environment_contract'],self.room)
            self.assertIn('data/g1_workbench/scenes/workshop-four-stations.json',archive.namelist())
            self.assertEqual(spec['validation']['environment_contract'],self.room)
            self.assertEqual(sorted(frame['world_from_objects']),self.object_ids)
            self.assertEqual(frame['environment_contract'],self.room)


if __name__=='__main__':unittest.main()
