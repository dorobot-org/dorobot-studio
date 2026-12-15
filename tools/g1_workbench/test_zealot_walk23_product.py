"""CPU-only product contracts; synthetic tensors never claim locomotion success."""
import copy
import io
import json
from pathlib import Path
import shutil
import tempfile
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

import numpy as np
from safetensors.numpy import save_file

from assets import ROOT
from native_profiles import WALK23, REFERENCE25, profile, validate_command, checkpoint_contract
from task_packages import ModuleRegistry, export_task_package, _configuration
import zealot_walk23_contract as contract
import zealot_walk23_jobs as jobs
import zealot_walk23_job_training as learning
import zealot_walk23_training as training


class Walk23Product(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/zealot-walk23-product/fixtures';scratch.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name);self.model=self.root/'policy.safetensors'
        self.identity=dict(backend='zealot-nexus',robot=dict(id=WALK23,scalar_joints=23),
            command=[.3,0.,0.],controller={'residual_clip':[-3,3]},observation_dim=79,actions=12)
        mock=patch.object(contract,'reference_identity',return_value=copy.deepcopy(self.identity));mock.start();self.addCleanup(mock.stop)
        self.training_identity=dict(recipe=training.RECIPE,recipe_sha256='1'*64,task_identity='2'*64,contracts={'robot':'3'*64})
        mock=patch.object(training,'identities',return_value=self.training_identity);mock.start();self.addCleanup(mock.stop)
        tensors={}
        for prefix,widths in (('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])):
            for i,(a,b) in enumerate(zip(widths,widths[1:])):
                tensors[f'{prefix}.w_{i}']=np.zeros((b,a),dtype=np.float32)
                tensors[f'{prefix}.b_{i}']=np.zeros(b,dtype=np.float32)
        for prefix,width in (('obs_norm',79),('critic_norm',90)):
            for suffix,value in (('mean',np.zeros(width)),('m2',np.ones(width)),('count',np.ones(1))):
                tensors[f'{prefix}.{suffix}']=value.astype(np.float32)
        tensors['log_std']=np.zeros(12,dtype=np.float32)
        tensors['lr']=np.array([.001],dtype=np.float32)
        tag=json.loads((contract.stack.DATA/'profile.json').read_bytes())['checkpoint_tag']
        save_file(tensors,str(self.model),metadata={'dorobot_walk_contract':tag})
        self.value=contract.metadata(self.model,resume_modes=[],training_step=3072000,
            completed_iterations=500,training_parameters=jobs.training_parameters({}),seed=231129,
            quality_status='not_evaluated',inference_only=False)
        self.model.with_suffix('.json').write_text(json.dumps(self.value),encoding='utf-8')

    def archive(self,directory,completed=100,seed=42,horizon=200,mode='fresh',source_sha=None):
        directory.mkdir(parents=True)
        shutil.copyfile(self.model,directory/'policy.safetensors')
        optimizer=dict(gstep=np.array([completed*8],dtype=np.float64),iter_done=np.array([completed],dtype=np.float64),
            rew_ema=np.zeros(1,dtype=np.float32),best_ema=np.zeros(1,dtype=np.float32),terrain=np.zeros((0,3),dtype=np.float32))
        for prefix,dims in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
            optimizer[prefix+'.dims']=np.asarray(dims)
            for i,(a,b) in enumerate(zip(dims,dims[1:])):
                for moment,shape in [('mw',(b,a)),('vw',(b,a)),('mb',(b,)),('vb',(b,))]:optimizer[f'{prefix}.{moment}_{i}']=np.zeros(shape,dtype=np.float32)
        save_file(optimizer,str(directory/'optimizer.safetensors'))
        continuation=dict(adaptive_lr=.001,log_std_adam_m=[0.]*12,log_std_adam_v=[0.]*12,exploration_lcg=123,
            env=dict(global_step=completed*24,command=[0]*256,motor_delay=[0]*256,arm=[0]*256))
        (directory/'continuation.json').write_text(json.dumps(continuation),encoding='utf-8')
        value=dict(self.training_identity,schema='dorobot.zealot-walk23-archive.v1',seed=seed,completed_updates=completed,
            optimizer_step=completed*8,schedule_horizon=horizon,run_mode=mode,new_episodes_on_restore=True,
            optimizer_backend='zealot-native-gpu-ppo',source_sha256=None if mode=='fresh' else source_sha or 'f'*64,
            files={name:contract.sha256(directory/name) for name in training.MEMBERS})
        (directory/'manifest.json').write_text(json.dumps(value),encoding='utf-8')
        training.validate_archive(directory)
        return value

    def test_budget_counts_ppo_iterations_separately_from_transitions_and_adam(self):
        value=jobs.training_parameters({'iterations':500})
        self.assertEqual(value['environment_steps'],3072000)
        self.assertEqual(value['num_envs'],256);self.assertEqual(value['rollout_steps'],24)
        self.assertEqual(jobs.training_parameters({'iterations':1})['environment_steps'],6144)
        self.assertEqual(jobs.training_parameters({'seed':42})['seed'],42)
        for config in ({'iterations':501},{'iterations':True},{'steps':500},{'seed':-1},{'seed':2**32},
                       {'num_envs':32},{'checkpoint':'old.safetensors'},{'resume_mode':'weights'},
                       {'checkpoint_every':100},{'command':[.6,0,0]}):
            with self.subTest(config=config),self.assertRaises(ValueError):jobs.training_parameters(config)

    def test_profiles_and_fixed_command_never_fall_back_or_ignore_input(self):
        self.assertEqual(profile(),REFERENCE25);self.assertEqual(profile(WALK23),WALK23)
        with self.assertRaises(ValueError):profile('unknown23')
        self.assertEqual(validate_command(),[.3,0.,0.])
        for value in ([.3,.1,0.],[.3,0.,.1],[.5,0.,0.],[True,0,0],[float('nan'),0,0]):
            with self.subTest(value=value),self.assertRaises(ValueError):validate_command(value)
        self.assertEqual(_configuration({},runner=WALK23)['command'],[.3,0.,0.])
        with self.assertRaises(ValueError):_configuration({'command':[.5,0,0]},runner=WALK23)
        with self.assertRaises(ValueError):_configuration({'device':'cuda'},runner=WALK23)

    def test_frozen_queue_identity_rejects_changed_controller_and_scene(self):
        config=jobs.freeze_configuration({'profile':WALK23},'locomotion_train')
        self.assertEqual(config['native_reference'],self.identity)
        bad=copy.deepcopy(config);bad['native_reference']['controller']['residual_clip']=[-20,20]
        with self.assertRaisesRegex(ValueError,'changed'):jobs.freeze_configuration(bad,'locomotion_train')
        from environment_catalog import environment_contract,load_environment
        config['environment_contract']=environment_contract(load_environment('g1-nearbench-blocks'))
        with self.assertRaisesRegex(ValueError,'flat-ground'):jobs.freeze_configuration(config,'locomotion_train')
        pinned=jobs.freeze_configuration({'checkpoint':str(self.model)},'locomotion_test')
        changed=dict(self.value,training_step=1)
        self.model.with_suffix('.json').write_text(json.dumps(changed),encoding='utf-8')
        with self.assertRaisesRegex(ValueError,'checkpoint or model contract changed'):
            jobs.freeze_configuration(pinned,'locomotion_test')

    def test_roundtrip_is_disabled_inference_only_and_keeps_exact_identity(self):
        report=export_task_package(dict(checkpoint=str(self.model),output=str(self.root/'export'),id='walk23',title='CPU fixture'))
        with zipfile.ZipFile(report['package']) as archive:
            self.assertEqual(set(archive.namelist()),{'manifest.json','model/policy.json','model/policy.safetensors'})
            value=json.loads(archive.read('model/policy.json'))
            self.assertEqual(value['reference'],self.identity);self.assertEqual(value['resume_modes'],[])
            self.assertTrue(value['inference_only']);self.assertEqual(value['quality_status'],'not_evaluated')
            manifest=json.loads(archive.read('manifest.json'))
            self.assertEqual(manifest['input_schema']['shape'],[79]);self.assertEqual(manifest['output_schema']['shape'],[12])
        registry=ModuleRegistry(self.root/'modules');entry=registry.import_package(report['package'])
        self.assertFalse(entry['enabled'])
        with self.assertRaises(ValueError):registry.resolve('walk23')
        registry.set_enabled('walk23',True)
        self.assertEqual(registry.resolve('walk23')['runner'],WALK23)

    def test_weights_and_contract_tampering_are_rejected_before_export(self):
        module,_=checkpoint_contract(self.model);self.assertEqual(module.RUNNER,WALK23)
        value=copy.deepcopy(self.value);value['reference']['robot']['scalar_joints']=25
        self.model.with_suffix('.json').write_text(json.dumps(value),encoding='utf-8')
        with self.assertRaisesRegex(ValueError,'provenance'):contract.load_metadata(self.model)
        self.model.with_suffix('.json').write_text(json.dumps(self.value),encoding='utf-8')
        self.model.write_bytes(self.model.read_bytes()+b'changed')
        with self.assertRaises(Exception):contract.load_metadata(self.model)

    def test_inventory_exposes_transitions_iterations_and_fresh_only(self):
        from workflow_resources import checkpoint_models
        source=self.root/'jobs/source';source.mkdir(parents=True)
        shutil.copyfile(self.model,source/self.model.name);shutil.copyfile(self.model.with_suffix('.json'),source/'policy.json')
        rows=checkpoint_models(self.root,[dict(id='source',kind='locomotion_train',status='completed',config={})])
        self.assertEqual(rows[0]['runner'],WALK23);self.assertEqual(rows[0]['resume_modes'],['warm_start'])
        self.assertEqual(rows[0]['completed_iterations'],500);self.assertEqual(rows[0]['training_step'],3072000)
        self.assertEqual(rows[0]['training_recipe']['profile'],WALK23)

    def test_batch_inherits_model_profile_and_rejects_cross_profile_before_queue(self):
        from workflow_runtime import Workflows
        flow=Workflows.__new__(Workflows);flow.root=self.root
        model=dict(id='new23',family='rl',backend='zealot-nexus',runner=WALK23,checkpoint=str(self.model))
        flow.model=lambda _:model;flow._batch=lambda title,entries,start=True:entries
        entries=flow.create_batch(dict(kind='locomotion_test',model_ids=['new23'],seeds=[12],config={}))
        self.assertEqual(entries[0]['config']['profile'],WALK23)
        self.assertEqual(entries[0]['config']['native_reference'],self.identity)
        with self.assertRaisesRegex(ValueError,'different robot profile'):
            flow.create_batch(dict(kind='locomotion_test',model_ids=['new23'],config={'profile':REFERENCE25}))
        with self.assertRaisesRegex(ValueError,'seed'):
            flow.create_batch(dict(kind='locomotion_train',seeds=[2**32],config={'profile':WALK23,'backend':'zealot-nexus'}))

    def test_seed_batch_freezes_independent_warm_runs_and_never_resets_optimizer_seed(self):
        from workflow_runtime import Workflows
        flow=Workflows.__new__(Workflows);flow.root=self.root
        model=dict(id='source23',family='rl',backend='zealot-nexus',runner=WALK23,checkpoint=str(self.model))
        flow.model=lambda _:model;flow._batch=lambda title,entries,start=True:entries
        config=dict(profile=WALK23,backend='zealot-nexus',resume_mode='warm_start',iterations=2,schedule_horizon=200)
        entries=flow.create_batch(dict(kind='locomotion_train',model_ids=['source23'],seeds=[42,43],config=config))
        self.assertEqual([entry['config']['seed'] for entry in entries],[42,43])
        self.assertEqual(len({entry['config']['native_checkpoint_sha256'] for entry in entries}),1)
        self.assertNotIn('checkpoint',config,'queue construction must not mutate the form draft')
        archive=self.root/'resume-source';self.archive(archive)
        config.update(resume_mode='optimizer_resume_new_episodes',source_archive=str(archive))
        entry=flow.create_batch(dict(kind='locomotion_train',model_ids=['source23'],seeds=[42],config=config))[0]
        self.assertIn('source_archive_manifest_sha256',entry['config'])
        with self.assertRaisesRegex(ValueError,'inherits'):
            flow.create_batch(dict(kind='locomotion_train',model_ids=['source23'],seeds=[42,43],config=config))

    def test_evaluation_retains_failed_combined_gate_even_if_basic_tracking_passes(self):
        from workflow_resources import compact_evaluation
        output=self.root/'test';report=dict(strict_pass=False,terminal=False,quality={'motion_tracking_pass':True},
            alternating_touchdowns=0,diagnostic='Synthetic report exercises aggregation only')
        def evaluate(source,seed,directory,**kwargs):directory.mkdir(parents=True);return report,[{'fixture':True}]
        with patch('zealot_walk23_stack.current',return_value=True),patch('zealot_walk23_native.evaluate',side_effect=evaluate):
            jobs.run(dict(kind='locomotion_test',profile=WALK23,checkpoint=str(self.model),output=str(output)))
        result=json.loads((output/'evaluation.json').read_bytes())
        self.assertEqual(result['success_rate'],0.);self.assertEqual(result['quality_summary']['motion_tracking_pass_rate'],1.)
        self.assertEqual(compact_evaluation(result)['quality_summary']['strict_pass_rate'],0.)
        self.assertEqual(json.loads((output/'episode-0000/report.json').read_bytes()),report)

    def test_training_progress_uses_measured_ppo_units_and_no_quality_promotion(self):
        output=self.root/'train';output.mkdir()
        events=[dict(iteration=i,total=2,num_envs=256,environment_steps=i*6144,optimizer_step=i*8,
                     absolute_iteration=i,absolute_environment_steps=i*6144,schedule_horizon=500,run_mode='fresh',seed=231129,
                     recipe=training.RECIPE,mean_reward=1.,falls=0,full_iteration_kl=.001) for i in (1,2)]
        class Process:
            def __init__(process,*args,**kwargs):
                self.assertEqual(kwargs['env']['DOROBOT_TRAIN_SEED'],'231129')
                shutil.copyfile(self.model,output/'policy.safetensors')
                self.archive(output/'archives/update-000002',completed=2,seed=231129,horizon=500)
                process.stdout=io.BytesIO(b''.join((jobs.PREFIX+json.dumps(e)+'\n').encode() for e in events))
                process.stdin=io.BytesIO();process.returncode=0
            def poll(process):return process.returncode
            def wait(process,timeout=None):return process.returncode
        with patch.object(learning.subprocess,'Popen',Process),patch.object(training,'current',return_value=True):jobs.train({'iterations':2},output)
        value=json.loads((output/'progress.json').read_bytes())
        self.assertEqual((value['step'],value['total'],value['unit']),(2,2,'ppo_iterations'))
        self.assertEqual(value['environment_steps'],12288)
        saved=contract.load_metadata(output/'policy.safetensors')
        self.assertEqual(saved['completed_iterations'],2);self.assertEqual(saved['optimizer_step'],16)
        self.assertEqual(saved['quality_status'],'not_evaluated');self.assertEqual(saved['resume_modes'],['warm_start','optimizer_resume_new_episodes'])

    def test_archives_keep_four_native_files_and_have_separate_resumable_inference_copies(self):
        from workflow_resources import checkpoint_models
        output=self.root/'jobs/training';output.mkdir(parents=True)
        for n in (100,200):self.archive(output/f'archives/update-{n:06d}',completed=n)
        result=learning.publish_archives(output,jobs.training_parameters({'iterations':200,'seed':42,'schedule_horizon':200}))
        self.assertEqual(len(result),2)
        rows=checkpoint_models(self.root,[dict(id='training',kind='locomotion_train',status='cancelled',config={})])
        self.assertEqual([row['completed_iterations'] for row in rows],[100,200])
        self.assertEqual([row['checkpoint_role'] for row in rows],['intermediate','final_archive'])
        self.assertTrue(rows[0]['supports_resume']);self.assertFalse(rows[1]['supports_resume'])
        self.assertEqual(set(p.name for p in (output/'archives/update-000100').iterdir()),set(training.MEMBERS)|{'manifest.json'})
        with self.assertRaisesRegex(ValueError,'already exists'):learning.publish_archives(output,jobs.training_parameters({'iterations':200,'seed':42,'schedule_horizon':200}))
        self.assertFalse((output/'checkpoint.json').exists(),'an intermediate archive must not declare a final checkpoint')

    def test_warm_start_is_explicit_and_does_not_claim_old_weights_have_optimizer_state(self):
        p=learning.parameters(dict(resume_mode='warm_start',checkpoint=str(self.model),seed=99,iterations=3,schedule_horizon=25))
        self.assertEqual(p['seed'],99);self.assertEqual(p['completed_updates_before'],0)
        self.assertEqual(p['initialization'],'warm_start');self.assertFalse(p['new_episodes_on_restore'])
        for config in (dict(resume_mode='full',checkpoint=str(self.model)),dict(resume_mode='optimizer_resume_new_episodes',checkpoint=str(self.model))):
            with self.subTest(config=config),self.assertRaises(ValueError):learning.parameters(config)
        self.assertFalse(learning.capabilities(self.value)['supports_resume'])
        self.assertEqual(learning.capabilities(self.value)['resume_modes'],['warm_start'])

    def test_warm_learning_rate_is_explicit_frozen_and_absent_from_other_modes(self):
        config=dict(resume_mode='warm_start',checkpoint=str(self.model),seed=99,iterations=2,schedule_horizon=25)
        self.assertEqual(learning.parameters(config)['warm_start_lr'],training.DEFAULT_WARM_START_LR)
        for lr in (1e-5,1e-4,.01):
            value=learning.freeze(dict(config,warm_start_lr=lr))
            self.assertEqual(value['warm_start_lr'],lr)
            env=training.environment(99,'warm_start',str(self.model),2,25,warm_start_lr=lr)
            self.assertEqual(float(env['WALK23_WARM_START_LR']),lr)
            with self.assertRaisesRegex(ValueError,'configuration changed'):
                learning.freeze(dict(value,warm_start_lr=.002 if lr!=.002 else .003))
        for lr in (True,False,float('nan'),float('inf'),0.,.1):
            with self.subTest(lr=lr),self.assertRaises(ValueError):learning.parameters(dict(config,warm_start_lr=lr))
        with self.assertRaisesRegex(ValueError,'only'):learning.parameters({'warm_start_lr':.0001})
        self.assertNotIn('WALK23_WARM_START_LR',training.environment(123,'fresh',None,2,25))

    def test_minimal_runtime_metadata_never_imports_optional_training_packages(self):
        source=self.root/'jobs/source';source.mkdir(parents=True)
        shutil.copyfile(self.model,source/'policy.safetensors');shutil.copyfile(self.model.with_suffix('.json'),source/'policy.json')
        script='''
import importlib.abc,json,sys
blocked={'safetensors','torch','lerobot','stable_baselines3','gymnasium','transformers'}
class Block(importlib.abc.MetaPathFinder):
 def find_spec(self,fullname,path=None,target=None):
  if fullname.split('.')[0] in blocked:raise AssertionError('Optional training import: '+fullname)
sys.meta_path.insert(0,Block())
import zealot_walk23_contract as contract
contract.reference_identity=lambda:json.loads(sys.argv[2])
from workflow_resources import checkpoint_models
from locomotion_templates import task_templates
from business_workspaces import workspace_info
rows=checkpoint_models(sys.argv[1],[dict(id='source',kind='locomotion_train',status='completed',config={})])
assert rows[0]['status']=='available',rows
assert rows[0]['resume_modes']==['warm_start']
assert any(row['id']=='rl-zealot-walk23' for row in task_templates())
assert 'zealot-g1-walk23' in workspace_info('rl')['robot_profiles']
assert not blocked.intersection(sys.modules)
print(json.dumps(dict(passed=True,metadata_models=len(rows),optional_imports=[],native_started=False)))
'''
        result=subprocess.run([sys.executable,'-c',script,str(self.root),json.dumps(self.identity)],
            cwd=Path(__file__).parent,capture_output=True,text=True,encoding='utf-8',timeout=10)
        self.assertEqual(result.returncode,0,result.stdout+result.stderr)
        receipt=json.loads(result.stdout);self.assertTrue(receipt['passed'])
        receipt.update(schema='dorobot.walk23-runtime-metadata-blocked-imports.v1',fixture_only=True,
            blocked_packages=['safetensors','torch','lerobot','stable_baselines3','gymnasium','transformers'],
            scope=['checkpoint metadata with v2 weights sidecar','RL template metadata','RL workspace static profile IDs'])
        (ROOT/'tmp/zealot-walk23-product/runtime-metadata-blocked-imports.json').write_text(json.dumps(receipt,indent=2),encoding='utf-8')

    def test_optimizer_restore_inherits_seed_horizon_and_pins_the_committed_source(self):
        archive=self.root/'state';self.archive(archive)
        config=dict(resume_mode='optimizer_resume_new_episodes',source_archive=str(archive),iterations=2)
        p=learning.parameters(config)
        self.assertEqual((p['seed'],p['schedule_horizon'],p['completed_updates_before'],p['completed_updates_after']),(42,200,100,102))
        self.assertTrue(p['new_episodes_on_restore'])
        frozen=learning.freeze(config);self.assertIn('source_archive_manifest_sha256',frozen)
        for change in (dict(seed=43),dict(schedule_horizon=201),dict(iterations=101)):
            with self.subTest(change=change),self.assertRaises(ValueError):learning.parameters(dict(config,**change))
        raw=(archive/'continuation.json').read_bytes();(archive/'continuation.json').write_bytes(raw+b' ')
        with self.assertRaisesRegex(ValueError,'SHA'):learning.freeze(frozen)

    def test_resume_progress_counts_local_budget_and_global_updates_separately(self):
        source=self.root/'source-state';self.archive(source)
        output=self.root/'continued';output.mkdir()
        events=[dict(iteration=i,total=2,num_envs=256,environment_steps=i*6144,optimizer_step=(100+i)*8,
            absolute_iteration=100+i,absolute_environment_steps=(100+i)*6144,schedule_horizon=200,run_mode='optimizer_resume_new_episodes',
            seed=42,recipe=training.RECIPE,mean_reward=1.) for i in (1,2)]
        class Process:
            def __init__(process,*args,**kwargs):
                self.assertEqual(kwargs['env']['WALK23_TRAIN_MODE'],'optimizer_resume_new_episodes')
                self.assertEqual(kwargs['env']['DOROBOT_TRAIN_SEED'],'42')
                shutil.copyfile(self.model,output/'policy.safetensors')
                self.archive(output/'archives/update-000102',completed=102,mode='optimizer_resume_new_episodes',source_sha=contract.sha256(source/'manifest.json'))
                process.stdin=io.BytesIO();process.stdout=io.BytesIO(b''.join((learning.PREFIX+json.dumps(e)+'\n').encode() for e in events))
            def poll(process):return 0
            def wait(process,timeout=None):return 0
        with patch.object(learning.subprocess,'Popen',Process),patch.object(training,'current',return_value=True):
            learning.train(dict(resume_mode='optimizer_resume_new_episodes',source_archive=str(source),iterations=2),output)
        progress=json.loads((output/'progress.json').read_bytes())
        self.assertEqual((progress['step'],progress['total'],progress['absolute_iteration']),(2,2,102))
        self.assertEqual(progress['environment_steps'],12288);self.assertEqual(progress['absolute_environment_steps'],102*6144)
        value=contract.load_metadata(output/'policy.safetensors')
        self.assertEqual(value['completed_iterations'],102);self.assertEqual(value['training_step'],102*6144)
        self.assertEqual(value['quality_status'],'not_evaluated');self.assertTrue(value['supports_resume'])

    def test_v2_deployment_strips_local_v3_state_without_breaking_weight_initialization(self):
        archive=self.root/'state';self.archive(archive)
        value=learning._model_metadata(self.model,archive,learning.parameters({'iterations':100,'seed':42,'schedule_horizon':200}),'intermediate')
        self.model.with_suffix('.json').write_text(json.dumps(value),encoding='utf-8')
        report=export_task_package(dict(checkpoint=str(self.model),output=str(self.root/'export-v3-source'),id='v3-weights',title='V3 inference copy'))
        with zipfile.ZipFile(report['package']) as payload:
            deployed=json.loads(payload.read('model/policy.json'))
            self.assertNotIn('training_archive',deployed);self.assertNotIn('training_archive_manifest_sha256',deployed)
            self.assertEqual(deployed['resume_modes'],[]);self.assertFalse(deployed['supports_resume'])
        registry=ModuleRegistry(self.root/'modules');entry=registry.import_package(report['package'])
        self.assertFalse(entry['enabled'])
        from workflow_resources import registered_models
        model=registered_models(self.root)[0]
        self.assertEqual(model['runner'],WALK23);self.assertEqual(model['resume_modes'],['warm_start'])
        self.assertFalse(model['supports_resume']);self.assertTrue(model['supports_warm_start'])

    def test_native_kl_guard_failure_stays_failed_and_never_publishes_a_final_model(self):
        output=self.root/'warm-failure';output.mkdir()
        class Process:
            def __init__(process,*args,**kwargs):
                kwargs['stderr'].write(b'full iteration KL 4.1793 exceeds frozen threshold 0.20\n')
                process.stdin=io.BytesIO();process.stdout=io.BytesIO()
            def poll(process):return 101
            def wait(process,timeout=None):return 101
        with patch.object(learning.subprocess,'Popen',Process),patch.object(training,'current',return_value=True):
            with self.assertRaisesRegex(RuntimeError,'4.1793'):
                jobs.train(dict(resume_mode='warm_start',checkpoint=str(self.model),seed=42,iterations=1),output)
        self.assertFalse((output/'policy.json').exists());self.assertFalse((output/'checkpoint.json').exists())
        self.assertFalse((output/'checkpoints').exists());self.assertTrue((output/'native.stderr.log').is_file())
        progress=json.loads((output/'progress.json').read_bytes())
        self.assertEqual(progress['phase'],'failed');self.assertIn('4.1793',progress['error'])


if __name__=='__main__':unittest.main()
