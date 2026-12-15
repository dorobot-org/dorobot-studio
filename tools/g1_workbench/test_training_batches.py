"""CPU checks of real batching, pad weighting, label validation and continuation."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import numpy as np
import torch
from PIL import Image

from assets import ROOT
from simulation import CAMERAS
from test_vla_labels import recorded_frame
from training_batches import batch_options,microbatch_sizes,collate_samples,PreparedSampler,backward_microbatches
from vla import sample,statistics,validate_job_parameters
from train_bundle import initialization_options


class PhotometricAugmentation(unittest.TestCase):
    def test_checkpointed_torch_rng_reproduces_mild_rgb_only_augmentation(self):
        from training_batches import augment_training_rgb,image_augmentation_recipe
        image=torch.linspace(.1,.8,3*8*8).reshape(3,8,8)
        batch={'observation.images.camera1':image,'observation.state':torch.arange(12.),
               'action':torch.ones(1,3,12),'depth':torch.full((8,8),.75),'task':'Pick the red block'}
        before={k:v.clone() if isinstance(v,torch.Tensor) else v for k,v in batch.items()}
        torch.manual_seed(42);rng=torch.get_rng_state();a=augment_training_rgb(batch,'photometric-mild-v1')
        torch.set_rng_state(rng);b=augment_training_rgb(batch,'photometric-mild-v1')
        self.assertTrue(torch.equal(a['observation.images.camera1'],b['observation.images.camera1']))
        self.assertFalse(torch.equal(a['observation.images.camera1'],image))
        self.assertTrue(((a['observation.images.camera1']>=0)&(a['observation.images.camera1']<=1)).all())
        for key,value in batch.items():
            if isinstance(value,torch.Tensor):self.assertTrue(torch.equal(value,before[key]))
            if not key.startswith('observation.images.'):
                self.assertIs(a[key],value)
        self.assertEqual(image_augmentation_recipe('photometric-mild-v1')['hue'],0.)
        self.assertIs(augment_training_rgb(batch,'none'),batch)
        with self.assertRaises(ValueError):augment_training_rgb(batch,'unversioned')


class TrainingBatches(unittest.TestCase):
    def test_batch_inheritance_legacy_defaults_and_invalid_explicit_pairs(self):
        self.assertEqual(batch_options({}),(1,1))
        self.assertEqual(batch_options({},dict(batch_size=8)),(8,1))
        self.assertEqual(batch_options({},dict(batch_size=16,microbatch_size=8)),(16,8))
        self.assertEqual(batch_options(dict(microbatch_size=4),dict(batch_size=8,microbatch_size=2)),(8,4))
        self.assertEqual(microbatch_sizes(7,3),[3,3,1])
        for batch,micro in ((0,1),(65,1),(4,5),(4,0),(True,1),(4,1.5),(2,False)):
            with self.subTest(batch=batch,micro=micro),self.assertRaises(ValueError):
                batch_options(dict(batch_size=batch,microbatch_size=micro))
        with self.assertRaises(ValueError):batch_options(dict(batch_size=4),dict(batch_size=16,microbatch_size=8))
        with self.assertRaises(ValueError):validate_job_parameters(dict(kind='vla_train',microbatch_size=2))
        validate_job_parameters(dict(kind='vla_train',checkpoint='existing',microbatch_size=2))

    def test_collation_preserves_camera_state_text_action_and_padding_rows(self):
        rows=[dict(task=f'task {i}',**{'observation.state':torch.full((16,),float(i)),
            'observation.images.camera1':torch.full((3,2,2),float(i)),
            'action':torch.full((1,5,16),float(i)),
            'action_is_pad':torch.tensor([[False]*(5-i)+[True]*i])}) for i in range(3)]
        batch=collate_samples(rows)
        self.assertEqual(batch['action'].shape,(3,5,16));self.assertEqual(batch['action_is_pad'].shape,(3,5))
        self.assertEqual(batch['observation.state'].shape,(3,16));self.assertEqual(batch['observation.images.camera1'].shape,(3,3,2,2))
        self.assertEqual(batch['task'],['task 0','task 1','task 2'])
        self.assertEqual(batch['action_is_pad'].sum(1).tolist(),[0,1,2])
        self.assertEqual(rows[0]['action'].shape,(1,5,16))
        with self.assertRaises(ValueError):collate_samples([])
        with self.assertRaises(ValueError):collate_samples([dict(rows[0],action=torch.ones(5,16))])

    def test_residual_mixed_padding_gradients_equal_mean_of_serial_sample_losses(self):
        # Different valid lengths make upstream's default global token mean
        # inequivalent. Assert the actual gradients of our full accumulation.
        rows=[]
        for i in range(7):
            valid=i%3+1
            rows.append(dict(task=f'task {i}',**{'observation.state':torch.zeros(16),
                'action':torch.full((1,3,16),float(i+1)),
                'action_is_pad':torch.tensor([[False]*valid+[True]*(3-valid)])}))
        class Sampler:
            def __init__(self):self.index=0
            def sample(self,*args):
                row=rows[self.index];self.index+=1;return row
        class Policy:
            def __init__(self):self.weight=torch.tensor(.5,requires_grad=True);self.sizes=[]
            def __call__(self,batch,reduction):
                assert reduction=='none'
                action=batch['action'];mask=~batch['action_is_pad']
                self.sizes.append(action.shape[0])
                error=(self.weight*action).square()*mask.unsqueeze(-1)
                return error.sum((1,2))/(mask.sum(1)*16),{}
        for micro in (1,3,7):
            with self.subTest(micro=micro):
                policy=Policy()
                loss=backward_microbatches(policy,lambda v:v,Sampler(),None,3,7,micro)
                expected=torch.arange(1.,8.).square().mean()
                self.assertAlmostEqual(loss,float(expected*.25),places=5)
                torch.testing.assert_close(policy.weight.grad,expected)
                self.assertEqual(policy.sizes,microbatch_sizes(7,micro))

    def test_nonfinite_losses_are_rejected_before_optimizer_step(self):
        class Sampler:
            def sample(self,*args):return {}
        for loss in (torch.tensor([float('nan')]),torch.tensor([float('inf')]),torch.tensor(1.)):
            with self.subTest(loss=loss),self.assertRaises(RuntimeError):
                backward_microbatches(lambda *a,**kw:(loss,{}),lambda x:x,Sampler(),None,2,1,1)

    def test_prepared_sampler_exact_rng_crop_padding_statistics_and_source_immutability(self):
        scratch=ROOT/'tmp/vla-improvement/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            directory=Path(directory)
            frames=[recorded_frame(i*.001,source_index=7+i) for i in range(3)]
            before=copy.deepcopy(frames)
            for i in range(7,10):
                for camera in CAMERAS:Image.fromarray(np.full((3,4,3),i,np.uint8)).save(directory/f'{i:06d}-{camera}.png')
            episodes=[(directory,dict(task=dict(instruction='Pick the block')),frames)]
            prepared=PreparedSampler(episodes,'requested_target')
            self.assertFalse(prepared.labels[0].flags.writeable)
            for strategy in ('uniform','decision-balanced'):
                a=np.random.default_rng(123);b=np.random.default_rng(123)
                for _ in range(10):
                    original=sample(episodes,a,5,'requested_target',strategy)
                    # No action validation / URDF reads may remain in hot loop.
                    with patch('vla.action_label',side_effect=AssertionError('labels should be prepared')):
                        actual=prepared.sample(b,5,strategy)
                    for key in original:
                        if isinstance(original[key],torch.Tensor):self.assertTrue(torch.equal(original[key],actual[key]),key)
                        else:self.assertEqual(original[key],actual[key])
                self.assertEqual(a.bit_generator.state,b.bit_generator.state)
            self.assertEqual(statistics(episodes,'requested_target'),statistics(episodes,'requested_target',prepared_labels=prepared.labels))
            self.assertEqual(frames,before)
            broken=copy.deepcopy(frames);broken[-1]['target_positions'][0]=float('nan')
            with self.assertRaises(ValueError):PreparedSampler([(directory,{},broken)],'requested_target')

    def test_offline_full_inherits_checkpoint_microbatch_and_fresh_uses_bundle(self):
        scratch=ROOT/'tmp/vla-improvement/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            checkpoint=Path(directory);(checkpoint/'trainer.pt').touch()
            (checkpoint/'g1-contract.json').write_text(json.dumps(dict(training_recipe=dict(batch_size=8,microbatch_size=4))),encoding='utf-8')
            training=dict(batch_size=16,microbatch_size=16)
            self.assertEqual(initialization_options(training,checkpoint,'full'),dict(batch_size=8,microbatch_size=4))
            self.assertEqual(initialization_options(training,checkpoint,'weights')['microbatch_size'],16)
            self.assertEqual(initialization_options(dict(batch_size=2))['microbatch_size'],1)
            (checkpoint/'g1-contract.json').write_text(json.dumps({}),encoding='utf-8')
            self.assertEqual(initialization_options(training,checkpoint,'full'),dict(batch_size=1,microbatch_size=1))


if __name__=='__main__':unittest.main()
