"""Training contracts only: no Torch imports, learning, services, or GPU claims."""
import copy
import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np
import studio_training as training


class StudioTrainingContracts(unittest.TestCase):
    def setUp(self):
        root=Path(__file__).resolve().parents[2]/'tmp/studio-training-contract-tests'
        root.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=root)
        self.addCleanup(self.temporary.cleanup)
        self.root=Path(self.temporary.name)

    def test_auto_uses_available_backend_and_explicit_unavailable_fails(self):
        def runtime(cuda=False,mps=False):
            return SimpleNamespace(cuda=SimpleNamespace(is_available=lambda:cuda),
                backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda:mps)))
        for cuda,mps,expected in ((True,True,'cuda'),(False,True,'mps'),(False,False,'cpu')):
            with self.subTest(expected=expected):self.assertEqual(training.resolve_device(runtime(cuda,mps)),expected)
        for device in ('cuda','mps','gpu','cuda:0',None):
            with self.subTest(device=device),self.assertRaises(ValueError):training.resolve_device(runtime(),device)

    def test_ranges_and_explicit_full_resume_selection(self):
        self.assertEqual(training.training_parameters({})['batch_size'],4)
        invalid=[dict(steps=True),dict(steps=0),dict(threads=0),dict(seed=-1),dict(batch_size=0),
            dict(microbatch_size=5),dict(chunk_size=1),dict(learning_rate=float('nan')),
            dict(backbone_learning_rate=0),dict(weight_decay=-.1),dict(random_backbone='false'),
            dict(checkpoint='original'),dict(resume_mode='full'),dict(checkpoint='original',resume_mode='weights'),
            dict(checkpoint='original',resume_mode='full',random_backbone=True),dict(diagnostic_episode='one')]
        for parameters in invalid:
            with self.subTest(parameters=parameters),self.assertRaises(ValueError):training.training_parameters(parameters)
        selected=training.training_parameters(dict(checkpoint='original',resume_mode='full'))
        self.assertEqual(selected['checkpoint'],'original')
        self.assertEqual(training.training_recipe(training.training_parameters({}))['microbatch_size'],1)

    def test_missing_or_corrupt_backbone_never_silently_randomizes(self):
        path=self.root/'resnet18-f37072fd.pth';parameters=training.training_parameters({})
        with patch.object(training,'backbone_path',return_value=path):
            with self.assertRaisesRegex(ValueError,'cache missing'):training.initialization(parameters)
            path.write_bytes(b'not pretrained weights')
            with self.assertRaisesRegex(ValueError,'checksum'):training.initialization(parameters)
        parameters['random_backbone']=True
        result=training.initialization(parameters)
        self.assertEqual(result['backbone'],'random');self.assertIsNone(result['backbone_sha256'])

    def contract(self):
        value={key:{'identity':key} for key in ('task','robot_contract','observation_profile','physics_contract','environment_contract')}
        value.update(schema=training.SCHEMA,policy='ACT',language_conditioned=False,
            dataset_release_sha256='release',dataset_sha256='data',splits=dict(train=['one'],validation=[],test=[]),
            action_names=['joint-a','joint-b'],model_sha256='model',cameras=['custom'],fps=10,image_shape=[3,480,640],
            input_cameras={'custom':'observation.images.camera1'},input_schema=dict(state_dimension=7,cameras=['custom']),
            output_schema=dict(action_names=['joint-a','joint-b'],action_dimension=2),
            training_recipe=training.training_recipe(training.training_parameters({})))
        return value

    def checkpoint(self,source,stats):
        directory=self.root/'source';directory.mkdir(exist_ok=True)
        for name in ('config.json','model.safetensors','trainer.pt'):(directory/name).write_bytes(b'fixture-only')
        training.write_json(directory/'act-contract.json',source)
        training.write_json(directory/'dataset-stats.json',stats)
        return directory

    def test_resume_accepts_matching_identity_and_rejects_recipe_data_scope_or_dimensions(self):
        current=self.contract();source=dict(current,training_step=400,initialization=dict(backbone='verified'))
        stats={'observation.state':dict(mean=[0.]*7,std=[1.]*7)}
        directory=self.checkpoint(source,stats)
        self.assertEqual(training.resume_contract(directory,current,stats,4)[1]['training_step'],400)
        changes=[dict(dataset_sha256='changed'),dict(diagnostic_only=True),dict(sampling_scope={'kind':'single-training-episode-overfit'}),
            dict(input_schema=dict(state_dimension=8)),dict(output_schema=dict(action_dimension=3)),
            dict(training_recipe=dict(source['training_recipe'],batch_size=1)),dict(initialization=None),dict(training_step=True),dict(schema='unrelated')]
        for change in changes:
            with self.subTest(change=change),self.assertRaises(ValueError):
                self.checkpoint(dict(source,**change),stats)
                training.resume_contract(directory,current,stats,4)
        self.checkpoint(source,stats)
        with self.assertRaisesRegex(ValueError,'normalization'):training.resume_contract(directory,current,{},4)
        (directory/'trainer.pt').unlink()
        with self.assertRaisesRegex(ValueError,'trainer.pt'):training.resume_contract(directory,current,stats,4)

    def test_legacy_full_checkpoint_uses_same_recipe_without_fixed_dataset_ids(self):
        current=self.contract();source=copy.deepcopy(current)
        for key in ('input_schema','output_schema','input_cameras'):source.pop(key)
        source.update(schema=training.LEGACY_SCHEMA,training_step=1000,initialization=dict(backbone='verified'))
        directory=self.checkpoint(source,{})
        self.assertEqual(training.resume_contract(directory,current,{},4)[1]['training_step'],1000)

    def test_microbatch_stacks_state_and_images_but_concatenates_action_axes(self):
        calls=[]
        def sample(rng,chunk):
            calls.append(chunk)
            return {'observation.state':np.zeros(7),'observation.images.camera1':np.zeros((3,2,2)),
                'action':np.zeros((1,chunk,2)),'action_is_pad':np.zeros((1,chunk),dtype=bool)}
        fake_tensor_ops=SimpleNamespace(cat=lambda values,dim:np.concatenate(values,axis=dim),
                                        stack=lambda values,dim:np.stack(values,axis=dim))
        batch=training.microbatch(SimpleNamespace(sample=sample),None,10,3,fake_tensor_ops)
        self.assertEqual(calls,[10,10,10])
        self.assertEqual(batch['observation.state'].shape,(3,7))
        self.assertEqual(batch['observation.images.camera1'].shape,(3,3,2,2))
        self.assertEqual(batch['action'].shape,(3,10,2))
        self.assertEqual(batch['action_is_pad'].shape,(3,10))

    def label_fixture(self):
        names=list(training.G1_23_ACTION_NAMES)
        coordinates=[dict(name=name,lower=-1.,upper=1.) for name in names[:-2]]
        coordinates.extend(dict(name=f'{side}_dex1_finger_joint_{index}',lower=0.,upper=.04)
            for side in ('left','right') for index in (1,2))
        model=dict(schema='dorobot.g1-23-custom-physics.v1',profile=training.G1_23_ID,
            action_names=names,action_units=['rad']*10+['m']*2,state_dimension=12,action_dimension=12,
            controller=coordinates,aperture=dict(zero_slide_gap_m=.02,width_bounds_m=[.02,.10]))
        robot=dict(schema='dorobot.manipulation-robot.v1',profile_id=training.G1_23_ID,state_dimension=12,
            action_units=['rad']*10+['m']*2,action_names=names,model_contract=model,
            model_sha256=hashlib.sha256(json.dumps(model,sort_keys=True,separators=(',',':')).encode()).hexdigest())
        frame=dict(robot_contract=robot,action_names=names,joint_names=[item['name'] for item in coordinates],
            target_positions=[0.]*10+[.005,.007,.011,.013])
        return frame,robot

    def test_frozen_custom_labels_match_baseline_and_use_both_sliders(self):
        frame,robot=self.label_fixture()
        actual=training.frozen_requested_label(frame,robot)
        np.testing.assert_array_equal(actual,training.requested_label(frame,robot))
        np.testing.assert_allclose(actual[-2:],[.032,.044])
        for change in (dict(profile_id='unknown-with-twelve-actions'),dict(profile_id='dual-ur3-hand-e'),
                       dict(action_names=list(reversed(robot['action_names']))),dict(model_sha256='changed')):
            altered=dict(robot,**change)
            with self.subTest(change=change),self.assertRaises(ValueError):training.frozen_requested_label(frame,altered)
        frame['target_positions'][-1]=.5
        with self.assertRaisesRegex(ValueError,'bounds'):training.frozen_requested_label(frame,robot)


if __name__=='__main__':unittest.main()
