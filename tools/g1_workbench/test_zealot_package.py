"""Data-only reference deployment and model-identity rejection fixtures."""
import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET
import zipfile

import numpy as np
from safetensors.numpy import save_file,load_file

import zealot_contract as contract
from task_packages import export_task_package,ModuleRegistry
from workflow_resources import checkpoint_models
from assets import ROOT


class ReferencePackages(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/zealot-backend/package-fixtures';scratch.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)
        self.identity=dict(backend='zealot-nexus',robot=dict(id='fixture-reference',scalar_joints=25),controller=dict(substep_refresh=0))
        mocked=patch.object(contract,'reference_identity',return_value=self.identity);mocked.start();self.addCleanup(mocked.stop)
        source=self.root/'jobs/source';source.mkdir(parents=True)
        self.model=source/'policy.safetensors';tensors={}
        for prefix,widths in (('actor',[395,256,256,128,12]),('critic',[90,512,256,128,1])):
            for index,(a,b) in enumerate(zip(widths,widths[1:])):
                tensors[f'{prefix}.w_{index}']=np.zeros((b,a),dtype=np.float32)
                tensors[f'{prefix}.b_{index}']=np.zeros(b,dtype=np.float32)
        for prefix,width in (('obs_norm',395),('critic_norm',90)):
            tensors[prefix+'.mean']=np.zeros(width,dtype=np.float32)
            tensors[prefix+'.m2']=np.ones(width,dtype=np.float32)
            tensors[prefix+'.count']=np.ones(1,dtype=np.float32)
        tensors['log_std']=np.zeros(12,dtype=np.float32)
        save_file(tensors,str(self.model))
        Path(str(self.model)+'.train').write_bytes(b'Never deploy this optimizer fixture')
        value=contract.metadata(self.model,resume_modes=['weights','optimizer'],optimizer_sha256='1'*64,training_step=24)
        self.model.with_suffix('.json').write_text(json.dumps(value))
        self.report=export_task_package(dict(checkpoint=str(self.model),output=str(self.root/'export'),id='reference',title='Reference fixture'))
        self.registry=ModuleRegistry(self.root/'modules')

    def test_round_trip_retains_identity_but_excludes_optimizer_and_code(self):
        with zipfile.ZipFile(self.report['package']) as archive:
            self.assertEqual(set(archive.namelist()),{'manifest.json','model/policy.json','model/policy.safetensors'})
            value=json.loads(archive.read('model/policy.json'))
        self.assertEqual(value['resume_modes'],['weights']);self.assertIsNone(value['optimizer_sha256'])
        self.assertEqual(value['reference'],self.identity)
        entry=self.registry.import_package(self.report['package'])
        self.assertFalse(entry['enabled'])
        self.registry.set_enabled(entry['id'],True)
        self.assertEqual(self.registry.resolve(entry['id'])['runner'],contract.RUNNER)

    def test_recomputed_outer_hashes_cannot_hide_changed_physics(self):
        with zipfile.ZipFile(self.report['package']) as archive:
            files={name:archive.read(name) for name in archive.namelist()}
        model=json.loads(files['model/policy.json']);model['reference']['controller']['substep_refresh']=1
        files['model/policy.json']=json.dumps(model).encode()
        manifest=json.loads(files['manifest.json'])
        digest=hashlib.sha256(files['model/policy.json']).hexdigest()
        manifest['model']['contract_sha256']=digest
        for item in manifest['files']:
            if item['path']=='model/policy.json':item.update(sha256=digest,bytes=len(files[item['path']]))
        files['manifest.json']=json.dumps(manifest).encode()
        modified=self.root/'changed.zip'
        with zipfile.ZipFile(modified,'w') as archive:
            for name,data in files.items():archive.writestr(name,data)
        with self.assertRaisesRegex(ValueError,'physical controller'):
            self.registry.import_package(modified)
        self.assertEqual(self.registry.list(),[])

    def test_inventory_rejects_checkpoint_bytes_changed_after_publication(self):
        self.model.write_bytes(self.model.read_bytes()+b'changed')
        job=dict(id='source',kind='locomotion_train',status='completed',config={})
        rows=checkpoint_models(self.root,[job])
        self.assertEqual(rows[0]['status'],'unavailable')
        self.assertIn('SHA',rows[0]['reason'])

    def test_visual_attachment_cannot_hide_an_unmeasured_active_joint(self):
        document=ET.fromstring('<robot><joint name="active" type="revolute"><parent link="pelvis"/><child link="cover"/></joint></robot>')
        with patch.object(contract,'FIXED_VISUALS',('cover',)),patch.object(contract,'WELDED_WRISTS',()):
            with self.assertRaisesRegex(ValueError,'unmeasured active joint'):
                contract.visual_owners(document,{'pelvis'})

    def test_optimizer_must_match_every_network_moment_before_native_launch(self):
        from zealot_jobs import validate_optimizer_state
        weights=load_file(str(self.model))
        state=dict(gstep=np.array([4.]),iter_done=np.array([1.]),best_ema=np.array([-np.inf]),
                   rew_ema=np.array([0.]),terrain=np.zeros((0,3)))
        for prefix,widths in (('actor',[395,256,256,128,12]),('critic',[90,512,256,128,1])):
            state[prefix+'.dims']=np.asarray(widths,dtype=float)
            for index,(a,b) in enumerate(zip(widths,widths[1:])):
                for moment in ('mw','vw','mb','vb'):
                    state[f'{prefix}.{moment}_{index}']=np.zeros((b,a) if moment.endswith('w') else (b,),dtype=np.float32)
        state['actor.mw_0'][0,0]=.1
        self.assertEqual(validate_optimizer_state(weights,state)['gstep'],4)
        for changed in ('architecture','missing-critic','wrong-vector','negative-variance'):
            value=copy.deepcopy(state)
            if changed=='architecture':value['critic.dims'][0]=91
            if changed=='missing-critic':value.pop('critic.mw_2')
            if changed=='wrong-vector':value['critic.vb_0']=np.zeros(1)
            if changed=='negative-variance':value['critic.vw_0'][0,0]=-.1
            with self.subTest(changed=changed),self.assertRaises(ValueError):validate_optimizer_state(weights,value)


if __name__=='__main__':unittest.main()
