"""CPU standing contracts and scorer fixtures; no native quality is claimed."""
import copy
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import numpy as np
from safetensors.numpy import save_file
from assets import ROOT
from native_ppo_profiles import STAND23,WALK23,STRAIGHT23,binding
from native_profiles import checkpoint_contract,validate_command
from task_packages import ModuleRegistry,export_task_package,_configuration
import zealot_stand23_contract as contract
import zealot_stand23_stack as stack
import zealot_stand23_training as training
import zealot_stand23_native as native
import zealot_walk23_jobs as jobs
import zealot_walk23_job_training as learning


class Stand23Product(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/rl-stand-walk-delivery/stand23-01/tests';scratch.mkdir(parents=True,exist_ok=True)
        area=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(area.cleanup);self.root=Path(area.name)
        self.model=self.root/'policy.safetensors';tensors={}
        for prefix,dims in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
            for i,(a,b) in enumerate(zip(dims,dims[1:])):
                tensors[f'{prefix}.w_{i}']=np.zeros((b,a),np.float32);tensors[f'{prefix}.b_{i}']=np.zeros(b,np.float32)
        for prefix,width in [('obs_norm',79),('critic_norm',90)]:
            for field,n in [('count',1),('mean',width),('m2',width)]:
                tensors[prefix+'.'+field]=np.ones(n,np.float32) if field=='count' else np.zeros(n,np.float32)
        tensors['lr']=np.array([.0001],np.float32);tensors['log_std']=np.zeros(12,np.float32)
        self.tensors=tensors
        save_file(tensors,str(self.model),metadata={'dorobot_walk_contract':stack.identities()['task_identity']})
        self.metadata=contract.metadata(self.model,seed=42,quality_status='not_evaluated',inference_only=False)
        self.model.with_suffix('.json').write_text(json.dumps(self.metadata),encoding='utf8')

    def config(self,**fields):return dict(profile=STAND23,backend='zealot-nexus',**fields)

    def test_independent_identity_static_observations_and_command(self):
        self.assertEqual(checkpoint_contract(self.model)[0].RUNNER,STAND23)
        self.assertEqual((binding(STAND23).actor_width,binding(STAND23).critic_width),(79,90))
        reference=contract.reference_identity()
        self.assertEqual(reference['robot']['scalar_joints'],23)
        self.assertEqual(reference['controller']['feedforward'],'tau_static')
        self.assertEqual(reference['observations']['reference_velocity'],'zero')
        self.assertEqual(validate_command(runner=STAND23),[0.,0.,0.])
        for command in ([.3,0.,0.],[False,0.,0.],[0.,float('nan'),0.]):
            with self.subTest(command=command),self.assertRaises(ValueError):validate_command(command,STAND23)
        with self.assertRaises(ValueError):validate_command([0.,0.,0.],STRAIGHT23)
        env=training.environment(123,'fresh',None,1,2)
        self.assertEqual(env['BIPED_EVAL_CMD'],'0,0,0');self.assertEqual(env['DOROBOT_23_TORQUE_TASK'],'static')
        self.assertEqual(env['DOROBOT_TRAIN_SEED'],'123');self.assertNotIn('DOROBOT_23_HELDOUT',env)
        self.assertEqual(stack.runtime_environment(124)['DOROBOT_23_HELDOUT'],'1')

    def test_walking_weights_and_archives_cannot_be_relabelled(self):
        import zealot_walk23_contract as walk
        for header in (json.loads((walk.stack.DATA/'profile.json').read_bytes())['checkpoint_tag'],
                       binding(STRAIGHT23).core('stack').identities()['task_identity']):
            save_file(self.tensors,str(self.model),metadata={'dorobot_walk_contract':header})
            with self.subTest(header=header),self.assertRaisesRegex(ValueError,'own checkpoint header'):contract.validate_weights(self.model)
        archive=self.root/'archive';archive.mkdir()
        for member in training.MEMBERS:(archive/member).write_bytes(b'fixture')
        (archive/'manifest.json').write_text(json.dumps(binding(STRAIGHT23).core('stack').identities()))
        with patch.object(training,'current',side_effect=AssertionError('Allocated native resources')):
            with self.assertRaisesRegex(ValueError,'different stand23'):training.validate_archive(archive)

    def test_frozen_queue_inherits_standing_model_and_rejects_command_drift(self):
        from workflow_runtime import Workflows
        flow=Workflows.__new__(Workflows);flow.root=self.root
        model=dict(id='standing',family='rl',backend='zealot-nexus',runner=STAND23,checkpoint=str(self.model))
        flow.model=lambda _:model;flow._batch=lambda title,entries,start=True:entries
        fresh=jobs.freeze_configuration(self.config(iterations=1,schedule_horizon=2,seed=42),'locomotion_train')
        self.assertEqual(fresh['command'],[0.,0.,0.]);self.assertEqual(learning.parameters(fresh)['recipe'],stack.RECIPE)
        with self.assertRaises(ValueError):jobs.freeze_configuration(dict(fresh,command=[.3,0,0]),'locomotion_train')
        entries=flow.create_batch(dict(kind='locomotion_test',model_ids=['standing'],seeds=[10,11],config={'episodes':2}))
        self.assertEqual([entry['config']['profile'] for entry in entries],[STAND23,STAND23])
        self.assertEqual(jobs.evaluation_parameters(entries[0]['config'])[2]['command'],[0.,0.,0.])
        with self.assertRaises(ValueError):flow.create_batch(dict(kind='locomotion_test',model_ids=['standing'],config={'command':[.3,0,0]}))
        with self.assertRaises(ValueError):jobs.evaluation_parameters(self.config(evaluation_cases=[dict(command=[0,0,0],seconds=1)]))

    def test_standing_package_is_inference_only_and_retains_exact_bytes(self):
        exported=export_task_package(dict(checkpoint=str(self.model),output=str(self.root/'export'),id='stand-cpu',title='CPU fixture'))
        registry=ModuleRegistry(self.root/'modules');entry=registry.import_package(exported['package'])
        self.assertFalse(entry['enabled']);self.assertEqual(entry['manifest']['runner'],STAND23)
        self.assertEqual(entry['manifest']['input_schema']['shape'],[79])
        self.assertEqual(entry['config']['command'],[0.,0.,0.])
        packaged=registry.root/entry['id']/'model/policy.safetensors'
        self.assertEqual(contract.sha256(packaged),contract.sha256(self.model))
        self.assertFalse(contract.load_metadata(packaged)['supports_resume'])
        with self.assertRaises(ValueError):_configuration({'command':[.3,0,0]},runner=STAND23)
        from workflow_resources import registered_models
        model=registered_models(self.root)[0]
        self.assertEqual(model['runner'],STAND23);self.assertEqual(model['resume_modes'],[])

    def test_unbuilt_standing_backend_refuses_execution_without_fallback(self):
        with patch.object(stack,'current',return_value=False),patch.object(native,'evaluate') as evaluate:
            with self.assertRaisesRegex(ValueError,'independent stand23'):
                jobs.run(self.config(kind='locomotion_test',checkpoint=str(self.model),output=str(self.root/'never')))
            evaluate.assert_not_called();self.assertFalse((self.root/'never').exists())

    def measured_rows(self,n=500,terminal=False):
        reference=json.loads((stack.parent.DATA/'walk23-reference.json').read_bytes())
        cfg=json.loads((stack.parent.DATA/'torque-contract.json').read_bytes())
        obs=[0.]*79;obs[44]=1.;obs[53:65]=reference['q'][0][:12];obs[77:79]=[1.,1.]
        trace=[]
        for index in range(n+1):
            trace.append(dict(sequence=index,sim_time=index*.02,source='closed-loop-actor',reset_count=0,seed=42,
                terminal=terminal and index==n,fell=terminal and index==n,reward=0.,
                base_position=reference['root'][0],base_rotation_xyzw=[0.,0.,0.,1.],joint_positions=reference['q'][0],
                body_names=reference['body_names'],body_positions=reference['bodies'][0],body_rotations_xyzw=[[0.,0.,0.,1.]]*24,
                observation=obs.copy(),critic_observation=obs+[0.]*11,body_velocity=[0.]*6,
                action=[0.]*12 if index else None,foot_force_native_n=[10.,10.]))
        capped=np.clip(cfg['tau_static'],-np.asarray(cfg['effort']),cfg['effort']).tolist()
        motor=[[q,0.,q,0.,ff,ff,tau] for q,ff,tau in zip(reference['q'][0],cfg['tau_static'],capped)]
        effort=[dict(step=i//4,substep=i%4,q_qd_target_q_target_qd_ff_raw_capped=copy.deepcopy(motor),
            applied_generalized_effort_gpu=[0.]*6+capped,reconstructed_from_dynamics=[0.]*6+capped if i==0 else None) for i in range(4*n)]
        return dict(TRACE=trace,EFFORT=effort,SPHERE=[{}],CONTACT=[{}]*n)

    def score(self,rows):
        raw=self.root/'cpu-fixture.jsonl';raw.write_text('CPU fixture, not native evidence')
        with patch.object(native,'records',return_value=rows):return native.score_trace(raw,42,self.metadata)[0]

    def test_ten_second_stationary_fixture_passes_without_walking_touchdowns(self):
        report=self.score(self.measured_rows())
        self.assertTrue(report['strict_pass']);self.assertTrue(report['quality']['motion_tracking_pass'])
        self.assertEqual(report['actual_seconds'],10.);self.assertFalse(report['gait_certified'])
        self.assertEqual(report['inverse_dynamics_max_error_nm'],0.)

    def test_early_termination_reset_or_moving_reference_cannot_pass_standing(self):
        report=self.score(self.measured_rows(50,True))
        self.assertFalse(report['strict_pass']);self.assertIn('insufficient_duration',report['quality']['failure_reasons'])
        rows=self.measured_rows(1);rows['TRACE'][1]['reset_count']=1
        with self.assertRaisesRegex(ValueError,'resets'):self.score(rows)
        rows=self.measured_rows(1);rows['TRACE'][1]['observation'][65]=.1
        with self.assertRaisesRegex(ValueError,'static phase'):self.score(rows)
        rows=self.measured_rows(1);rows['EFFORT'][0]['q_qd_target_q_target_qd_ff_raw_capped'][0][3]=.1
        with self.assertRaisesRegex(ValueError,'zero velocity'):self.score(rows)

    def test_legacy_float32_clock_remains_rejected_at_the_observed_tenth_tick(self):
        rows=self.measured_rows(10)
        rows['TRACE'][-1]['sim_time']=float(np.float32(10)*np.float32(.02))
        with self.assertRaisesRegex(ValueError,'physical clock differs'):self.score(rows)
        report=self.score(self.measured_rows(10))
        self.assertEqual(report['actual_seconds'],.2)
        self.assertFalse(report['strict_pass'])
        self.assertIn('insufficient_duration',report['quality']['failure_reasons'])

    def test_replay_uses_standing_task_before_shared_walk_body(self):
        import observation
        reference=dict(backend='zealot-nexus',runner=STAND23,contract=contract.CONTRACT,robot={'id':WALK23})
        with patch.object(binding(STAND23).core('scene'),'RecordedStand23Playback',return_value='standing') as factory:
            self.assertEqual(observation.create_playback([dict(reference=reference)],{},job_id='cpu',episode=0),'standing')
            factory.assert_called_once()

    def test_owner_standing_recipe_uses_cached_backend_readiness_without_qualifying_weights(self):
        from workflow_runtime import Workflows
        work=Workflows.__new__(Workflows)
        ready=dict(status='nativeBuildVerified',available=True,reason='Build only',receipt_sha256=None)
        work.resources=lambda:dict(stand_promotion=ready)
        work.runtime=SimpleNamespace(workspace='rl',sim=SimpleNamespace(environment_contract=None))
        work.batches=SimpleNamespace(snapshot=lambda:dict(batches=[],active_batch_id=None,worker_limit=1))
        work.browser=SimpleNamespace(state=lambda:None);work.current_operation=lambda:None
        work.selected_model=None;work.pending_model=None;work.error=None
        with patch.object(contract,'promotion_readiness',side_effect=AssertionError('Owner scanned native files')):
            choices=work.snapshot([],[])['templates']
        standing=next(row for row in choices if row['id']=='rl-zealot-stand23')
        self.assertTrue(standing['available']);self.assertFalse(standing['trained_model_available'])
        self.assertEqual(standing['config']['profile'],STAND23);self.assertEqual(standing['task']['command'],[0.,0.,0.])
        self.assertFalse(any(row['id']=='rl-standing' for row in choices))
        work.resources=lambda:{}
        with patch.object(contract,'promotion_readiness',side_effect=AssertionError('Owner scanned native files')):
            self.assertFalse(next(row for row in work.snapshot([],[])['templates'] if row['id']=='rl-zealot-stand23')['available'])


if __name__=='__main__':unittest.main()
