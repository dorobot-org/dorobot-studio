"""CPU-only tests for recorded labels, temporal crops and training recipe gates."""
import copy
import json
from pathlib import Path
import tempfile
import unittest

import numpy as np
from PIL import Image

from assets import ROOT
from nexus_model import home_position, joint_limits
from simulation import ACTION_NAMES, CAMERAS
from vla import action_label, sample, statistics, validate_job_parameters
from train_bundle import training_recipe_options,initialization_options


class FixedRng:
    """Select a known episode and frame without relying on random distribution."""
    def __init__(self, episode=0, frame=0):
        self.values=iter((episode, frame))

    def integers(self, high):
        result=next(self.values)
        assert 0<=result<high
        return result


def recorded_frame(delta=0., legacy=-.125, source_index=None):
    # Reverse the complete native layout to catch positional assumptions.
    names=list(reversed(joint_limits()))
    targets=[home_position(name)+delta+i*.00001 for i,name in enumerate(names)]
    value=dict(joint_names=names,target_positions=targets,
        observation=[.25+delta]*16,action=[legacy]*16)
    if source_index is not None:value['_source_frame_index']=source_index
    return value


def expected_requested(frame):
    positions=dict(zip(frame['joint_names'],frame['target_positions']))
    return np.asarray([positions[name] for name in ACTION_NAMES[:14]]+
        [positions[side+'_dex1_finger_joint_1'] for side in ('left','right')],dtype=np.float32)


class ActionLabels(unittest.TestCase):
    def test_requested_targets_map_all_arms_and_each_first_finger_by_name(self):
        frame=recorded_frame();before=copy.deepcopy(frame)
        result=action_label(frame,'requested_target')
        self.assertEqual(result.shape,(16,));self.assertEqual(result.dtype,np.float32)
        np.testing.assert_array_equal(result,expected_requested(frame))
        self.assertEqual(frame,before)
        result[0]=99.
        self.assertEqual(frame,before,'Derived labels must not alias recorded JSON values')

    def test_default_remains_original_action_without_new_record_fields(self):
        frame=dict(action=[i*.01 for i in range(16)])
        before=copy.deepcopy(frame)
        np.testing.assert_array_equal(action_label(frame),np.asarray(frame['action'],np.float32))
        np.testing.assert_array_equal(action_label(frame,'slewed_command'),action_label(frame))
        self.assertEqual(frame,before)

    def test_requested_target_rejects_missing_duplicate_unknown_and_partial_layouts(self):
        cases=[]
        for key in ('joint_names','target_positions'):
            frame=recorded_frame();del frame[key];cases.append((key+' absent',frame))
        frame=recorded_frame();frame['target_positions'].pop();cases.append(('length mismatch',frame))
        frame=recorded_frame();frame['joint_names'][0]=frame['joint_names'][1];cases.append(('duplicate',frame))
        frame=recorded_frame();i=frame['joint_names'].index('left_hip_pitch_joint');frame['joint_names'][i]='unknown_joint';cases.append(('unknown unselected joint',frame))
        frame=recorded_frame();i=frame['joint_names'].index('left_dex1_finger_joint_2');frame['joint_names'].pop(i);frame['target_positions'].pop(i);cases.append(('missing second finger',frame))
        frame=recorded_frame();frame['joint_names'][0]=None;cases.append(('nonstr name',frame))
        frame=recorded_frame();frame['joint_names'][0]=[];cases.append(('unhashable name',frame))
        for label,frame in cases:
            with self.subTest(case=label),self.assertRaises(ValueError):
                action_label(frame,'requested_target')

    def test_nonfinite_nonnumeric_bool_and_out_of_range_requested_targets_fail(self):
        for name in ('left_elbow_joint','left_hip_pitch_joint'):
            for value in (float('nan'),float('inf'),float('-inf'),True,'0.1',None):
                frame=recorded_frame();frame['target_positions'][frame['joint_names'].index(name)]=value
                with self.subTest(joint=name,value=value),self.assertRaises(ValueError):
                    action_label(frame,'requested_target')
        frame=recorded_frame();name='left_dex1_finger_joint_2'
        frame['target_positions'][frame['joint_names'].index(name)]=joint_limits()[name][1]+.001
        with self.assertRaises(ValueError):action_label(frame,'requested_target')

    def test_legacy_vector_shape_and_finite_values_are_validated(self):
        for values in ([0.]*15,[0.]*17,[float('nan')]*16,[float('inf')]*16):
            with self.subTest(values=values),self.assertRaises(ValueError):action_label(dict(action=values))
        with self.assertRaises(ValueError):action_label(recorded_frame(),'unknown')

    def test_statistics_use_selected_label_source_and_preserve_observations(self):
        frames=[recorded_frame(),recorded_frame(.002,legacy=.125)]
        before=copy.deepcopy(frames);episodes=[(None,{},frames)]
        derived=statistics(episodes,'requested_target');legacy=statistics(episodes)
        labels=np.stack([expected_requested(frame) for frame in frames])
        np.testing.assert_allclose(derived['action']['mean'],labels.mean(0),rtol=0,atol=1e-7)
        np.testing.assert_allclose(derived['action']['std'],np.maximum(labels.std(0),.001),rtol=0,atol=1e-7)
        np.testing.assert_array_equal(legacy['action']['mean'],np.zeros(16))
        np.testing.assert_array_equal(legacy['action']['std'],np.full(16,.125))
        self.assertEqual(derived['observation.state'],legacy['observation.state'])
        self.assertEqual(frames,before)


class TemporalSamples(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/vla-improvement/tests';base.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=base);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)

    def episode(self,name,frames):
        directory=self.root/name;directory.mkdir()
        for index,frame in enumerate(frames):
            source=frame.get('_source_frame_index',index)
            for camera in CAMERAS:
                Image.fromarray(np.full((3,4,3),source,np.uint8)).save(directory/f'{source:06d}-{camera}.png')
        return directory,dict(task=dict(instruction='Reach using the left arm')),frames

    def test_crop_keeps_original_image_indices_and_chunk_inside_selected_episode(self):
        crop=[recorded_frame(.001,source_index=7),recorded_frame(.002,source_index=8)]
        other=[recorded_frame(.003,legacy=.9,source_index=99)]
        episodes=[self.episode('crop',crop),self.episode('other',other)]
        before=copy.deepcopy(crop)
        value=sample(episodes,FixedRng(frame=1),4,'requested_target')
        self.assertEqual(tuple(value['action'].shape),(1,4,16))
        np.testing.assert_array_equal(value['action'].numpy()[0],np.repeat(expected_requested(crop[-1])[None,:],4,axis=0))
        np.testing.assert_array_equal(value['action_is_pad'].numpy(),[[False,True,True,True]])
        for index in range(1,4):
            image=value[f'observation.images.camera{index}']
            self.assertEqual(tuple(image.shape),(3,3,4))
            np.testing.assert_allclose(image.numpy(),8/255.,rtol=0,atol=1e-8)
        self.assertEqual(crop,before)

    def test_chunk_contains_successive_valid_labels_before_terminal_padding(self):
        frames=[recorded_frame(i*.001,legacy=i*.1) for i in range(3)]
        episode=self.episode('full',frames)
        value=sample([episode],FixedRng(frame=1),4,'requested_target')
        np.testing.assert_array_equal(value['action'].numpy()[0],np.stack([expected_requested(frames[i]) for i in (1,2,2,2)]))
        np.testing.assert_array_equal(value['action_is_pad'].numpy(),[[False,False,True,True]])

    def test_balanced_decisions_keep_curated_start_and_full_trajectory_branch(self):
        frames=[recorded_frame(.001,source_index=7),recorded_frame(.002,source_index=8)]
        episode=self.episode('balanced',frames);before=copy.deepcopy(frames)
        for probability,expected in ((.1,0),(.9,1)):
            rng=FixedRng(frame=1);rng.random=lambda:probability
            value=sample([episode],rng,1,'requested_target','decision-balanced')
            np.testing.assert_array_equal(value['action'].numpy()[0,0],expected_requested(frames[expected]))
            np.testing.assert_allclose(value['observation.images.camera1'].numpy(),(7+expected)/255.,atol=1e-8)
        self.assertEqual(frames,before)
        with self.assertRaisesRegex(ValueError,'sampling strategy'):
            sample([episode],FixedRng(),1,sampling_strategy='unknown')

    def test_default_sample_still_supports_legacy_recordings_without_targets(self):
        frames=[dict(observation=[.25]*16,action=[.3]*16)]
        episode=self.episode('legacy',frames)
        value=sample([episode],FixedRng(),2)
        np.testing.assert_allclose(value['action'].numpy(),np.full((1,2,16),.3,np.float32),rtol=0,atol=0)
        np.testing.assert_array_equal(value['action_is_pad'].numpy(),[[False,True]])


class RecipeValidation(unittest.TestCase):
    def test_full_offline_continuation_does_not_override_checkpoint_recipe(self):
        scratch=ROOT/'tmp/vla-improvement/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            checkpoint=Path(directory)
            training=dict(batch_size=1,learning_rate=1e-4,action_label_source='requested_target',chunk_size=10,n_action_steps=2)
            (checkpoint/'g1-contract.json').write_text(json.dumps(dict(training_recipe=dict(batch_size=3))),encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'trainer.pt'):
                initialization_options(training,checkpoint,'full')
            (checkpoint/'trainer.pt').write_bytes(b'finite presence fixture')
            for mode in ('auto','full'):
                self.assertEqual(initialization_options(training,checkpoint,mode),{'batch_size':3,'microbatch_size':1})
            weights=initialization_options(training,checkpoint,'weights')
            self.assertEqual(weights['learning_rate'],1e-4)
            self.assertEqual(weights['batch_size'],1)
            self.assertEqual(weights['action_label_source'],'requested_target')

    def test_cache_memory_budget_is_bounded_before_loading_a_model(self):
        for budget in (0,1,1024,4096):
            validate_job_parameters(dict(kind='vla_train',vision_cache_mib=budget))
        for budget in (-1,4097,True,1.5,'1024'):
            with self.assertRaisesRegex(ValueError,'vision_cache_mib'):
                validate_job_parameters(dict(kind='vla_train',vision_cache_mib=budget))

    def test_offline_bundle_preserves_legacy_semantics_and_explicit_new_recipe(self):
        self.assertEqual(training_recipe_options({'steps':20000}),dict(
            action_label_source='slewed_command',chunk_size=50,n_action_steps=10))
        requested=dict(action_label_source='requested_target',chunk_size=8,n_action_steps=1,scheduler='constant',sampling_strategy='decision-balanced')
        self.assertEqual(training_recipe_options(dict(steps=20000,**requested)),requested)
        self.assertEqual(training_recipe_options({'action_label_source':'requested_target'}),dict(
            action_label_source='requested_target',chunk_size=10,n_action_steps=2))

    def test_explicit_label_and_horizon_choices_are_valid(self):
        for kind in ('vla_train','vla_test'):
            for source in ('slewed_command','requested_target'):
                validate_job_parameters(dict(kind=kind,action_label_source=source,chunk_size=10,n_action_steps=2))
            validate_job_parameters(dict(kind=kind))
            validate_job_parameters(dict(kind=kind,chunk_size=1,n_action_steps=1))
            validate_job_parameters(dict(kind=kind,chunk_size=100,n_action_steps=100))

    def test_invalid_labels_horizons_and_execution_beyond_chunk_are_rejected(self):
        for kind in ('vla_train','vla_test'):
            for source in ('unknown','',None,True):
                with self.subTest(kind=kind,source=source),self.assertRaises(ValueError):
                    validate_job_parameters(dict(kind=kind,action_label_source=source))
            for field in ('chunk_size','n_action_steps'):
                for value in (True,False,0,-1,101,2.5,'2',None):
                    with self.subTest(kind=kind,field=field,value=value),self.assertRaises(ValueError):
                        validate_job_parameters(dict(kind=kind,**{field:value}))
            with self.assertRaises(ValueError):
                validate_job_parameters(dict(kind=kind,chunk_size=2,n_action_steps=3))


if __name__=='__main__':unittest.main()
