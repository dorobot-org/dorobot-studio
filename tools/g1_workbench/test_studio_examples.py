"""Distributed inference examples and canonical import, without GPU/prediction."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import socket
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from native_profiles import checkpoint_contract
from studio_models import contract,diagnostic_request,identify
from studio_fixed_example import require_fixed_example
from studio_dataset_pipeline import _io_path

ROOT=Path(__file__).resolve().parents[2]
EXAMPLES=ROOT/'data/robotics_examples'


def sha(path):
    with path.open('rb') as stream:return hashlib.file_digest(stream,'sha256').hexdigest()


class DistributedExamples(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.manifest=json.loads((EXAMPLES/'manifest.json').read_text(encoding='utf-8'))

    def setUp(self):
        if self._testMethodName=='test_import_command_delegates_to_prepared_runtime_python':return
        missing=[entry['id']+'/'+name for entry in self.manifest['examples'] for name in entry['files']
                 if name.endswith('.safetensors') and not _io_path(EXAMPLES/entry['id']/name).is_file()]
        if missing:self.skipTest('Example weights are not prepared; use mise run robotics:models after HF publication is configured (no implicit download): '+', '.join(missing))

    def test_exact_inference_closure_hashes_and_portable_metadata(self):
        self.assertEqual(self.manifest['schema'],'dorobot.studio-robotics-examples.v1')
        def portable(value):
            if isinstance(value,dict):
                for item in value.values():portable(item)
            elif isinstance(value,list):
                for item in value:portable(item)
            elif isinstance(value,str):
                self.assertNotIn(':\\',value);self.assertNotIn(':/',value.replace('https://',''))
                self.assertFalse(value.startswith(('/Users/','/home/','/tmp/')))
        for entry in self.manifest['examples']:
            self.assertTrue(entry['inference_only']);self.assertFalse(entry['full_resume'])
            directory=EXAMPLES/entry['id']
            self.assertEqual({p.name for p in directory.iterdir()},set(entry['files']))
            for name,expected in entry['files'].items():
                path=directory/name
                self.assertEqual(path.stat().st_size,expected['bytes'],'Model payload differs from its locked manifest: '+str(path))
                self.assertEqual(sha(path),expected['sha256'])
                if path.suffix=='.json':portable(json.loads(path.read_text(encoding='utf-8')))
            self.assertFalse((directory/'trainer.pt').exists())
            self.assertEqual(sha(directory/('model.safetensors' if entry['provider']=='act' else 'policy.safetensors')),entry['source_weight_sha256'])

    def test_native_contracts_identify_stand_and_walk_without_native_execution(self):
        for entry in self.manifest['examples']:
            if entry['provider']!='native':continue
            path=EXAMPLES/entry['model']
            provider,metadata=identify(path);self.assertEqual(provider,'native')
            module,value=checkpoint_contract(path)
            self.assertEqual(module.RUNNER,entry['runner']);self.assertEqual(value['runner'],entry['runner'])
            self.assertTrue(metadata['inference_only']);self.assertFalse(metadata['supports_resume'])

    def test_act_fixed_domain_and_execute_ten_are_self_contained_contracts(self):
        entry=next(e for e in self.manifest['examples'] if e['provider']=='act')
        path=EXAMPLES/entry['model'];provider,metadata=identify(path)
        self.assertEqual(provider,'act');contract(path)
        scope=require_fixed_example(metadata,entry['load_parameters'])
        self.assertEqual(scope['episode_ids'],['20261201-094424-9b08a481'])
        self.assertEqual(entry['load_parameters']['n_action_steps'],10)
        self.assertEqual(entry['initial_state']['object_position_m'],[.3,.14,.74])
        self.assertEqual(metadata['task']['workflow'],entry['task_configuration']['workflow'])
        self.assertFalse((EXAMPLES/'episodes').exists())
        with self.assertRaisesRegex(ValueError,'explicit fixed_example_mode'):diagnostic_request(metadata,{})
        with self.assertRaisesRegex(ValueError,'differs'):diagnostic_request(metadata,dict(entry['load_parameters'],diagnostic_episode='wrong-id'))

    def test_canonical_cli_import_all_examples_into_isolated_project(self):
        spec=importlib.util.spec_from_file_location('isolated_studio_setup',ROOT/'tools/studio_robotics_setup.py')
        setup=importlib.util.module_from_spec(spec);spec.loader.exec_module(setup)
        scratch=ROOT/'tmp/robotics-distribution-audit/import-fixtures';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            project=Path(temporary)/('project-'+'a'*100)/('nested-'+'b'*100)
            self.assertGreater(len(str(project)),300)
            _io_path(project).mkdir(parents=True)
            try:
                # The model sources, destinations and final receipt all exceed
                # MAX_PATH, even when the checkout itself has a short pathname.
                with patch.object(setup,'PROJECT',project):
                    rejected=Path(temporary)/'outside-project'
                    with self.assertRaisesRegex(ValueError,'stay inside this Studio project'):
                        setup.copy_verified(EXAMPLES,rejected)
                    self.assertFalse(rejected.exists())
                    setup.copy_verified(EXAMPLES,project/'data/robotics_examples')
                for entry in self.manifest['examples']:
                    args=SimpleNamespace(model=project/'data/robotics_examples'/entry['model'],bundle=None,source_root=None,build_tools=False,rl_sources=False)
                    captured=io.StringIO()
                    with patch.object(setup,'PROJECT',project),patch.object(setup,'DATA',project/'workbench-data/robotics'),contextlib.redirect_stdout(captured):
                        setup.import_local(args)
                    receipt=json.loads(captured.getvalue());path=Path(receipt['model']['path'])
                    self.assertTrue(path.is_relative_to(_io_path(project)));self.assertEqual(receipt['model']['provider'],entry['provider'])
                    receipt_path=Path(receipt['receipt_path'])
                    self.assertGreater(len(str(receipt_path)),300)
                    self.assertEqual(json.loads(receipt_path.read_text(encoding='utf-8'))['model'],receipt['model'])
                    folder=_io_path(path if path.is_dir() else path.parent)
                    self.assertEqual({p.name for p in folder.iterdir()},set(entry['files']))
                    for name,expected in entry['files'].items():self.assertEqual(sha(folder/name),expected['sha256'])
                # A tiny declared bundle exercises manifest reads and the same
                # target safety checks, without copying training data.
                bundle=project/'bundle-source';_io_path(bundle).mkdir()
                payload=b'isolated bundle payload';_io_path(bundle/'payload.bin').write_bytes(payload)
                metadata=dict(files={'payload.bin':dict(bytes=len(payload),sha256=hashlib.sha256(payload).hexdigest())})
                _io_path(bundle/'bundle-manifest.json').write_text(json.dumps(metadata),encoding='utf-8')
                captured=io.StringIO()
                with patch.object(setup,'PROJECT',project),patch.object(setup,'DATA',project/'workbench-data/robotics'),contextlib.redirect_stdout(captured):
                    setup.import_local(SimpleNamespace(model=None,bundle=bundle,source_root=None,build_tools=False,rl_sources=False))
                receipt=json.loads(captured.getvalue())
                self.assertEqual((Path(receipt['dataset']['path'])/'payload.bin').read_bytes(),payload)
                self.assertTrue(Path(receipt['receipt_path']).is_file())
            finally:
                # Include the long parent component, leaving only the empty
                # TemporaryDirectory root for its ordinary-path cleanup.
                cleanup_target=project.parent
                self.assertEqual(cleanup_target.parent,Path(temporary))
                cleanup_io=_io_path(cleanup_target)
                self.assertFalse(cleanup_io.is_symlink() or cleanup_io.is_junction())
                self.assertTrue(cleanup_io.resolve().is_relative_to(_io_path(scratch).resolve()))
                shutil.rmtree(cleanup_io)

    def test_import_command_delegates_to_prepared_runtime_python(self):
        spec=importlib.util.spec_from_file_location('isolated_studio_setup_route',ROOT/'tools/studio_robotics_setup.py')
        setup=importlib.util.module_from_spec(spec);spec.loader.exec_module(setup)
        scratch=ROOT/'tmp/robotics-distribution-audit/import-fixtures';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            runtime=Path(temporary)/'runtime-python.exe';runtime.write_bytes(b'fixture; execution is mocked')
            arguments=['studio_robotics_setup.py','import','--model','data/robotics_examples/g1-walk23/policy.safetensors']
            with patch.object(setup,'PYTHON',runtime),patch.object(setup.sys,'argv',arguments),patch.object(setup.subprocess,'run') as run,patch.object(setup,'import_local') as imported:
                setup.main()
            self.assertEqual(run.call_args.args[0],[str(runtime),str(Path(setup.__file__)),*arguments[1:]])
            imported.assert_not_called()

    def test_act_strict_cpu_load_with_empty_caches_and_downloads_blocked(self):
        if importlib.util.find_spec('torch') is None or importlib.util.find_spec('lerobot') is None:
            self.skipTest('ACT CPU construction requires the explicit robotics:setup --training dependencies')
        scratch=ROOT/'tmp/robotics-distribution-audit/cpu-load';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            cache=Path(temporary)
            environment=dict(HF_HOME=str(cache/'hf'),TORCH_HOME=str(cache/'torch'),HF_HUB_OFFLINE='1',TRANSFORMERS_OFFLINE='1')
            with patch.dict(os.environ,environment):
                import torch
                from torchvision.models import ResNet18_Weights
                from lerobot.configs import PreTrainedConfig
                from lerobot.policies.act.configuration_act import ACTConfig
                from lerobot.policies.act.modeling_act import ACTPolicy
                from safetensors.torch import load_model
                torch.set_num_threads(2)
                path=EXAMPLES/'g1-woodblock-act4002'
                blocked=AssertionError('Inference attempted a network/backbone download')
                with patch.object(socket.socket,'connect',side_effect=blocked),patch.object(ResNet18_Weights,'get_state_dict',side_effect=blocked),patch('torch.hub.load_state_dict_from_url',side_effect=blocked),patch('huggingface_hub.hf_hub_download',side_effect=blocked):
                    saved=PreTrainedConfig.from_pretrained(path)
                    self.assertIsInstance(saved,ACTConfig);self.assertIsNone(saved.pretrained_backbone_weights)
                    saved.device='cpu';saved.pretrained_backbone_weights=None
                    policy=ACTPolicy(saved)
                    missing,unexpected=load_model(policy,str(path/'model.safetensors'),strict=True)
                    self.assertFalse(missing);self.assertFalse(unexpected)
                    policy.eval()
                    self.assertTrue(all(parameter.device.type=='cpu' for parameter in policy.parameters()))
                    self.assertEqual(saved.output_features['action'].shape,(12,))
                    self.assertFalse(any(p.is_file() for p in cache.rglob('*')))
                receipt=dict(passed=True,scope='Real CPU ACT construction and strict full-weight load only; no inference, training, simulator or GPU.',
                    model_sha256=sha(path/'model.safetensors'),loaded_state_tensors=len(policy.state_dict()),
                    parameters=sum(p.numel() for p in policy.parameters()),action_shape=list(saved.output_features['action'].shape),
                    pretrained_backbone_weights=saved.pretrained_backbone_weights,empty_cache_files=0,network_downloads_blocked=True,
                    missing_keys=list(missing),unexpected_keys=list(unexpected),device='cpu')
                (scratch/'receipt.json').write_text(json.dumps(receipt,indent=2)+'\n',encoding='utf-8')


if __name__=='__main__':unittest.main()
