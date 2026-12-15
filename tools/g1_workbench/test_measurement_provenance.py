"""CPU-only raw-data, release, checkpoint and portable provenance boundaries."""
import copy
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import struct
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import measurement_provenance as measurement
from dataset import atomic_json
import test_data_releases as release_fixtures
import test_task_packages as package_fixtures
from assets import ROOT
from scene_profiles import observation_contract


def post_profile():
    return dict(schema='dorobot.post-state-measurement.v1',
        source='nexus-c94e14b-host-serial-kinematics-post-state-v1',
        phase='post-integrate-and-final-velocity-solve', velocity_frame='world',
        linear_velocity_point='center-of-mass; upstream solver convention', physics_mutated=False)


def read(path):
    return json.loads(path.read_text(encoding='utf-8'))


class ProvenanceContracts(unittest.TestCase):
    def test_raw_absence_is_unreported_not_current_reader_or_other_metadata(self):
        frame = dict(measurement=post_profile(), physics_contract={'measurement': post_profile()})
        before = copy.deepcopy(frame)
        self.assertEqual(measurement.frame_measurement_profile(frame), measurement.native_measurement_profile(None))
        self.assertEqual(frame, before)
        self.assertEqual(measurement.frame_measurement_profile({'physics_engine': {'measurement': post_profile()}}), post_profile())

    def test_explicit_null_malformed_boolean_and_unknown_phase_are_rejected(self):
        for value in (None, {}, [], 'post', dict(post_profile(), physics_mutated=0),
                      dict(post_profile(), phase='pre-integrate'),
                      {'schema': 'dorobot.native-measurement-unreported.v1', 'reported': 0}):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, 'measurement provenance'):
                measurement.frame_measurement_profile({'physics_engine': {'measurement': value}})
        for value in (None, {}, [], dict(measurement.unreported_provenance(), frames=True)):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, 'measurement provenance'):
                measurement.provenance_from({measurement.FIELD: value})
        self.assertEqual(measurement.provenance_from({})['status'], 'unreported')


class DataProvenance(unittest.TestCase):
    def setUp(self):
        self.fixture = release_fixtures.DatasetReleases(methodName='runTest')
        scratch=ROOT/'tmp/tests/measurement-data';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.fixture.base=Path(temporary.name)
        self.fixture.store=release_fixtures.Store(self.fixture.base/'data')
        self.fixture.workspace=release_fixtures.DataWorkspace(self.fixture.store.root)
        # DatasetReleases.record emits v1 camera frames; these tests vary only
        # measurement provenance, independently of the new-task camera default.
        self.fixture.store.save_task('reach','Reach','Move the left gripper',workflow=release_fixtures.default_workflow('reach-left'),
            observation_profile=observation_contract('nexus-balanced-v1'))
        self.fixture.episodes=[self.fixture.record(index) for index in range(3)]
        for episode in self.fixture.episodes:
            self.fixture.workspace.review_episode(episode['id'],dict(decision='accepted',outcome='success',frame_range=[1,3]))
        self.store = self.fixture.store
        self.workspace = self.fixture.workspace

    def mark(self, episodes=None, frame_indices=range(4), profile=None):
        for episode in episodes or self.fixture.episodes:
            for index in frame_indices:
                path = self.store.root/'episodes'/episode['id']/f'{index:06d}.json'
                value = read(path)
                value['physics_engine'] = dict(id='dimforge.nexus', measurement=post_profile() if profile is None else profile)
                atomic_json(path, value)

    def test_legacy_only_validation_stays_unknown_and_keeps_raw_dataset_hash(self):
        paths = list((self.store.root/'episodes').rglob('*.*'))
        hashes = {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}
        report = self.store.validate('reach')
        self.assertTrue(report['valid'], report['errors'])
        self.assertEqual(report['measurement_provenance']['status'], 'unreported')
        self.assertEqual(report['measurement_provenance']['frames'], 12)
        expected = hashlib.sha256(json.dumps(report['episode_sha256'], sort_keys=True).encode()).hexdigest()
        self.assertEqual(report['dataset_sha256'], expected)
        self.assertEqual(hashes, {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in paths})

    def test_new_only_release_counts_reviewed_frames_and_keeps_frozen_hash(self):
        self.mark()
        self.fixture.build()
        path = self.store.root/'datasets/first.json'
        raw = path.read_bytes(); frozen = read(path)
        report = self.workspace.validate_release('first')
        self.assertTrue(report['valid'], report['errors'])
        provenance = report['measurement_provenance']
        self.assertEqual(provenance['status'], 'reported')
        self.assertEqual(provenance['frames'], 6)
        self.assertEqual(provenance['episodes'], 3)
        self.assertEqual(provenance['profiles'][0]['measurement'], post_profile())
        self.assertEqual(report['dataset_sha256'], frozen['dataset_sha256'])
        self.assertEqual(report['release_sha256'], frozen['release_sha256'])
        self.assertEqual(path.read_bytes(), raw)

    def test_known_unknown_mix_is_rejected_before_new_release_publication(self):
        self.mark([self.fixture.episodes[0]])
        report = self.store.validate('reach')
        self.assertFalse(report['valid'])
        self.assertEqual(report['measurement_provenance']['status'], 'mixed')
        self.assertEqual(sorted(entry['frames'] for entry in report['measurement_provenance']['profiles']), [4, 8])
        with self.assertRaisesRegex(ValueError, 'Mixed measurement provenance'):
            self.fixture.build()
        self.assertFalse((self.store.root/'datasets/first.json').exists())

    def test_trim_outside_drift_remains_invalid_without_counting_trimmed_frames(self):
        self.mark()
        path = self.store.root/'episodes'/self.fixture.episodes[0]['id']/'000000.json'
        value = read(path); value.pop('physics_engine'); atomic_json(path, value)
        selected = {episode['id']: [1, 3] for episode in self.fixture.episodes}
        report = self.store.validate('reach', measurement_frame_ranges=selected)
        self.assertFalse(report['valid'])
        self.assertTrue(any('changed inside episode' in error for error in report['errors']))
        self.assertEqual(report['measurement_provenance']['frames'], 6)
        self.assertEqual(report['measurement_provenance']['status'], 'reported')

    def test_legacy_unreported_release_validation_keeps_hash(self):
        self.workspace.build_release(dict(task_id='reach',release_id='legacy',seed=42))
        path = self.store.root/'datasets/legacy.json'; original = path.read_bytes(); frozen = read(path)
        report = self.workspace.validate_release('legacy')
        self.assertTrue(report['valid'], report['errors'])
        self.assertEqual(report['measurement_provenance']['status'], 'unreported')
        self.assertEqual(report['measurement_provenance']['frames'], 6)
        self.assertEqual(report['dataset_sha256'], frozen['dataset_sha256'])
        self.assertEqual(report['release_sha256'], frozen['release_sha256'])
        self.assertEqual(path.read_bytes(), original)

    def test_bundle_preserves_actual_provenance_and_old_absence_is_compatible(self):
        import vla
        from train_bundle import verify_bundle
        self.mark()
        validation = self.store.validate('reach')
        output = self.fixture.base/'export'; output.mkdir()
        vla.export(dict(output=str(output), task_id='reach'), self.store, validation)
        with zipfile.ZipFile(output/'training-bundle.zip') as archive:
            for name in ('measurement_provenance.py','dataset.py','vla.py','train_bundle.py'):
                self.assertEqual(archive.read('tools/g1_workbench/'+name),(ROOT/'tools/g1_workbench'/name).read_bytes())
            archive.extractall(self.fixture.base/'bundle')
        bundle = self.fixture.base/'bundle'
        spec, warnings = verify_bundle(bundle)
        self.assertEqual(spec[measurement.FIELD], validation['measurement_provenance'])
        self.assertEqual(spec['validation']['measurement_provenance'], spec[measurement.FIELD])
        self.assertFalse(warnings)
        probe=('import hashlib,importlib,json,pathlib,sys;root=pathlib.Path(sys.argv[1]).resolve();'
               'sys.path.insert(0,str(root));expected=json.loads(sys.argv[2]);'
               'modules=[importlib.import_module(name) for name in expected];'
               'assert all(pathlib.Path(m.__file__).resolve().parent==root for m in modules);'
               'assert all(hashlib.sha256(pathlib.Path(m.__file__).read_bytes()).hexdigest()==expected[m.__name__] for m in modules);'
               'assert "torch" not in sys.modules;print("Standalone bundle source identity verified")')
        expected={name:hashlib.sha256((ROOT/'tools/g1_workbench'/(name+'.py')).read_bytes()).hexdigest()
                  for name in ('measurement_provenance','dataset','vla','train_bundle')}
        identity=subprocess.run([sys.executable,'-I','-c',probe,str(bundle/'tools/g1_workbench'),json.dumps(expected)],
                                capture_output=True,text=True,timeout=30)
        self.assertEqual(identity.returncode,0,identity.stderr+identity.stdout)
        process = subprocess.run([sys.executable, str(bundle/'tools/g1_workbench/train_bundle.py'),
                                  str(bundle), '--validate-only'], cwd=bundle,
                                 capture_output=True, text=True, timeout=30)
        self.assertEqual(process.returncode, 0, process.stderr+process.stdout)
        actual = read(bundle/'tmp/bundle-validation.json')
        self.assertEqual(actual['measurement_provenance'], spec[measurement.FIELD])
        # Legacy absence is permitted, while an explicit null is rejected.
        (bundle/'bundle-manifest.json').unlink()
        spec.pop(measurement.FIELD); spec['validation'].pop('measurement_provenance')
        atomic_json(bundle/'training-spec.json', spec)
        old, warnings = verify_bundle(bundle)
        self.assertNotIn(measurement.FIELD, old)
        self.assertTrue(any('unreported' in warning for warning in warnings))
        for key in (measurement.FIELD,):
            malformed = dict(spec, **{key: None})
            atomic_json(bundle/'training-spec.json', malformed)
            with self.assertRaisesRegex(ValueError, 'measurement provenance'):
                verify_bundle(bundle)

    def test_new_training_checkpoint_serializes_actual_frame_provenance_on_cpu(self):
        """Exercise real checkpoint publication with a tiny CPU test policy.

        This verifies metadata plumbing, not SmolVLA training or task quality.
        """
        from dataclasses import dataclass
        from types import SimpleNamespace
        import torch
        import vla
        from safetensors.torch import save_file
        self.mark()
        expected = self.store.validate('reach')['measurement_provenance']
        self.assertFalse(torch.cuda.is_initialized())
        @dataclass
        class Preset:
            lr: float = .001
            grad_clip_norm: float = 1.
            def build(self, parameters):
                return torch.optim.Adam(parameters, lr=self.lr)
        class Policy(torch.nn.Module):
            def __init__(self):
                super().__init__(); self.weight = torch.nn.Parameter(torch.tensor(.5))
                self.config = SimpleNamespace(chunk_size=10, n_action_steps=2, get_optimizer_preset=lambda: Preset())
            def forward(self, value, reduction=None):
                loss = self.weight.square()
                return (loss[None] if reduction == 'none' else loss), {}
            def save_pretrained(self, directory):
                save_file({'test.weight': self.weight.detach()}, str(directory/'model.safetensors'))
                atomic_json(directory/'config.json', {'type': 'cpu-metadata-fixture'})
            def select_action(self, value): return torch.zeros(16)
            def reset(self): pass
        class Processor:
            def __call__(self, value): return value
            def save_pretrained(self, directory): pass
        profile = dict(requested='cpu', device='cpu', precision='float32')
        # The processor is an external framework boundary; the real CPU policy,
        # optimizer, dataset sampling and checkpoint publication run below.
        processor_module = SimpleNamespace(make_smolvla_pre_post_processors=lambda *args, **kwargs: (Processor(), Processor()))
        module_name='lerobot.policies.smolvla.processor_smolvla'
        original=sys.modules.get(module_name)
        sys.modules[module_name]=processor_module
        # Restore only our injected boundary. A whole sys.modules snapshot would
        # unload Torch's lazily imported modules while retaining its C++ registry.
        self.addCleanup(lambda:sys.modules.pop(module_name,None) if original is None else sys.modules.__setitem__(module_name,original))
        with patch.object(vla, 'setup_policy', return_value=Policy()), \
             patch.object(vla, 'execution_profile', return_value=profile):
            vla.run(dict(kind='vla_train', task_id='reach', data_root=str(self.store.root),
                         output=str(self.fixture.base/'cpu-training'), steps=1, checkpoint_count=0,
                         action_label_source='slewed_command', scheduler='constant', device='cpu'))
        manifest = read(self.fixture.base/'cpu-training/policy/g1-contract.json')
        self.assertEqual(manifest[measurement.FIELD], expected)
        self.assertEqual(manifest['device'], 'cpu')
        self.assertFalse(torch.cuda.is_initialized())


class ModelAndPackageProvenance(unittest.TestCase):
    def setUp(self):
        self.fixture = package_fixtures.TaskPackages(methodName='runTest')
        import task_packages as packages
        from nexus_model import model_contract
        from physics_contract import physics_contract
        from scene_profiles import observation_contract
        scratch=ROOT/'tmp/tests/measurement-packages';scratch.mkdir(parents=True,exist_ok=True)
        self.fixture.temporary=tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(self.fixture.temporary.cleanup)
        self.fixture.root=Path(self.fixture.temporary.name)
        self.fixture.source=self.fixture.root/'source';self.fixture.source.mkdir()
        task=dict(id='reach-right',title='Reach right',instruction='Move the right gripper to the blue target.',
                  physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
        self.fixture.contract=dict(schema=packages.VLA,model_sha256=model_contract()[1],action_names=packages.ACTION_NAMES,
            cameras=packages.CAMERAS,fps=10,task=task,physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
        atomic_json(self.fixture.source/'g1-contract.json',self.fixture.contract)
        features={'observation.state':{'shape':[16]},**{f'observation.images.camera{i}':{'shape':[3,480,640]} for i in range(1,4)}}
        atomic_json(self.fixture.source/'config.json',dict(type='smolvla',input_features=features,output_features={'action':{'shape':[16]}},vlm_model_name='local-tokenizer'))
        atomic_json(self.fixture.source/'dataset-stats.json',{key:dict(mean=[0.]*16,std=[1.]*16) for key in ('action','observation.state')})
        header=json.dumps({'fixture.weight':dict(dtype='F32',shape=[1],data_offsets=[0,4])}).encode();header+=b' '*((-len(header))%8)
        (self.fixture.source/'model.safetensors').write_bytes(struct.pack('<Q',len(header))+header+struct.pack('<f',.5))
        self.fixture.report=packages.export_task_package(dict(checkpoint=str(self.fixture.source),output=str(self.fixture.root/'export'),
            id='reach-module',title='Reach module',description='Frozen reach deployment',version='1.2.0'))
        self.fixture.package=Path(self.fixture.report['package'])
        self.fixture.registry=packages.ModuleRegistry(self.fixture.root/'modules')
        self.source = self.fixture.source

    def reported(self):
        inventory = measurement.MeasurementInventory()
        inventory.add({'physics_engine': {'measurement': post_profile()}}, 'episode')
        return inventory.report()

    def test_legacy_load_is_explicit_unknown_without_rewriting_checkpoint(self):
        from policy_session import validate_contract
        path = self.source/'g1-contract.json'; original = path.read_bytes()
        _, manifest = validate_contract(self.source, self.fixture.contract['model_sha256'])
        self.assertEqual(manifest[measurement.FIELD], measurement.unreported_provenance())
        self.assertEqual(path.read_bytes(), original)

    def test_model_package_roundtrip_retains_provenance_and_separates_runtime(self):
        import task_packages as packages
        from policy_session import validate_contract
        provenance = self.reported()
        contract = dict(self.fixture.contract, **{measurement.FIELD: provenance})
        atomic_json(self.source/'g1-contract.json', contract)
        _, loaded = validate_contract(self.source, contract['model_sha256'])
        self.assertEqual(loaded[measurement.FIELD], provenance)
        result = packages.export_task_package(dict(checkpoint=str(self.source), output=str(self.fixture.root/'reported'),
                                                   id='reported', title='Reported fixture'))
        with zipfile.ZipFile(result['package']) as archive:
            portable = json.loads(archive.read('model/g1-contract.json'))
            manifest = json.loads(archive.read('manifest.json'))
        self.assertEqual(portable[measurement.FIELD], provenance)
        self.assertEqual(manifest['model'][measurement.FIELD], provenance)
        entry = self.fixture.registry.import_package(result['package'])
        self.assertEqual(entry['manifest']['model'][measurement.FIELD], provenance)
        # No installed-reader profile is consulted by metadata-only load/import.
        self.assertNotIn('current_runtime_measurement', portable)

    def test_malformed_manifest_and_package_are_not_silently_ignored(self):
        import task_packages as packages
        from policy_session import validate_contract
        contract = dict(self.fixture.contract, **{measurement.FIELD: None})
        atomic_json(self.source/'g1-contract.json', contract)
        with self.assertRaisesRegex(ValueError, 'measurement provenance'):
            validate_contract(self.source, contract['model_sha256'])
        with self.assertRaisesRegex(ValueError, 'measurement provenance'):
            packages.export_task_package(dict(checkpoint=str(self.source), output=str(self.fixture.root/'malformed'),
                                               id='malformed', title='Malformed fixture'))
        def malformed_package(items):
            changed = []
            for info, raw in items:
                if info.filename == 'manifest.json':
                    manifest = json.loads(raw)
                    manifest['model'][measurement.FIELD] = None
                    raw = json.dumps(manifest).encode()
                changed.append((info, raw))
            return changed
        tampered = self.fixture.rewrite('malformed-provenance.zip', malformed_package)
        with self.assertRaisesRegex(ValueError, 'measurement provenance'):
            self.fixture.registry.import_package(tampered)


class RLPackageProvenance(unittest.TestCase):
    def test_optional_training_engine_roundtrip_does_not_fabricate_frame_counts(self):
        import task_packages as packages
        import torch
        from nexus_model import model_contract, joint_limits, controller_recipe
        from physics_contract import physics_contract
        scratch = ROOT/'tmp/tests/measurement-rl'
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as folder:
            root = Path(folder); source = root/'policy.zip'
            tensors = {}
            for key, shape in packages._actor_shapes(12).items():
                if key == 'mean': name = 'features_extractor.mean'
                elif key == 'std': name = 'features_extractor.std'
                else:
                    index = int(key[1:]); prefix = f'mlp_extractor.policy_net.{2*index}' if index < 3 else 'action_net'
                    name = prefix+('.weight' if key.startswith('w') else '.bias')
                tensors[name] = torch.ones(shape) if key == 'std' else torch.zeros(shape)
            stream = io.BytesIO(); torch.save(tensors, stream)
            with zipfile.ZipFile(source, 'w') as archive: archive.writestr('policy.pth', stream.getvalue())
            scene, digest = model_contract('floating'); names = list(joint_limits())
            controller = dict(joint_names=names, **{key: [controller_recipe(name)[key] for name in names]
                                                   for key in ('kp', 'kd', 'effort')})
            contract = dict(contract=packages.LOCOMOTION, model_sha256=digest,
                assets_sha256=hashlib.sha256(json.dumps(scene['assets'], sort_keys=True, separators=(',', ':')).encode()).hexdigest(),
                task=dict(actions=12, upper_feedback='actual', dt=.02, timestep=.0025),
                actions=12, observation_dim=395, physics_contract=physics_contract('floating'), controller_parameters=controller)
            engines = (None, dict(id='dimforge.nexus', version='0.7.0'),
                       dict(id='dimforge.nexus', version='0.7.0', measurement=post_profile()))
            for index, engine in enumerate(engines):
                current = dict(contract)
                if engine is not None: current['physics_engine'] = engine
                atomic_json(source.with_suffix('.json'), current)
                result = packages.export_task_package(dict(checkpoint=str(source), output=str(root/f'export-{index}'),
                    id=f'rl-{index}', title='CPU tensor fixture', description='Metadata test, no simulation'))
                with zipfile.ZipFile(result['package']) as archive:
                    portable = json.loads(archive.read('model/policy.json'))
                    manifest = json.loads(archive.read('manifest.json'))
                self.assertEqual(portable.get('physics_engine'), engine)
                self.assertEqual(manifest['model'].get('physics_engine'), engine)
                self.assertNotIn(measurement.FIELD, portable)
                registry = packages.ModuleRegistry(root/f'registry-{index}')
                registry.import_package(result['package'])
            for bad in (None, {'measurement': None}, {'measurement': dict(post_profile(), phase='pre-integrate')}):
                atomic_json(source.with_suffix('.json'), dict(contract, physics_engine=bad))
                with self.assertRaisesRegex(ValueError, 'measurement provenance'):
                    packages.export_task_package(dict(checkpoint=str(source), output=str(root/'bad'),
                        id='bad', title='Bad metadata', description='Must not load'))
            self.assertFalse(torch.cuda.is_initialized())


if __name__ == '__main__':
    unittest.main()
