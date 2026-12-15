"""Finite workflow integration: real data/metadata with process transport mocked.

No model is trained and no task success is fabricated. The tiny RGB-D episodes
are explicitly finite fixtures. Publication/curation/queue checks use real Store,
DataWorkspace, Workflows and Jobs code; only subprocess.Popen is intercepted.
"""
import copy
import io
import json
import os
from pathlib import Path
from types import SimpleNamespace
import threading
import unittest
from unittest.mock import patch,MagicMock
import zipfile

from data_releases import DataWorkspace,run as release_worker
from dataset import task_revision
from robot_contracts import freeze_robot_contract,legacy_model_identity
from jobs import Jobs
from metadata_inventory import read_metadata
from task_workflows import default_workflow
import test_data_releases as data_fixture
from train_bundle import main as bundle_main
from vla import export
from workflow_runtime import Workflows,templates
from workflow_snapshots import resolve_release_request,run_release


class FakeProcess:
    def __init__(self,*args,**kwargs):self.returncode=None
    def poll(self):return self.returncode


class WorkflowIntegration(unittest.TestCase):
    def test_setup_feedback_yields_to_new_module_requests_and_next_setup_reclaims_it(self):
        from concurrent.futures import Future
        from module_runtime import TaskModules
        from robot_profiles import G1_ID
        modules=TaskModules.__new__(TaskModules);modules.runtime=self.runtime;modules.operation=None;modules.future=None;modules.active=None
        modules.executor=SimpleNamespace(submit=lambda fn:Future());self.runtime.modules=modules
        self.runtime.workspace='manipulation';self.runtime.scenes=SimpleNamespace(command=MagicMock(return_value={}))
        request=dict(robot_profile_id=G1_ID,workstation_id='blocks')
        self.workflow.command('workflow/setup',request)
        self.assertEqual(self.workflow.snapshot([],[])['operation']['phase'],'completed')
        for kind in ('load','import'):
            modules.background(kind,lambda:None)
            operation=self.workflow.snapshot([],[])['operation']
            self.assertEqual((operation['kind'],operation['phase']),(kind,'running'))
            modules.future.set_exception(ValueError('actual module failure'));modules.poll()
            operation=self.workflow.snapshot([],[])['operation']
            self.assertEqual(operation['phase'],'failed');self.assertEqual(operation['error'],'actual module failure')
        self.runtime.scenes.command.return_value={'operation':{'id':'next-setup','phase':'queued'}}
        self.workflow.command('workflow/setup',request)
        self.assertEqual(self.workflow.snapshot([],[])['operation']['kind'],'setup')
        self.assertEqual(self.workflow.snapshot([],[])['operation']['phase'],'preparing')
        self.runtime.scenes.busy=False;self.runtime.scenes.operation={'id':'next-setup','phase':'completed'}
        self.workflow.poll()
        self.assertEqual(self.workflow.snapshot([],[])['operation']['phase'],'completed')

    def test_scene_pending_model_cancel_crosses_runtime_guard_without_cancelling_scene(self):
        from runtime import Runtime
        from environment_catalog import environment_contract,load_environment
        from scene_profiles import observation_contract
        target=environment_contract(load_environment('g1-nearbench-blocks'))
        model=self.model();model.update(environment_contract=target,observation_profile=observation_contract('nexus-balanced-v1'))
        self.runtime.modules=SimpleNamespace(operation=None,active=None,check_control_available=lambda:None,require_idle_operation=lambda:None,background=MagicMock())
        self.runtime.native_motion=None;self.runtime.running=False;self.runtime.workflows=self.workflow
        scene={'id':'preparing-scene','phase':'queued'}
        self.runtime.scenes=SimpleNamespace(busy=True,operation=scene,command=MagicMock(return_value={'operation':scene}))
        self.workflow.load_model({'id':model['id']})
        self.assertTrue(self.workflow.snapshot([],[])['model_load_cancellable'])
        response=Runtime._command(self.runtime,'workflow/model/unload',{})
        self.assertIn('cancelled',response['message']);self.assertIsNone(self.workflow.pending_model)
        self.assertFalse(self.workflow.snapshot([],[])['model_load_cancellable'])
        self.assertTrue(self.runtime.scenes.busy);self.assertEqual(scene['phase'],'queued')
        self.runtime.scenes.busy=False;self.runtime.sim.environment_contract=target
        self.workflow.poll();self.runtime.modules.background.assert_not_called()
        self.runtime.scenes.busy=True
        with self.assertRaisesRegex(ValueError,'scene load'):Runtime._command(self.runtime,'workflow/model/unload',{})

    def test_task_environment_and_profile_are_frozen_and_new_configuration_is_explicit(self):
        from environment_catalog import environment_contract,load_environment
        from scene_profiles import DEFAULT_SENSOR_PROFILE,observation_contract
        garment=environment_contract(load_environment('workcell-garment'));blocks=environment_contract(load_environment('g1-nearbench-blocks'))
        task=self.store.save_task('old-garment','Garment','Record garment.',environment_contract=garment,workflow=default_workflow('freeform'),observation_profile='nexus-balanced-v1')
        original=(self.root/'tasks/old-garment.json').read_bytes()
        self.runtime.sim.environment_contract=blocks;self.runtime.sim.scene_description=SimpleNamespace(observation_profile='nexus-balanced-v1')
        self.runtime.scenes=SimpleNamespace(busy=False,command=MagicMock(return_value={}))
        request=dict(id=task['id'],title='Pick blocks',instruction='Pick up the block',workflow=default_workflow('pick-place-left'))
        with self.assertRaisesRegex(ValueError,'frozen environment'):self.workflow.command('workflow/task/save',request)
        self.assertEqual((self.root/'tasks/old-garment.json').read_bytes(),original)
        self.runtime.sim.environment_contract=garment;self.runtime.sim.scene_description.observation_profile='nexus-balanced-rgbd-v2'
        with self.assertRaisesRegex(ValueError,'Known initial robot/table overlap'):self.workflow.command('workflow/task/save',dict(request,workflow=default_workflow('freeform')))
        self.workflow.command('workflow/task/prepare',{'id':task['id']})
        self.runtime.scenes.command.assert_called_with('scene/load',{'id':'workcell-garment','observation_profile':'nexus-balanced-v1','robot_profile_id':'g1u1-fixed-dex1-3cam','task_id':'old-garment'})
        duplicated=self.workflow.command('workflow/task/duplicate',{'id':task['id'],'new_id':'garment-copy'})
        self.assertEqual(duplicated['observation_profile'],task['observation_profile'])
        self.assertEqual(duplicated['environment_contract'],task['environment_contract'])
        self.runtime.sim.scene_description.observation_profile='nexus-balanced-rgbd-v2'
        with self.assertRaisesRegex(ValueError,'workcell-garment-safe-v2'):
            self.workflow.command('workflow/task/save',dict(id='new-garment',title='New garment',instruction='Record garment.',workflow=default_workflow('freeform')))
        self.runtime.sim.environment_contract=environment_contract(load_environment('workcell-garment-safe-v2'))
        with self.assertRaisesRegex(ValueError,'Load the default configuration'):
            self.workflow.command('workflow/task/save',dict(id='new-garment',title='New garment',instruction='Record garment.',workflow=default_workflow('freeform')))
        # The new-task fixture explicitly finishes loading the current default;
        # the historical task and its legacy preparation request stay unchanged.
        self.runtime.sim.scene_description.observation_profile=DEFAULT_SENSOR_PROFILE
        new=self.workflow.command('workflow/task/save',dict(id='new-garment',title='New garment',instruction='Record garment.',workflow=default_workflow('freeform')))
        self.assertEqual(new['observation_profile'],observation_contract(DEFAULT_SENSOR_PROFILE))
        self.assertEqual((self.root/'tasks/old-garment.json').read_bytes(),original)

    def test_same_scene_model_profile_transaction_requires_the_exact_prepared_contract(self):
        from scene_profiles import observation_contract
        model=self.model();model.update(environment_contract=self.runtime.sim.environment_contract,observation_profile=observation_contract('nexus-balanced-v1'))
        self.runtime.sim.scene_description.observation_profile='nexus-balanced-rgbd-v2'
        self.runtime.modules=SimpleNamespace(operation=None,active=None,check_control_available=lambda:None,require_idle_operation=lambda:None,background=MagicMock())
        self.runtime.native_motion=None;self.runtime.running=False
        self.runtime.scenes=SimpleNamespace(busy=True,command=MagicMock(return_value={'operation':{'id':'profile-switch','phase':'queued'}}))
        self.workflow.load_model({'id':model['id']})
        self.runtime.scenes.command.assert_called_with('scene/load',{'id':model['environment_contract']['id'],'observation_profile':'nexus-balanced-v1','robot_profile_id':'g1u1-fixed-dex1-3cam'})
        self.assertIsNotNone(self.workflow.pending_model)
        self.runtime.scenes.busy=False;self.workflow.poll()
        self.assertEqual(self.workflow.operation['phase'],'failed')
        self.assertIn('observation preparation failed',self.workflow.operation['error'])
        self.runtime.modules.background.assert_not_called()
        self.workflow.load_model({'id':model['id']})
        self.runtime.sim.scene_description.observation_profile='nexus-balanced-v1';self.workflow.poll()
        self.runtime.modules.background.assert_called_once()
        self.assertIsNone(self.workflow.pending_model)
        self.assertFalse(self.workflow.snapshot([],[])['model_load_cancellable'])

    def test_model_snapshot_requires_the_complete_current_observation_contract(self):
        from scene_profiles import observation_contract
        model=self.model();model.update(environment_contract=copy.deepcopy(self.runtime.sim.environment_contract),observation_profile=observation_contract('nexus-balanced-v1'))
        self.runtime.sim.scene_description.observation_profile='nexus-balanced-rgbd-v2'
        for runner in ('smolvla',None):
            model['runner']=runner
            snapshot=self.workflow.snapshot([],[])['models'][0]
            self.assertFalse(snapshot['compatible'])
            self.assertIn('pinned scene and observation profile',snapshot['reason'])
        self.runtime.sim.scene_description.observation_profile='nexus-balanced-v1'
        self.assertTrue(self.workflow.snapshot([],[])['models'][0]['compatible'])
        model['observation_profile']['visual_revision']='unmatched-revision'
        snapshot=self.workflow.snapshot([],[])['models'][0]
        self.assertFalse(snapshot['compatible'])
        self.assertIn('revision does not match',snapshot['reason'])
    def test_pick_place_template_language_describes_object_manipulation(self):
        grasp=next(item for item in templates() if item['id']=='pick-place-left')
        self.assertEqual(grasp['workflow']['success']['kind'],'pick-place')
        self.assertIn('Pick up the red block',grasp['instruction'])
        self.assertIn('place it on the blue target',grasp['instruction'])
        self.assertEqual(grasp['environment_id'],'g1-nearbench-blocks')

    def setUp(self):
        self.fixture=data_fixture.DatasetReleases();self.fixture.setUp();self.addCleanup(self.fixture.doCleanups)
        self.root=self.fixture.store.root;self.store=self.fixture.store;self.data=DataWorkspace(self.root)
        self.jobs=Jobs(self.root/'jobs')
        self.runtime=SimpleNamespace(root=self.root,store=self.store,jobs=self.jobs,
            sim=SimpleNamespace(digest=legacy_model_identity()[1],environment_contract=self.store.task('reach')['environment_contract'],scene_description=SimpleNamespace(observation_profile='nexus-balanced-v1')),
            collection=False,task_id='reach',agent=None,modules=SimpleNamespace(operation=None),
            lock=threading.RLock(),images={})
        self.workflow=Workflows(self.runtime);self.addCleanup(self.workflow.close);self.addCleanup(self.cleanup_jobs)
        self.models=[]
        self.workflow.resources=lambda:dict(**self.data.metadata_snapshot(),models=self.models)

    def cleanup_jobs(self):
        # FakeProcess has no PID and is never passed to terminate_owned.
        if self.jobs.log:self.jobs.log.close();self.jobs.log=None
        if self.jobs.parent_write is not None:os.close(self.jobs.parent_write);self.jobs.parent_write=None
        self.jobs.process=None

    def raw_bytes(self):return {p:p.read_bytes() for p in (self.root/'episodes').glob('*/*') if p.is_file()}

    def test_dataset_export_keeps_selected_release_and_uses_existing_owned_worker(self):
        self.publish()
        with patch('jobs.subprocess.Popen',FakeProcess):
            result=self.workflow.command('workflow/dataset/export',{'release_id':'dataset'})
        config=result['job']['config']
        self.assertEqual(result['job']['kind'],'export');self.assertEqual(config['release_id'],'dataset')
        self.assertEqual(config['task_snapshot']['id'],'reach')
        self.assertEqual(config['dataset_release_sha256'],self.data.release('dataset')['release_sha256'])

    def test_model_export_uses_selected_checkpoint_without_loading_or_running(self):
        model=self.model()
        with patch('jobs.subprocess.Popen',FakeProcess):
            result=self.workflow.command('workflow/model/export',{'id':model['id']})
        config=result['job']['config']
        self.assertEqual(result['job']['kind'],'task_package');self.assertEqual(config['checkpoint'],model['checkpoint'])
        self.assertEqual(config['workflow_model_id'],model['id'])
        self.assertIsNone(self.runtime.modules.operation)

    def publish(self,release_id='dataset'):
        return self.data.build_release(dict(task_id='reach',release_id=release_id,title='Curated reach',seed=42))

    def model(self,task='reach',release='dataset'):
        # This is metadata for preflight tests; no fake weights are created or run.
        result=dict(id='model-'+task,status='available',family='vla',task_id=task,
                    robot_contract=freeze_robot_contract(),model_sha256=legacy_model_identity()[1],
                    checkpoint=str(self.root/'model-metadata-only'),dataset_release_id=release)
        self.models.append(result);return result

    def test_api_review_release_queue_freezes_before_later_review_and_task_edits(self):
        task=self.store.task('reach')
        self.workflow.command('workflow/task/save',dict(id='reach',title=task['title'],instruction=task['instruction'],workflow=task['workflow']))
        original=self.raw_bytes();ids=[e['id'] for e in self.fixture.episodes]
        self.workflow.command('workflow/episode/review_batch',dict(ids=ids,decision='accepted',outcome='success',notes='Camera and action review'))
        submitted=self.workflow.command('workflow/dataset/release',dict(task_id='reach',title='Reach dataset',episode_ids=ids,seed=7))
        entry=submitted['batch']['entries'][0]
        frozen=resolve_release_request(dict(entry['config'],data_root=str(self.root)))
        self.assertEqual(frozen['review_snapshots'][ids[0]]['frame_range'],[1,3])
        self.workflow.command('workflow/episode/review',dict(id=ids[0],review={'decision':'rejected'}))
        self.store.save_task('reach','Later title','Changed instruction')
        with patch('jobs.subprocess.Popen',FakeProcess):self.workflow.batches.poll()
        running=self.jobs.current
        dispatched=resolve_release_request(running['config'])
        self.assertEqual(dispatched['review_snapshots'],frozen['review_snapshots'])
        self.assertEqual(dispatched['task_snapshot']['instruction'],task['instruction'])
        run_release(running['config'])
        self.jobs.process.returncode=0;self.jobs.poll();self.workflow.batches.poll(job_summary=self.jobs.current)
        release=self.data.release(frozen['release_id']);self.assertEqual(release['samples'],6)
        self.assertTrue(self.data.validate_release(release['id'])['valid'])
        self.assertEqual(self.raw_bytes(),original)
        inventory=read_metadata(self.root)
        self.assertEqual(inventory['workflow']['datasets'][0]['id'],release['id'])
        self.assertEqual(inventory['workflow']['reviews'][0]['episode_id'],sorted(ids)[0])

    def test_changed_frozen_release_request_is_rejected_before_worker_publication(self):
        response=self.workflow.command('workflow/dataset/release',dict(task_id='reach',title='Pinned request',seed=42))
        config=dict(response['batch']['entries'][0]['config'],data_root=str(self.root),output=str(self.fixture.base/'worker'))
        path=self.root/'dataset-requests'/(config['release_request_sha256']+'.json')
        value=json.loads(path.read_text());value['task_snapshot']['instruction']='Altered after enqueue'
        path.write_text(json.dumps(value),encoding='utf-8')
        with self.assertRaisesRegex(ValueError,'changed'):run_release(config)
        self.assertFalse((self.root/'datasets'/(config['release_id']+'.json')).exists())

    def test_real_jobs_resolves_frozen_release_not_current_saved_flags(self):
        self.publish();original=self.raw_bytes();eid=self.fixture.episodes[0]['id']
        self.data.review_episode(eid,dict(decision='rejected'))
        with patch('jobs.subprocess.Popen',FakeProcess):
            job=self.jobs.start('vla_train',dict(task_id='reach',release_id='dataset',steps=1),self.root)
        release=self.data.release('dataset')
        self.assertEqual(job['config']['dataset_release_sha256'],release['release_sha256'])
        self.assertEqual(set(job['config']['episode_ids']),set(release['episodes']))
        self.assertEqual(self.raw_bytes(),original)

    def test_real_jobs_rejects_stale_pinned_release_before_starting_process(self):
        self.publish()
        with patch('jobs.subprocess.Popen',side_effect=AssertionError('No worker may start')) as process:
            with self.assertRaisesRegex(ValueError,'changed'):
                self.jobs.start('vla_train',dict(task_id='reach',release_id='dataset',dataset_release_sha256='0'*64),self.root)
        process.assert_not_called();self.assertEqual(list((self.root/'jobs').iterdir()),[])

    def test_batch_review_reports_partial_results_and_preserves_raw_files(self):
        original=self.raw_bytes();eid=self.fixture.episodes[0]['id']
        report=self.workflow.command('workflow/episode/review_batch',dict(ids=[eid,'missing-episode'],decision='accepted',outcome='success',notes='Verified valid sample'))
        self.assertTrue(report['partial']);self.assertEqual(len(report['reviews']),1)
        self.assertEqual(report['errors'][0]['episode_id'],'missing-episode')
        self.assertEqual(self.raw_bytes(),original)

    def test_request_size_gate_matches_actual_persisted_json_size(self):
        from dataset import json_bytes
        from workflow_snapshots import freeze_release_request
        request=self.data.freeze_release_request(dict(task_id='reach',release_id='oversize'))
        compact=len(json.dumps(request,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode())
        self.assertGreater(len(json_bytes(request)),compact+1)
        with patch('workflow_snapshots.LIMIT',compact+1):
            with self.assertRaisesRegex(ValueError,'exceeds'):freeze_release_request(self.root,request)
        self.assertFalse((self.root/'dataset-requests').exists())

    def test_vla_test_inherits_model_release_and_same_frozen_task(self):
        self.publish();model=self.model();self.store.save_task('reach','New title','Edited live task instruction')
        batch=self.workflow.command('workflow/batch/create',dict(kind='vla_test',task_id='reach',model_ids=[model['id']],seeds=[7,8],config={'episodes':1},start=False))['batch']
        for entry in batch['entries']:
            self.assertEqual(entry['config']['release_id'],'dataset')
            self.assertEqual(entry['config']['task_snapshot']['instruction'],self.data.release('dataset')['task']['instruction'])

    def test_vla_test_wrong_task_is_rejected_before_queue_mutation(self):
        self.publish();model=self.model(task='different');before=len(self.workflow.batches.batches)
        with self.assertRaisesRegex(ValueError,'task'):
            self.workflow.command('workflow/batch/create',dict(kind='vla_test',task_id='reach',release_id='dataset',model_ids=[model['id']],seeds=[42],config={'episodes':1},start=False))
        self.assertEqual(len(self.workflow.batches.batches),before)

    def test_full_continuation_cannot_masquerade_as_independent_seed_experiments(self):
        request=dict(kind='vla_train',task_id='reach',seeds=[7,8],config={'resume_mode':'full'},start=False)
        with self.assertRaisesRegex(ValueError,'checkpoint RNG'):
            self.workflow.create_batch(request)
        self.publish();model=self.model();checkpoint=Path(model['checkpoint']);checkpoint.mkdir()
        (checkpoint/'trainer.pt').write_bytes(b'presence-only fixture; never executed')
        request.update(release_id='dataset',model_ids=[model['id']],config={'resume_mode':'auto'})
        with self.assertRaisesRegex(ValueError,'checkpoint RNG'):
            self.workflow.create_batch(request)
        request['config']['resume_mode']='weights'
        batch=self.workflow.create_batch(request)['batch']
        self.assertEqual([entry['config']['seed'] for entry in batch['entries']],[7,8])

    def test_pick_place_cannot_be_saved_in_wrong_or_unfinished_scene(self):
        request=dict(id='grasp',title='Nearbench grasp',instruction='Pick up the block with the left gripper.',
                     workflow=dict(success={'kind':'pick-place'}))
        with patch.object(self.store,'save_task') as save:
            with self.assertRaisesRegex(ValueError,'nearbench'):
                self.workflow.command('workflow/task/save',request)
            self.runtime.sim.environment_contract={'id':'g1-nearbench-blocks'}
            self.runtime.scenes=SimpleNamespace(busy=True)
            with self.assertRaisesRegex(ValueError,'loading to complete'):
                self.workflow.command('workflow/task/save',request)
            save.assert_not_called()

    def test_archiving_recomputes_visible_task_revision(self):
        before=self.store.task('reach')['revision']
        result=self.workflow.command('workflow/task/archive',dict(id='reach',archived=True))['task']
        self.assertNotEqual(result['revision'],before);self.assertEqual(result['revision'],task_revision(result))

    def test_agent_session_blocks_task_edits_between_raw_episodes(self):
        task=self.store.task('reach');self.runtime.collection=True;self.runtime.agent={'phase':'new'}
        original=(self.root/'tasks/reach.json').read_bytes()
        with self.assertRaisesRegex(ValueError,'collection|agent|session'):
            self.workflow.command('workflow/task/save',dict(id='reach',title='Relabel mid-session',instruction=task['instruction'],workflow=task['workflow']))
        self.assertEqual((self.root/'tasks/reach.json').read_bytes(),original)

    def test_valid_large_capture_context_can_publish_without_telemetry_copying_frozen_headers(self):
        for index in range(5):
            episode=self.fixture.record(context={'seed':index,'detail':'test-provenance-marker'+'x'*60000})
            self.data.review_episode(episode['id'],dict(decision='accepted',outcome='success'))
        batch=self.workflow.command('workflow/dataset/release',dict(task_id='reach',title='Supported provenance size',seed=1))['batch']
        self.assertTrue(batch['entries'])
        snapshot=self.workflow.snapshot(self.store.tasks(),self.store.episodes())
        self.assertNotIn('test-provenance-marker',json.dumps(snapshot['batches']))

    def test_exported_release_bundle_cli_validates_exact_curated_version(self):
        self.publish();release=self.data.release('dataset');output=self.fixture.base/'bundle';output.mkdir()
        export(dict(output=str(output),task_id='reach',task_snapshot=release['task'],release_id='dataset'),self.store,self.data.validate_release('dataset'))
        unpacked=self.fixture.base/'extracted'
        with zipfile.ZipFile(output/'training-bundle.zip') as archive:
            archive.extractall(unpacked)
            for name in ('crates/nexus-sim-runtime/Cargo.toml','crates/nexus-sim-runtime/Cargo.lock',
                         'crates/nexus-sim-runtime/src/main.rs','tools/g1_workbench/native_simulation.py',
                         'tools/g1_workbench/rust_toolchain.py','mise.toml'):
                self.assertIn(name,archive.namelist())
            self.assertIn('--offline-training',archive.read('README.md').decode())
            self.assertFalse(any(name.startswith(('.cache/','target/')) for name in archive.namelist()))
        with patch('sys.argv',['train-bundle',str(unpacked),'--validate-only']),patch('sys.stdout',new_callable=io.StringIO) as text:
            self.assertEqual(bundle_main(),0)
        self.assertTrue(json.loads(text.getvalue())['valid'])
        report=json.loads((unpacked/'tmp/bundle-validation.json').read_text());self.assertEqual(report['samples'],6)
        self.assertEqual(report['dataset_sha256'],release['dataset_sha256'])

    def test_workflow_receives_prior_report_after_worker_has_advanced(self):
        batch=self.workflow.batches.add('Delayed results',[
            dict(kind='locomotion_test',config={'seed':seed},source={}) for seed in (1,2)])
        self.workflow.batches.command(batch['id'],'start')
        snapshot=SimpleNamespace(jobs=())
        self.runtime.inventory=SimpleNamespace(get_snapshot=lambda:snapshot)
        with patch('jobs.subprocess.Popen',FakeProcess):
            self.workflow.poll();first=self.jobs.current['id']
            self.jobs.process.returncode=0;self.jobs.poll();self.workflow.poll()
            second=self.jobs.current['id'];self.assertNotEqual(first,second)
            snapshot.jobs=(dict(id=first,evaluation=dict(success_rate=0.)),)
            self.workflow.poll()
        entry=self.workflow.batches.snapshot()['batches'][0]['entries'][0]
        self.assertEqual(entry['summary']['evaluation']['success_rate'],0.)


if __name__=='__main__':unittest.main()
