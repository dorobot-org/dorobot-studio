"""CPU product routing tests; fixtures make no locomotion-quality claims."""
import copy
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import numpy as np
from safetensors.numpy import save_file

from assets import ROOT
from native_ppo_profiles import WALK23,STRAIGHT23,binding,for_metadata
from native_profiles import checkpoint_contract,profile
from task_packages import ModuleRegistry,export_task_package,_configuration
import zealot_straight23_contract as contract
import zealot_straight23_training as training
import zealot_walk23_jobs as jobs
import zealot_walk23_job_training as learning


class Straight23Product(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/zealot-straight23-product/fixtures';scratch.mkdir(parents=True,exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.area.cleanup)
        self.root=Path(self.area.name);self.model=self.root/'policy.safetensors'
        tensors={}
        for prefix,dims in [('actor',[82,256,256,128,12]),('critic',[92,512,256,128,1])]:
            for i,(a,b) in enumerate(zip(dims,dims[1:])):
                tensors[f'{prefix}.w_{i}']=np.zeros((b,a),np.float32)
                tensors[f'{prefix}.b_{i}']=np.zeros(b,np.float32)
        for prefix,width in [('obs_norm',82),('critic_norm',92)]:
            for field,n in [('count',1),('mean',width),('m2',width)]:
                tensors[prefix+'.'+field]=np.ones(n,np.float32) if field=='count' else np.zeros(n,np.float32)
        tensors['lr']=np.array([.0001],np.float32);tensors['log_std']=np.zeros(12,np.float32)
        self.tensors=tensors
        save_file(tensors,str(self.model),metadata={'dorobot_walk_contract':training.identities()['task_identity']})
        self.value=contract.metadata(self.model,seed=42,inference_only=False,quality_status='not_evaluated')
        self.model.with_suffix('.json').write_text(json.dumps(self.value),encoding='utf8')

    def config(self,**fields):return dict(profile=STRAIGHT23,**fields)

    def test_runner_and_contract_select_task_without_body_or_width_guessing(self):
        self.assertEqual(profile(STRAIGHT23),STRAIGHT23)
        self.assertEqual(checkpoint_contract(self.model)[0].RUNNER,STRAIGHT23)
        self.assertEqual(binding(STRAIGHT23).actor_width,82)
        self.assertEqual(self.value['reference']['robot']['id'],WALK23)
        bad=dict(self.value,contract='unknown-82');self.model.with_suffix('.json').write_text(json.dumps(bad))
        with self.assertRaisesRegex(ValueError,'Unknown native checkpoint'):checkpoint_contract(self.model)
        with self.assertRaises(ValueError):binding('unknown')
        with self.assertRaisesRegex(ValueError,'disagree'):for_metadata(dict(runner=WALK23,contract=contract.CONTRACT))

    def test_same_width_unrecognized_header_and_79_inputs_are_rejected(self):
        save_file(self.tensors,str(self.model),metadata={'dorobot_walk_contract':'unrecognized-experiment-82'})
        with self.assertRaisesRegex(ValueError,'header'):contract.validate_weights(self.model)
        wrong=dict(self.tensors);wrong['actor.w_0']=np.zeros((256,79),np.float32)
        save_file(wrong,str(self.model),metadata={'dorobot_walk_contract':training.identities()['task_identity']})
        with self.assertRaisesRegex(ValueError,'actor.w_0'):contract.validate_weights(self.model)

    def test_package_roundtrip_is_disabled_inference_only_and_new_runner(self):
        result=export_task_package(dict(checkpoint=str(self.model),output=str(self.root/'export'),id='straight-fixture',title='CPU only'))
        self.assertEqual(result['runner'],STRAIGHT23)
        registry=ModuleRegistry(self.root/'modules');entry=registry.import_package(result['package'])
        self.assertFalse(entry['enabled'])
        self.assertEqual(entry['manifest']['input_schema']['shape'],[82])
        with self.assertRaises(ValueError):registry.resolve(entry['id'])
        from workflow_resources import registered_models
        model=registered_models(self.root)[0]
        self.assertEqual(model['runner'],STRAIGHT23);self.assertEqual(model['resume_modes'],[])
        self.assertFalse(model['supports_resume']);self.assertTrue(model['supports_warm_start'])
        self.assertEqual(model['quality_status'],'not_evaluated')
        self.assertEqual(model['promotion_readiness'],binding(STRAIGHT23).promotion())

    def test_package_cannot_be_relabelled_as_old_task(self):
        with self.assertRaisesRegex(ValueError,'profile differs'):
            export_task_package(dict(checkpoint=str(self.model),profile=WALK23,output=str(self.root/'bad'),id='bad',title='bad'))

    def test_fresh_budget_seed_and_frozen_configuration(self):
        config=jobs.freeze_configuration(self.config(iterations=2,schedule_horizon=3,seed=271828),'locomotion_train')
        p=learning.parameters(config)
        self.assertEqual(p['recipe'],training.RECIPE);self.assertEqual(p['environment_steps'],12288)
        self.assertEqual(p['profile'],STRAIGHT23);self.assertEqual(p['seed'],271828)
        with self.assertRaisesRegex(ValueError,'configuration changed'):
            jobs.freeze_configuration(dict(config,iterations=1),'locomotion_train')
        for fields in ({'command':[.5,0,0]},{'seed':True},{'seed':2**32},{'iterations':501},{'steps':500},{'resume_mode':'full'}):
            with self.subTest(fields=fields),self.assertRaises(ValueError):learning.parameters(self.config(**fields))

    def test_warm_start_is_explicit_and_source_sha_frozen(self):
        config=jobs.freeze_configuration(self.config(resume_mode='warm_start',checkpoint=str(self.model),iterations=1,seed=1),'locomotion_train')
        p=learning.parameters(config)
        self.assertEqual(p['warm_start_lr'],.0001);self.assertEqual(p['source_sha256'],contract.sha256(self.model))
        with self.assertRaises(ValueError):learning.parameters(self.config(warm_start_lr=.0001))
        with self.assertRaises(ValueError):learning.parameters(self.config(resume_mode='warm_start',checkpoint=str(self.model),warm_start_lr=True))
        save_file(self.tensors,str(self.model),metadata={'dorobot_walk_contract':'changed'})
        with self.assertRaises(ValueError):jobs.freeze_configuration(config,'locomotion_train')

    def test_optimizer_archive_inherits_seed_horizon_and_reopens_episodes(self):
        archive=self.root/'archive';archive.mkdir();(archive/'manifest.json').write_text('{}')
        manifest=dict(seed=8,schedule_horizon=10,completed_updates=7,optimizer_step=123,
            files={'policy.safetensors':contract.sha256(self.model)})
        config=self.config(resume_mode='optimizer_resume_new_episodes',source_archive=str(archive),iterations=2)
        with patch.object(training,'validate_archive',return_value=manifest):
            frozen=learning.freeze(config);p=learning.parameters(frozen)
            self.assertEqual((p['seed'],p['completed_updates_after'],p['schedule_horizon']),(8,9,10))
            self.assertTrue(p['new_episodes_on_restore'])
            for fields in ({'seed':9},{'schedule_horizon':11},{'iterations':4}):
                with self.subTest(fields=fields),self.assertRaises(ValueError):learning.parameters(dict(config,**fields))
            (archive/'manifest.json').write_text('{"changed":true}')
            with self.assertRaisesRegex(ValueError,'manifest changed'):learning.freeze(frozen)

    def test_pending_dependency_refuses_run_without_allocating_native_resources(self):
        pending=dict(status='migrationVerifiedPendingRelease',available=False,reason='review pending',receipt_sha256=None)
        with patch.object(contract,'promotion_readiness',return_value=pending),patch.object(binding(STRAIGHT23).core('stack'),'current') as current:
            with self.assertRaisesRegex(ValueError,'review pending'):
                jobs.run(self.config(kind='locomotion_train',iterations=1,output=str(self.root/'never')))
            current.assert_not_called();self.assertFalse((self.root/'never').exists())

    def test_batch_report_keeps_native_path_terminal_and_duration_measurements(self):
        from workflow_resources import compact_evaluation,checkpoint_models
        from workflow_runtime import Workflows
        source=self.root/'jobs/source';source.mkdir(parents=True)
        shutil.copyfile(self.model,source/self.model.name)
        shutil.copyfile(self.model.with_suffix('.json'),source/'policy.json')
        checkpoint=source/'policy.safetensors'
        model=dict(id='source-final',family='rl',backend='zealot-nexus',runner=STRAIGHT23,checkpoint=str(checkpoint))
        flow=Workflows.__new__(Workflows);flow.root=self.root
        flow.model=lambda _:model;flow._batch=lambda title,entries,start=True:entries
        entry=flow.create_batch(dict(kind='locomotion_test',model_ids=[model['id']],seeds=[17],
            config=dict(episodes=2)))[0]
        self.assertEqual(entry['config']['profile'],STRAIGHT23)
        reports=[dict(strict_pass=False,legacy_strict_pass=True,terminal=False,fell=False,zero_resets=True,
            actual_seconds=10.,control_ticks=500,quality={'motion_tracking_pass':True},
            max_abs_heading_rad=.24,max_abs_cross_track_m=.31,normalized_path_peak=1.55,
            final_signed_heading_rad=-.24,final_signed_cross_track_m=.31,
            native_trace_sha256='1'*64),
            dict(strict_pass=False,legacy_strict_pass=False,terminal=True,fell=True,zero_resets=True,
            actual_seconds=3.,control_ticks=150,quality={'motion_tracking_pass':False},
            max_abs_heading_rad=.4,max_abs_cross_track_m=.2,normalized_path_peak=2.,
            final_signed_heading_rad=.4,final_signed_cross_track_m=-.2,
            native_trace_sha256='2'*64)]
        calls=[]
        def evaluate(path,seed,directory,**kwargs):
            self.assertEqual(path,checkpoint.resolve());calls.append(seed)
            directory.mkdir(parents=True)
            return reports[len(calls)-1],[{'fixture':True}]
        output=self.root/'jobs/test'
        with (patch.object(contract,'promotion_readiness',return_value=dict(available=True,reason='CPU fixture')),
                patch.object(binding(STRAIGHT23).core('stack'),'current',return_value=True),
                patch.object(binding(STRAIGHT23).core('native'),'evaluate',side_effect=evaluate)):
            jobs.run(dict(entry['config'],kind='locomotion_test',output=str(output)))
        self.assertEqual(calls,[17,18])
        report=json.loads((output/'evaluation.json').read_bytes())
        self.assertEqual(report['runner'],STRAIGHT23)
        self.assertEqual(report['success_rate'],0.)
        summary=report['quality_summary']
        self.assertEqual(summary['motion_tracking_pass_rate'],.5)
        self.assertEqual(summary['strict_pass_rate'],0.)
        self.assertEqual(summary['survival_rate'],.5)
        self.assertEqual((summary['min_actual_seconds'],summary['terminal_episodes'],summary['fall_episodes'],summary['zero_reset_episodes']),(3.,1,1,2))
        self.assertEqual((summary['max_abs_heading_rad'],summary['max_abs_cross_track_m']),(.4,.31))
        self.assertEqual(report['evaluation_protocol']['seeds'],[17,18])
        self.assertFalse(report['evaluation_protocol']['automatic_reset'])
        for result,original in zip(report['results'],reports):
            self.assertEqual(json.loads((output/result['native_report']).read_bytes()),original)
            for name in jobs.MEASURED_FIELDS:
                if name in original:self.assertEqual(result[name],original[name])
        public=compact_evaluation(report)
        self.assertEqual(public['quality_summary'],summary)
        self.assertNotIn('results',public)
        models=checkpoint_models(self.root,[dict(id='source',kind='locomotion_train',status='completed',config={}),
            dict(id='test',kind='locomotion_test',status='completed',config=entry['config'],evaluation=report)])
        self.assertEqual(models[0]['evaluations'][0]['report']['quality_summary'],summary)
        self.assertEqual(models[0]['evaluations'][0]['report']['runner'],STRAIGHT23)

    def test_replay_dispatch_uses_task_identity_before_shared_body_id(self):
        import observation
        reference=dict(backend='zealot-nexus',runner=STRAIGHT23,contract=contract.CONTRACT,robot={'id':WALK23})
        scene=binding(STRAIGHT23).core('scene')
        with patch.object(scene,'RecordedStraight23Playback',return_value='straight') as factory:
            self.assertEqual(observation.create_playback([dict(reference=reference)],{},job_id='fixture',episode=0),'straight')
            factory.assert_called_once()

    def test_runtime_metadata_does_not_import_training_wheels(self):
        script='''import sys,importlib.abc
sys.path.insert(0,sys.argv[1])
class Block(importlib.abc.MetaPathFinder):
 def find_spec(self,fullname,*args):
  if fullname.split('.')[0] in ('torch','lerobot','safetensors','gymnasium'):raise RuntimeError('blocked '+fullname)
sys.meta_path.insert(0,Block())
from locomotion_templates import task_templates
from native_ppo_profiles import binding,STRAIGHT23
assert any(t['config'] and t['config'].get('profile')==STRAIGHT23 for t in task_templates())
assert binding(STRAIGHT23).promotion()['status'] in ('released','newSourcePendingMigration','migrationVerifiedPendingRelease')
'''
        result=subprocess.run([sys.executable,'-I','-c',script,str(Path(__file__).parent)],capture_output=True,text=True)
        self.assertEqual(result.returncode,0,result.stderr)


    def test_owner_template_consumes_cached_readiness_without_hashing(self):
        from workflow_runtime import Workflows
        work=object.__new__(Workflows)
        ready=dict(status='released',available=True,reason='',receipt_sha256='1'*64)
        work.resources=lambda:dict(straight_promotion=ready)
        work.runtime=SimpleNamespace(workspace='rl',sim=SimpleNamespace(environment_contract=None))
        work.batches=SimpleNamespace(snapshot=lambda:dict(batches=[],active_batch_id=None,worker_limit=1))
        work.browser=SimpleNamespace(state=lambda:None);work.current_operation=lambda:None
        work.selected_model=None;work.pending_model=None;work.error=None
        with patch.object(contract,'promotion_readiness',side_effect=AssertionError('Owner performed file hashing')):
            choices=work.snapshot([],[])['templates']
        straight=next(x for x in choices if x['id']=='rl-zealot-straight23')
        self.assertTrue(straight['available']);self.assertEqual(straight['promotion_readiness'],ready)
        work.resources=lambda:{}
        with patch.object(contract,'promotion_readiness',side_effect=AssertionError('Owner performed file hashing')):
            self.assertFalse(next(x for x in work.snapshot([],[])['templates'] if x['id']=='rl-zealot-straight23')['available'])


if __name__=='__main__':unittest.main()
