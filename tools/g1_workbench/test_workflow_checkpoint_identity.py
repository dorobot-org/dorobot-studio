"""Metadata-only checkpoint publication identity; no model or simulator load."""
import copy
import json
from pathlib import Path
import tempfile
import unittest

from assets import ROOT
from physics_contract import physics_contract
from workflow_resources import checkpoint_models,registered_models
from scene_profiles import observation_contract


class CheckpointIdentity(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/tests/checkpoint-identity'
        scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name);self.directory=self.root/'jobs/training';self.directory.mkdir(parents=True)
        self.job=dict(id='training',kind='vla_train',status='completed',config=dict(task_id='task'))

    def checkpoint(self,relative,step,final=False):
        directory=self.directory/relative;directory.mkdir(parents=True)
        contract=dict(physics_contract=physics_contract(),training_step=step,task=dict(id='task'))
        (directory/'g1-contract.json').write_text(json.dumps(contract),encoding='utf-8')
        pointer=dict(relative_directory=relative,training_step=step,final=final)
        (self.directory/'checkpoint.json').write_text(json.dumps(pointer),encoding='utf-8')
        self.job['checkpoint']=pointer

    def snapshot(self):
        before=copy.deepcopy(self.job)
        rows=checkpoint_models(self.root,[self.job])
        self.assertEqual(self.job,before)
        self.assertEqual(len(rows),len({row['checkpoint'] for row in rows}))
        self.assertEqual(len(rows),len({row['id'] for row in rows}))
        self.assertTrue(all(row['status']=='available' for row in rows))
        return {row['checkpoint']:row['id'] for row in rows}

    def test_6666_then_13333_then_final_preserves_each_published_path_and_id(self):
        self.checkpoint('checkpoints/step-000006666',6666)
        first=self.snapshot();self.assertEqual(list(first.values()),['training-step-000006666'])
        self.checkpoint('checkpoints/step-000013333',13333)
        second=self.snapshot();self.assertEqual(len(second),2)
        self.assertTrue(all(second[path]==key for path,key in first.items()))
        self.checkpoint('policy',20000,True)
        final=self.snapshot();self.assertEqual(len(final),3)
        self.assertTrue(all(final[path]==key for path,key in second.items()))
        self.assertEqual(final[str((self.directory/'policy').resolve())],'training-final')

    def test_rl_saved_and_final_ids_remain_unchanged(self):
        self.job['kind']='locomotion_train'
        (self.directory/'policy.zip').write_bytes(b'metadata fixture only')
        (self.directory/'policy.json').write_text(json.dumps(dict(contract='dorobot.g1-flat-locomotion.v2',
            physics_contract=physics_contract('floating'),task={})),encoding='utf-8')
        for final,expected in ((False,'training-saved'),(True,'training-final')):
            (self.directory/'checkpoint.json').write_text(json.dumps(dict(final=final)),encoding='utf-8')
            self.job['checkpoint']=dict(final=final)
            rows=checkpoint_models(self.root,[self.job])
            self.assertEqual([row['id'] for row in rows],[expected])

    def test_checkpoint_and_imported_inventories_publish_the_frozen_observation_contract(self):
        for profile in ('nexus-balanced-v1','nexus-balanced-rgbd-v2'):
            with self.subTest(profile=profile):
                directory=self.directory/'policy';directory.mkdir(exist_ok=True)
                contract=dict(physics_contract=physics_contract(),training_step=7,task={'id':'task'},observation_profile=observation_contract(profile))
                (directory/'g1-contract.json').write_text(json.dumps(contract),encoding='utf-8')
                rows=checkpoint_models(self.root,[self.job]);self.assertEqual(rows[0]['observation_profile'],observation_contract(profile))
                folder=self.root/'modules'/'imported';folder.mkdir(parents=True,exist_ok=True)
                (folder/'model.json').write_text(json.dumps(contract),encoding='utf-8')
                (folder/'module.json').write_text(json.dumps({'enabled':True}),encoding='utf-8')
                (folder/'manifest.json').write_text(json.dumps(dict(runner='smolvla',checkpoint_relative='policy',title='Imported',task={'id':'task'},model={'contract_relative':'model.json'})),encoding='utf-8')
                imported=registered_models(self.root);self.assertEqual(imported[0]['observation_profile'],observation_contract(profile))


if __name__=='__main__':unittest.main()
