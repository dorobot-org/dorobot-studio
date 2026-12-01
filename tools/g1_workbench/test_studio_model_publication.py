"""Automatic publication metadata, using real checkpoint JSON without model allocation."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

from studio_runtime import Owner
from studio_models import SCHEMA,diagnostic_request


class ModelPublicationTest(unittest.TestCase):
    def setUp(self):
        root=Path(__file__).resolve().parents[2]/'tmp/robotics/tests/model-publication'
        root.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=root);self.addCleanup(self.temp.cleanup)
        self.path=Path(self.temp.name)/'policy';self.path.mkdir()
        self.owner=Owner.__new__(Owner);self.owner.emit=Mock()
        self.manifest=dict(schema=SCHEMA,training_step=4000,diagnostic_only=False)
        self.config=dict(type='act',chunk_size=10,n_action_steps=2)
        self.summary=dict(provider='lerobot-act',phase='completed',training_step=4000,
            completed_steps=2493,requested_steps=2493,checkpoint=str(self.path),checkpoint_saved=True,
            cancelled=False,quality_assessed=False,simulator_evaluated=False,device='cuda',
            input_receipt=dict(dataset_release_sha256='actual-release'))
        self.write()

    def write(self):
        for name,value in [('act-contract.json',self.manifest),('config.json',self.config)]:
            (self.path/name).write_text(json.dumps(value),encoding='utf-8')

    def publish(self,step=4000,summary=None,path=None):
        self.owner.publish_model(dict(job_id='train-fixture'),path or self.path,dict(robot_profile='fixture'),
            step=step,provenance=self.summary if summary is None else summary)
        return self.owner.emit.call_args.kwargs['model']

    def test_actual_contract_config_override_summary_provider_and_preserve_complete_training_report(self):
        before=copy.deepcopy(self.summary)
        model=self.publish();metadata=model['provenance']
        self.assertEqual(metadata['provider'],'act')
        self.assertEqual(metadata['execution'],dict(chunk_size=10,source_n_action_steps=2))
        self.assertFalse(metadata['diagnostic_only'])
        self.assertEqual(metadata['sampling_scope'],dict(kind='unknown',episode_ids=[]))
        self.assertEqual(metadata['training_summary'],before)
        self.assertEqual(model['training_step'],4000)
        self.assertIs(metadata['quality_assessed'],False)
        self.assertEqual(self.summary,before)
        self.owner.emit.assert_called_once()

    def test_diagnostic_scope_is_retained_exactly_and_still_requires_explicit_consent(self):
        self.manifest.update(diagnostic_only=True,sampling_scope=dict(kind='single-training-episode-overfit',
            episode_ids=['actual-episode'],frame_count=123))
        self.write();model=self.publish();metadata=model['provenance']
        self.assertIs(metadata['diagnostic_only'],True)
        self.assertEqual(metadata['sampling_scope'],self.manifest['sampling_scope'])
        with self.assertRaises(ValueError):diagnostic_request(metadata,{})
        self.assertEqual(diagnostic_request(metadata,dict(fixed_example_mode=True,diagnostic_episode='actual-episode')),
            self.manifest['sampling_scope'])

    def test_invalid_execution_config_emits_no_model(self):
        for field,value in [('chunk_size',0),('chunk_size',True),('chunk_size',10.),('chunk_size',2**64),
            ('n_action_steps',0),('n_action_steps',False),('n_action_steps',11),('n_action_steps',2.)]:
            with self.subTest(field=field,value=value):
                self.config=dict(type='act',chunk_size=10,n_action_steps=2);self.config[field]=value;self.write()
                with self.assertRaises(ValueError):self.publish()
                self.owner.emit.assert_not_called()

    def test_invalid_or_erased_diagnostic_identity_emits_no_model(self):
        base=dict(schema=SCHEMA,training_step=4000,diagnostic_only=True,
            sampling_scope=dict(kind='single-training-episode-overfit',episode_ids=['actual']))
        invalid=[dict(diagnostic_only='true'),dict(diagnostic_only=False),dict(sampling_scope=None),
            dict(sampling_scope=dict(kind='single-training-episode-overfit',episode_ids=[])),
            dict(sampling_scope=dict(kind='single-training-episode-overfit',episode_ids=['a','b'])),
            dict(sampling_scope=dict(kind='diagnostic',episode_ids=['a','a'])),
            dict(sampling_scope=dict(kind='diagnostic',episode_ids=['']))]
        for patch in invalid:
            with self.subTest(patch=patch):
                self.manifest=dict(base,**patch);self.write()
                with self.assertRaises(ValueError):self.publish()
                self.owner.emit.assert_not_called()

    def test_missing_unsupported_malformed_or_oversized_act_metadata_emits_no_model(self):
        for name,value in [('config.json',None),('act-contract.json',None),('config.json','{'),
            ('act-contract.json','[]'),('config.json','x'*(1024*1024+1))]:
            with self.subTest(name=name,value_type=type(value).__name__):
                self.write();path=self.path/name
                if value is None:path.unlink()
                else:path.write_text(value,encoding='utf-8')
                with self.assertRaises((ValueError,KeyError)):self.publish()
                self.owner.emit.assert_not_called()
        self.manifest['schema']='unsupported';self.write()
        with self.assertRaises(ValueError):self.publish()
        self.owner.emit.assert_not_called()

    def test_checkpoint_report_step_mismatch_is_rejected_before_publication(self):
        for step in [3999,True]:
            with self.subTest(step=step),self.assertRaises(ValueError):self.publish(step=step)
        self.owner.emit.assert_not_called()

    def test_native_rl_file_and_non_act_directory_keep_existing_metadata(self):
        native=Path(self.temp.name)/'policy.safetensors';native.write_bytes(b'CPU fixture, not weights')
        provenance=dict(provider='native',reports=dict(checkpoint=dict(training_step=307200)),quality_assessed=False)
        model=self.publish(path=native,step=307200,summary=provenance)
        self.assertEqual(model['provenance'],provenance);self.assertEqual(model['training_step'],307200)
        self.owner.emit.reset_mock()
        (self.path/'act-contract.json').unlink();self.config=dict(type='zealot');self.write_native_config()
        model=self.publish(step=307200,summary=provenance)
        self.assertEqual(model['provenance'],provenance)

    def write_native_config(self):
        (self.path/'config.json').write_text(json.dumps(self.config),encoding='utf-8')


if __name__=='__main__':unittest.main()
