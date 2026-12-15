"""Contract checks for the isolated fixed-task ACT adapter (no native runtime)."""
import copy
from collections import deque
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

import act_baseline as act


class ACTContractTests(unittest.TestCase):
    def execution_fixture(self):
        class Policy:
            def __init__(self):
                self.config=SimpleNamespace(chunk_size=10,n_action_steps=2,temporal_ensemble_coeff=None)
                self._action_queue=deque(maxlen=2);self.resets=0
            def reset(self):
                self.resets+=1;self._action_queue=deque(maxlen=self.config.n_action_steps)
        manifest=dict(diagnostic_only=True,sampling_scope=dict(kind='single-training-episode-overfit',episode_ids=[act.DIAGNOSTIC_EPISODE]),
                      training_recipe=dict(chunk_size=10,n_action_steps=2))
        return Policy(),manifest

    def test_execution_override_resets_actual_queue_and_preserves_source_recipe(self):
        from act_evaluate import apply_execution_override
        for steps in (1,10):
            policy,manifest=self.execution_fixture();original=copy.deepcopy(manifest)
            policy._action_queue.extend(['old1','old2'])
            execution=apply_execution_override(policy,manifest,steps,diagnostic_episode=act.DIAGNOSTIC_EPISODE)
            self.assertEqual(policy.resets,1);self.assertEqual(len(policy._action_queue),0)
            self.assertEqual(policy._action_queue.maxlen,steps)
            self.assertEqual(execution['n_action_steps'],steps)
            self.assertEqual(execution['inference_override']['source_n_action_steps'],2)
            self.assertEqual(manifest,original)
        policy,manifest=self.execution_fixture()
        execution=apply_execution_override(policy,manifest)
        self.assertEqual(policy.config.n_action_steps,2);self.assertEqual(policy.resets,0)
        self.assertNotIn('inference_override',execution)

    def test_execution_override_rejects_invalid_range_or_unmarked_diagnostic(self):
        from act_evaluate import apply_execution_override
        for value in (0,-1,11,True,1.5,'10'):
            policy,manifest=self.execution_fixture()
            with self.subTest(value=value),self.assertRaises(ValueError):
                apply_execution_override(policy,manifest,value,diagnostic_episode=act.DIAGNOSTIC_EPISODE)
            self.assertEqual(policy.config.n_action_steps,2)
        policy,manifest=self.execution_fixture()
        with self.assertRaises(ValueError):apply_execution_override(policy,manifest,10)
        manifest=dict(training_recipe=dict(chunk_size=10,n_action_steps=2))
        with self.assertRaises(ValueError):apply_execution_override(policy,manifest,10,diagnostic_episode=act.DIAGNOSTIC_EPISODE)

    def test_explicit_override_worker_target_is_spawn_serializable(self):
        from functools import partial
        import pickle
        from act_evaluate import act_worker
        worker=partial(act_worker,diagnostic_episode=act.DIAGNOSTIC_EPISODE,execution_override=10)
        restored=pickle.loads(pickle.dumps(worker))
        self.assertIs(restored.func,act_worker)
        self.assertEqual(restored.keywords,dict(diagnostic_episode=act.DIAGNOSTIC_EPISODE,execution_override=10))

    def test_runtime_budget_changes_only_copied_timeout_and_requires_diagnostic(self):
        from act_evaluate import effective_evaluation_task
        _,manifest=self.execution_fixture()
        condition=dict(timeout_seconds=15.,min_lift_m=.035,tolerance_m=.015,hold_seconds=.3,max_penetration_m=.002)
        manifest['task']=dict(id='frozen',workflow=dict(success=condition,other='unchanged'))
        original=copy.deepcopy(manifest)
        task,override=effective_evaluation_task(manifest,20.,diagnostic_episode=act.DIAGNOSTIC_EPISODE)
        self.assertEqual(manifest,original)
        self.assertEqual(task['workflow']['success']['timeout_seconds'],20.)
        self.assertEqual({k:v for k,v in task['workflow']['success'].items() if k!='timeout_seconds'},
                         {k:v for k,v in condition.items() if k!='timeout_seconds'})
        self.assertEqual(override['source_timeout_seconds'],15.)
        unchanged,none=effective_evaluation_task(manifest)
        self.assertEqual(unchanged,manifest['task']);self.assertIsNone(none)
        for value in (14.9,20.1,True,float('inf'),float('nan'),'20'):
            with self.subTest(value=value),self.assertRaises(ValueError):
                effective_evaluation_task(manifest,value,diagnostic_episode=act.DIAGNOSTIC_EPISODE)
        with self.assertRaises(ValueError):effective_evaluation_task(manifest,20.)
        normal=dict(manifest,diagnostic_only=False,sampling_scope={})
        with self.assertRaises(ValueError):effective_evaluation_task(normal,20.,diagnostic_episode=act.DIAGNOSTIC_EPISODE)

    def diagnostic_fixture(self):
        episode = act.DIAGNOSTIC_EPISODE
        dataset = SimpleNamespace(splits={'train':[episode]+['other'+str(i) for i in range(8)]},
                                  frames={episode:[{}]*123})
        return dataset,dict(training_step=1000),episode

    def test_diagnostic_scope_preserves_frozen_membership_and_resumes_same_episode_only(self):
        dataset,source,episode = self.diagnostic_fixture()
        scope,completed = act.diagnostic_sampling_scope(dataset,source,act.DIAGNOSTIC_PARENT,episode,1500)
        self.assertEqual(scope['episode_ids'],[episode]);self.assertEqual(scope['frame_count'],123)
        self.assertEqual(scope['normalization_episode_ids'],dataset.splits['train'])
        self.assertEqual(completed,0)
        continued = dict(source,diagnostic_only=True,sampling_scope=scope,training_step=2500,diagnostic_updates_completed=1500)
        preserved,completed = act.diagnostic_sampling_scope(dataset,continued,act.WORK/'diagnostic2500/policy',episode,1500)
        self.assertEqual(preserved,scope);self.assertEqual(completed,1500)
        for option in (None,'other0'):
            with self.subTest(option=option),self.assertRaises(ValueError):
                act.diagnostic_sampling_scope(dataset,continued,act.WORK/'diagnostic2500/policy',option,1500)
        exhausted = dict(continued,training_step=4000,diagnostic_updates_completed=3000)
        with self.assertRaises(ValueError):act.diagnostic_sampling_scope(dataset,exhausted,act.WORK/'4000/policy',episode,1)
        with self.assertRaises(ValueError):act.diagnostic_sampling_scope(dataset,source,None,episode,1500)
        with self.assertRaises(ValueError):act.diagnostic_sampling_scope(dataset,source,act.WORK/'another1000/policy',episode,1500)
        with self.assertRaises(ValueError):act.validate_resume_identity(continued,{}, {},{},4)
        with self.assertRaises(ValueError):act.require_diagnostic_request(continued)
        with self.assertRaises(ValueError):act.require_diagnostic_request(continued,'other0')
        act.require_diagnostic_request(continued,episode)
        unmarked = dict(continued,diagnostic_only=False)
        with self.assertRaises(ValueError):act.require_diagnostic_request(unmarked,episode)

    def test_diagnostic_sampler_never_draws_another_episode_or_changes_statistics(self):
        episode = act.DIAGNOSTIC_EPISODE
        calls = [];stats = {'frozen_nine_episode_statistics':True}
        def sample(rng,**options):
            calls.append(options)
            return {'sample':'fixture'},dict(episode_id=options['eid'],source_frame_index=int(rng.integers(123)))
        dataset = SimpleNamespace(sample=sample,stats=stats)
        rng = np.random.default_rng(42)
        locations = [act.sample_training(dataset,rng,episode)[1] for _ in range(64)]
        self.assertEqual({row['episode_id'] for row in locations},{episode})
        self.assertTrue(all(row == dict(eid=episode,return_location=True) for row in calls))
        self.assertIs(dataset.stats,stats)

    def test_atomic_publication_keeps_previous_file_during_windows_reader_conflict(self):
        act.WORK.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=act.WORK,prefix='atomic-fixture-') as temporary:
            target = Path(temporary)/'progress.json';target.write_text('{"old":true}')
            replacement = act.os.replace
            denied = PermissionError('Simulated short Windows sharing conflict');denied.winerror = 32
            calls = []
            def replace(source,destination):
                calls.append(1)
                if len(calls) == 1:
                    self.assertEqual(json.loads(target.read_text()),{'old':True})
                    raise denied
                return replacement(source,destination)
            with patch.object(act,'_is_transient_sharing_conflict',lambda e: getattr(e,'winerror',None) in (5,32)), \
                 patch.object(act.os,'replace',replace),patch.object(act.time,'sleep'):
                act.write_json(target,{'new':True})
            self.assertEqual(len(calls),2)
            self.assertEqual(json.loads(target.read_text()),{'new':True})

    def test_permanent_publication_refusal_is_bounded_and_progress_disables(self):
        act.WORK.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=act.WORK,prefix='refusal-fixture-') as temporary:
            root = Path(temporary);target = root/'progress.json';target.write_text('{"old":true}')
            denied = PermissionError('Simulated persistent refusal');denied.winerror = 5
            with patch.object(act,'_is_transient_sharing_conflict',lambda e: getattr(e,'winerror',None) in (5,32)), \
                 patch.object(act.os,'replace',side_effect=denied) as replace,patch.object(act.time,'sleep'):
                with self.assertRaises(PermissionError):act.write_json(target,{'new':True})
                self.assertEqual(replace.call_count,20)
            self.assertEqual(json.loads(target.read_text()),{'old':True})
            writer = act.ProgressWriter(root)
            with patch.object(act,'write_json',side_effect=denied) as write:
                writer.write(dict(step=1));writer.write(dict(step=2))
                self.assertEqual(write.call_count,1)
            self.assertTrue(writer.disabled)

    @unittest.skipIf(act.os.name == 'nt','POSIX permission errors are not retried as Windows sharing conflicts')
    def test_posix_permission_error_is_not_retried(self):
        act.WORK.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=act.WORK,prefix='posix-refusal-') as temporary:
            target = Path(temporary)/'progress.json'
            with patch.object(act.os,'replace',side_effect=PermissionError('POSIX refusal')) as replace,patch.object(act.time,'sleep') as sleep:
                with self.assertRaises(PermissionError):act.write_json(target,{'new':True})
            self.assertEqual(replace.call_count,1)
            sleep.assert_not_called()

    def test_checkpoint_directory_is_visible_only_after_complete_save(self):
        act.WORK.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=act.WORK,prefix='checkpoint-fixture-') as temporary:
            destination = Path(temporary)/'checkpoint'
            def save(pending):
                self.assertFalse(destination.exists())
                (pending/'weights').write_bytes(b'explicit test fixture')
                (pending/'trainer').write_bytes(b'optimizer RNG test fixture')
            act.publish_directory(destination,save)
            self.assertEqual({p.name for p in destination.iterdir()},{'weights','trainer'})
            with self.assertRaises(ValueError):act.publish_directory(destination,save)
            failed = Path(temporary)/'failed'
            def incomplete(pending):
                (pending/'weights').write_bytes(b'partial test fixture')
                raise RuntimeError('simulated save failure')
            with self.assertRaises(RuntimeError):act.publish_directory(failed,incomplete)
            self.assertFalse(failed.exists())
            self.assertEqual(len(list(Path(temporary).glob('.failed.*.pending'))),1)

    def fixture(self):
        names = ['a'+str(i) for i in range(10)]
        sliders = [s+'_dex1_finger_joint_'+str(i) for s in ('left','right') for i in (1,2)]
        robot = dict(action_names=names+['left_gripper','right_gripper'],
                     model_contract=dict(controller=[dict(name=n,lower=-1,upper=1) for n in names+sliders],
                                         aperture=dict(zero_slide_gap_m=-.002)))
        frame = dict(robot_contract=robot,action_names=robot['action_names'],
                     joint_names=names+sliders,target_positions=[i/10 for i in range(10)]+[.02,.03,.01,.04])
        return robot,frame

    def test_requested_joint_goals_and_physical_gap(self):
        robot,frame = self.fixture()
        label = act.requested_label(frame,robot)
        np.testing.assert_allclose(label, list(np.arange(10)/10)+[.048,.048],rtol=1e-6)
        self.assertEqual(label.dtype,np.float32)

    def test_labels_follow_names_not_recording_order(self):
        robot,frame = self.fixture()
        expected = act.requested_label(frame,robot)
        frame['joint_names'].reverse();frame['target_positions'].reverse()
        np.testing.assert_array_equal(act.requested_label(frame,robot),expected)

    def test_invalid_targets_fail_before_learning(self):
        for value in (float('nan'),float('inf'),True,'0',2.):
            robot,frame = self.fixture();frame['target_positions'][0] = value
            with self.subTest(value=value),self.assertRaises(ValueError):
                act.requested_label(frame,robot)

    def test_duplicate_coordinates_and_changed_robot_rejected(self):
        robot,frame = self.fixture();frame['joint_names'][1] = frame['joint_names'][0]
        with self.assertRaises(ValueError):act.requested_label(frame,robot)
        robot,frame = self.fixture();frame['robot_contract'] = copy.deepcopy(robot)
        frame['robot_contract']['action_names'][0] = 'changed'
        with self.assertRaises(ValueError):act.requested_label(frame,robot)

    def test_path_boundary_uses_pure_validation(self):
        for path in ('../outside','/absolute','C:/absolute','a\\b'):
            with self.subTest(path=path),self.assertRaises(ValueError):
                act.safe_file(act.WORK,path)
        self.assertEqual(act.safe_file(act.WORK,'episodes/a.json'),act.WORK/'episodes/a.json')

    def test_episode_horizon_padding_stays_in_episode_and_task_not_input(self):
        import torch
        from PIL import Image
        # Use an explicitly created project-local fixture; never real recordings.
        act.WORK.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=act.WORK,prefix='test-fixture-') as temporary:
            dataset = object.__new__(act.FrozenDataset)
            dataset.root = Path(temporary);dataset.splits = dict(train=['a'],validation=['b'],test=['c'])
            dataset.frames = {'a':[dict(observation=[0.]*12,_source_frame_index=7),
                                    dict(observation=[1.]*12,_source_frame_index=9)]}
            dataset.labels = {'a':np.stack([np.zeros(12),np.ones(12)]).astype(np.float32)}
            directory = dataset.root/'workbench-data/episodes/a';directory.mkdir(parents=True)
            for name in act.CAMERAS:
                Image.new('RGB',(640,480),(255,0,0)).save(directory/f'000009-{name}.png')
            sample = dataset.sample(np.random.default_rng(1),chunk=3,eid='a',index=1)
            self.assertNotIn('task',sample)
            self.assertEqual(sample['action'].shape,(1,3,12))
            self.assertEqual(sample['action_is_pad'].tolist(),[[False,True,True]])
            self.assertTrue(torch.equal(sample['action'],torch.ones(1,3,12)))
            self.assertEqual(sample['observation.images.camera1'].shape,(3,480,640))
            with self.assertRaises(ValueError):dataset.sample(np.random.default_rng(1),split='test',eid='a')

    def test_full_continuation_rejects_changed_identity_stats_or_recipe(self):
        # Mutation checks need no recordings, prepared artifacts, or native models.
        current = {key:dict(frozen=key) for key in ('dataset_release_sha256','dataset_sha256','splits','task',
                   'robot_contract','action_names','model_sha256','observation_profile','physics_contract',
                   'environment_contract','cameras','fps')}
        current['training_recipe'] = dict(batch_size=4,chunk_size=10,n_action_steps=2)
        source = copy.deepcopy(current)
        stats = {'observation.state':{'mean':[0.]*12,'std':[1.]*12}}
        act.validate_resume_identity(source,current,stats,stats,4)
        for key in ('dataset_release_sha256','dataset_sha256','splits','robot_contract','physics_contract'):
            changed = copy.deepcopy(source);changed[key] = 'changed'
            with self.subTest(key=key),self.assertRaises(ValueError):
                act.validate_resume_identity(changed,current,stats,stats,4)
        changed = copy.deepcopy(source);changed['training_recipe']['chunk_size'] = 50
        with self.assertRaises(ValueError):act.validate_resume_identity(changed,current,stats,stats,4)
        with self.assertRaises(ValueError):act.validate_resume_identity(source,current,stats,{},4)
        with self.assertRaises(ValueError):act.validate_resume_identity(source,current,stats,stats,8)

    def test_saved_inference_recipe_checks_all_camera_shapes_and_action_clock(self):
        from act_evaluate import validate_policy_config
        config = dict(type='act',chunk_size=10,n_action_steps=2,temporal_ensemble_coeff=None,
                      input_features={'observation.state':dict(shape=[12]),
                                      **{f'observation.images.camera{i}':dict(shape=[3,480,640]) for i in (1,2,3)}},
                      output_features={'action':dict(shape=[12])})
        recipe = dict(chunk_size=10,n_action_steps=2)
        validate_policy_config(config,recipe)
        for key,value in (('n_action_steps',1),('chunk_size',100),('temporal_ensemble_coeff',.01)):
            changed = copy.deepcopy(config);changed[key] = value
            with self.subTest(key=key),self.assertRaises(ValueError):validate_policy_config(changed,recipe)
        changed = copy.deepcopy(config);changed['input_features']['observation.images.camera3']['shape'] = [3,224,224]
        with self.assertRaises(ValueError):validate_policy_config(changed,recipe)


if __name__ == '__main__':
    unittest.main()
