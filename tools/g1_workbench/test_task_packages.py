"""Real ZIP/filesystem deployment boundary tests; small tensors are format fixtures.

These tests do not claim the tiny SmolVLA fixture is a trained executable policy.
Real policy extraction/inference is verified separately against local checkpoints.
"""
import concurrent.futures
import hashlib
import json
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import warnings
import zipfile

import task_packages as packages
from physics_contract import physics_contract
from scene_profiles import observation_contract
from nexus_model import model_contract


def write_json(path,value):path.write_text(json.dumps(value),encoding='utf-8')


class TaskPackages(unittest.TestCase):
    def test_package_round_trip_preserves_explicit_new_and_absent_legacy_posture(self):
        import copy
        from environment_catalog import load_environment,environment_contract
        from task_workflows import default_workflow,task_semantics
        modern=default_workflow('pick-place-left');legacy=copy.deepcopy(modern);legacy.pop('posture_profile')
        environment=environment_contract(load_environment('g1-nearbench-blocks'))
        for label,workflow in (('modern',modern),('legacy',legacy)):
            contract=copy.deepcopy(self.contract)
            sensor=observation_contract('nexus-balanced-rgbd-v2' if label=='modern' else 'nexus-balanced-v1')
            contract['observation_profile']=sensor
            contract['environment_contract']=environment
            contract['task'].update(id='grasp-'+label,instruction='Pick and place the block.',environment_contract=environment,workflow=workflow,observation_profile=sensor)
            write_json(self.source/'g1-contract.json',contract)
            result=packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/label),
                id='grasp-'+label,title='Grasp package '+label,description='Format fixture only',version='1.0.0'))
            entry=self.registry.import_package(result['package'])
            self.assertEqual(entry['manifest']['task']['workflow'],workflow)
            self.assertEqual(task_semantics(entry['manifest']['task']),task_semantics(contract['task']))
            self.assertEqual('posture_profile' in entry['manifest']['task']['workflow'],label=='modern')

    def setUp(self):
        base=packages.ASSETS.parents[1]/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=base);self.root=Path(self.temporary.name)
        self.source=self.root/'source';self.source.mkdir()
        task=dict(id='reach-right',title='Reach right',instruction='Move the right gripper to the blue target.',
                  physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
        self.contract=dict(schema=packages.VLA,model_sha256=model_contract()[1],
            action_names=packages.ACTION_NAMES,cameras=packages.CAMERAS,fps=10,task=task,
            physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
        write_json(self.source/'g1-contract.json',self.contract)
        features={'observation.state':{'shape':[16]},**{f'observation.images.camera{i}':{'shape':[3,480,640]} for i in range(1,4)}}
        write_json(self.source/'config.json',dict(type='smolvla',input_features=features,output_features={'action':{'shape':[16]}},vlm_model_name='C:/original/cache'))
        write_json(self.source/'dataset-stats.json',{key:dict(mean=[0.]*16,std=[1.]*16) for key in ('action','observation.state')})
        header=json.dumps({'fixture.weight':dict(dtype='F32',shape=[1],data_offsets=[0,4])}).encode();header+=b' '*((-len(header))%8)
        (self.source/'model.safetensors').write_bytes(struct.pack('<Q',len(header))+header+struct.pack('<f',.5))
        (self.source/'trainer.pt').write_bytes(b'optimizer must never ship')
        (self.source/'arbitrary.py').write_text('raise RuntimeError("must never execute")')
        self.report=packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/'export'),
            id='reach-module',title='Reach module',description='Frozen reach deployment',version='1.2.0'))
        self.package=Path(self.report['package']);self.registry=packages.ModuleRegistry(self.root/'modules')

    def tearDown(self):self.temporary.cleanup()

    def rewrite(self,name,transform):
        destination=self.root/name
        with zipfile.ZipFile(self.package) as archive:items=[(info,archive.read(info)) for info in archive.infolist()]
        with warnings.catch_warnings():
            warnings.simplefilter('ignore',UserWarning)
            with zipfile.ZipFile(destination,'w') as archive:
                for info,data in transform(items):archive.writestr(info,data)
        return destination

    def test_deployment_lifecycle_keeps_source_and_freezes_task(self):
        source_hash=packages._hash(self.source/'model.safetensors');package_hash=packages._hash(self.package)
        entry=self.registry.import_package(self.package)
        self.assertFalse(entry['enabled']);self.assertEqual(entry['config']['side'],'right')
        self.assertEqual(entry['manifest']['task'],self.contract['task'])
        with self.assertRaisesRegex(ValueError,'disabled'):self.registry.resolve(entry['id'])
        self.registry.configure(entry['id'],{'device':'cpu','timeout_seconds':12})
        self.registry.set_enabled(entry['id'],True)
        current=self.registry.resolve(entry['id']);self.assertTrue(current['enabled'])
        self.assertTrue((Path(current['checkpoint'])/'model.safetensors').is_file())
        self.assertFalse((Path(current['checkpoint'])/'trainer.pt').exists())
        for bad in ({'instruction':'new task'},{'timeout_seconds':0},{'device':'automatic'},{'side':'both'},{'side':'left'}):
            with self.assertRaises(ValueError):self.registry.configure(entry['id'],bad)
        self.registry.set_enabled(entry['id'],False);self.registry.remove(entry['id'])
        self.assertEqual(self.registry.list(),[])
        self.assertEqual(packages._hash(self.source/'model.safetensors'),source_hash)
        self.assertEqual(packages._hash(self.package),package_hash)

    def test_export_contains_no_optimizer_source_or_absolute_model_cache(self):
        with zipfile.ZipFile(self.package) as archive:
            self.assertEqual(set(archive.namelist()),{'manifest.json','model/config.json','model/dataset-stats.json','model/g1-contract.json','model/model.safetensors'})
            config=json.loads(archive.read('model/config.json'));self.assertNotIn('C:',config['vlm_model_name'])
            self.assertFalse(config['push_to_hub']);self.assertFalse(config['compile_model'])
            contract=json.loads(archive.read('model/g1-contract.json'));manifest=json.loads(archive.read('manifest.json'))
            self.assertEqual(contract['physics_contract'],physics_contract())
            self.assertEqual(contract['observation_profile'],observation_contract('nexus-balanced-v1'))
            self.assertEqual(contract['task'],manifest['task'])
            self.assertEqual(manifest['model']['physics_contract'],contract['physics_contract'])
        self.assertTrue((self.root/'export/export.json').is_file())
        with self.assertRaises(ValueError):packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/'export'),id='another',title='Existing'))

    def test_action_semantics_and_recipe_survive_deployment_export(self):
        recipe=dict(action_label_source='requested_target',chunk_size=10,n_action_steps=2)
        write_json(self.source/'g1-contract.json',dict(self.contract,
                   action_label_source='requested_target',training_recipe=recipe))
        report=packages.export_task_package(dict(checkpoint=str(self.source),
            output=str(self.root/'recipe-export'),id='recipe-module',title='Recipe module'))
        with zipfile.ZipFile(report['package']) as archive:
            contract=json.loads(archive.read('model/g1-contract.json'))
        self.assertEqual(contract['action_label_source'],'requested_target')
        self.assertEqual(contract['training_recipe'],recipe)
        entry=self.registry.import_package(Path(report['package']))
        self.assertEqual(entry['manifest']['task'],self.contract['task'])
        write_json(self.source/'g1-contract.json',dict(self.contract,action_label_source='unknown'))
        with self.assertRaisesRegex(ValueError,'action label semantics'):
            packages.export_task_package(dict(checkpoint=str(self.source),
                output=str(self.root/'bad-recipe'),id='bad-recipe',title='Bad recipe'))

    def test_legacy_engine_and_observation_are_rejected_even_with_current_model_hash(self):
        original=(self.source/'g1-contract.json').read_bytes()
        for index,change in enumerate(({'physics_contract':physics_contract(legacy=True)},
                                      {'observation_profile':observation_contract('legacy-v1')})):
            write_json(self.source/'g1-contract.json',dict(self.contract,**change))
            with self.assertRaisesRegex(ValueError,'engine/controller mismatch|observation profile'):
                packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/f'rejected-{index}'),id=f'rejected-{index}',title='Rejected fixture'))
            self.assertFalse((self.root/f'rejected-{index}/task-package.zip').exists())
        (self.source/'g1-contract.json').write_bytes(original)

    def test_registry_import_allocates_no_torch_or_nexus_gpu_context(self):
        code=("import sys;sys.path.insert(0,sys.argv[1]);from task_packages import ModuleRegistry;"
              "r=ModuleRegistry(sys.argv[3]);e=r.import_package(sys.argv[2]);r.set_enabled(e['id'],True);r.resolve(e['id']);"
              "assert not any(n in sys.modules for n in ('torch','nexus3d','mujoco'));print('metadata-only import/resolve passed')")
        result=subprocess.run([sys.executable,'-c',code,str(Path(packages.__file__).parent),str(self.package),str(self.root/'isolated-registry')],
                              capture_output=True,text=True,encoding='utf-8',timeout=30)
        self.assertEqual(result.returncode,0,result.stdout+result.stderr)

    def test_existing_legacy_install_can_be_listed_but_not_resolved(self):
        entry=self.registry.import_package(self.package);directory=self.registry.root/entry['id']
        model=directory/'model/g1-contract.json';contract=json.loads(model.read_text(encoding='utf-8'))
        for value in (contract,contract['task']):
            value.pop('physics_contract',None);value.pop('observation_profile',None)
        write_json(model,contract)
        path=directory/'manifest.json';manifest=json.loads(path.read_text(encoding='utf-8'))
        manifest['task']=contract['task']
        manifest['model'].pop('physics_contract');manifest['model'].pop('observation_profile')
        manifest['model']['contract_sha256']=packages._hash(model)
        for item in manifest['files']:
            if item['path']=='model/g1-contract.json':item.update(bytes=model.stat().st_size,sha256=packages._hash(model))
        write_json(path,manifest)
        install_path=directory/'module.json';install=json.loads(install_path.read_text(encoding='utf-8'))
        install.update(enabled=True,manifest_sha256=packages._hash(path));write_json(install_path,install)
        original={p:p.read_bytes() for p in (model,path,install_path)}
        listed=self.registry.list()[0];self.assertEqual(listed['id'],entry['id']);self.assertNotIn('error',listed)
        with self.assertRaisesRegex(ValueError,'engine/controller mismatch'):self.registry.resolve(entry['id'])
        self.assertEqual(original,{p:p.read_bytes() for p in original})

    def test_wheel_era_nexus_package_imports_without_rewriting_immutable_metadata(self):
        def previous_release(items):
            values={info.filename:data for info,data in items}
            contract=json.loads(values['model/g1-contract.json'])
            for value in (contract,contract['task']):
                value['physics_contract']['engine']['version']='0.3.0'
            raw=json.dumps(contract).encode('utf-8')
            values['model/g1-contract.json']=raw
            manifest=json.loads(values['manifest.json'])
            manifest['task']=contract['task']
            manifest['model']['physics_contract']=contract['physics_contract']
            manifest['model']['contract_sha256']=hashlib.sha256(raw).hexdigest()
            manifest['requirements'].pop('native_runtime')
            manifest['requirements']['packages']['nexus3d']='0.3.0'
            for item in manifest['files']:
                if item['path']=='model/g1-contract.json':
                    item.update(bytes=len(raw),sha256=hashlib.sha256(raw).hexdigest())
            values['manifest.json']=json.dumps(manifest).encode('utf-8')
            return [(info,values[info.filename]) for info,_ in items]
        old=self.rewrite('wheel-era.zip',previous_release)
        original=old.read_bytes()
        with patch('native_simulation.NativeSimulation',side_effect=AssertionError('Metadata import allocated a simulator')):
            entry=self.registry.import_package(old)
            self.registry.set_enabled(entry['id'],True)
            directory=self.registry.root/entry['id']
            paths=[directory/'manifest.json',directory/'model/g1-contract.json']
            frozen={path:path.read_bytes() for path in paths}
            resolved=self.registry.resolve(entry['id'])
        self.assertEqual(resolved['manifest']['requirements']['packages']['nexus3d'],'0.3.0')
        self.assertEqual({path:path.read_bytes() for path in paths},frozen)
        self.assertEqual(old.read_bytes(),original)

    def test_cancelled_export_never_publishes_a_deployable_zip(self):
        output=self.root/'cancelled-export';output.mkdir();(output/'cancel').touch()
        original=packages._hash(self.source/'model.safetensors')
        with self.assertRaises(InterruptedError):
            packages.export_task_package(dict(checkpoint=str(self.source),output=str(output),id='cancelled',title='Cancelled'))
        self.assertFalse((output/'task-package.zip').exists())
        self.assertFalse((output/'export.json').exists())
        self.assertEqual(packages._hash(self.source/'model.safetensors'),original)

    def test_archive_path_symlink_duplicate_and_size_attacks_rejected(self):
        for index,name in enumerate(('../outside','/absolute','C:/outside','model\\outside','model/CON.txt','model/file.')):
            path=self.rewrite(f'bad-path-{index}.zip',lambda items:[*items,(name,b'x')])
            with self.subTest(name=name),self.assertRaises(ValueError):self.registry.import_package(path)
        duplicate=self.rewrite('duplicate.zip',lambda items:items+[items[0]])
        with self.assertRaisesRegex(ValueError,'Duplicate'):self.registry.import_package(duplicate)
        link=zipfile.ZipInfo('link');link.create_system=3;link.external_attr=(stat.S_IFLNK|0o777)<<16
        symlink=self.rewrite('symlink.zip',lambda items:items+[(link,b'../source')])
        with self.assertRaisesRegex(ValueError,'Linked'):self.registry.import_package(symlink)
        with patch.object(packages,'MAX_TOTAL',8),self.assertRaises(ValueError):self.registry.import_package(self.package)
        self.assertEqual(self.registry.list(),[])
        self.assertFalse((self.root/'outside').exists())

    def test_payload_tamper_fails_before_atomic_publication(self):
        path=self.rewrite('tamper.zip',lambda items:[(i,d[:-1]+bytes([d[-1]^1]) if i.filename=='model/model.safetensors' else d) for i,d in items])
        with self.assertRaisesRegex(ValueError,'SHA-256'):self.registry.import_package(path)
        self.assertEqual(self.registry.list(),[])
        self.assertFalse(list(self.registry.root.glob('.import-*')))

    def test_unknown_runner_and_scene_are_not_accepted(self):
        def change(items):
            for info,data in items:
                if info.filename=='manifest.json':
                    value=json.loads(data);value['runner']='run-python';data=json.dumps(value).encode()
                yield info,data
        with self.assertRaisesRegex(ValueError,'runner'):self.registry.import_package(self.rewrite('unknown.zip',change))
        self.contract['model_sha256']='0'*64;write_json(self.source/'g1-contract.json',self.contract)
        with self.assertRaisesRegex(ValueError,'scene differs|original 29-axis reference'):
            packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/'wrong-scene'),id='wrong-scene',title='Wrong scene'))

    def test_registry_list_does_not_hash_model_but_resolve_does(self):
        entry=self.registry.import_package(self.package);self.registry.set_enabled(entry['id'],True)
        original=packages._hash
        def lightweight(path):
            if path.name=='model.safetensors':raise AssertionError('list must not hash weights')
            return original(path)
        with patch.object(packages,'_hash',side_effect=lightweight):self.assertEqual(len(self.registry.list()),1)
        (Path(entry['checkpoint'])/'model.safetensors').write_bytes(b'corrupted own copy')
        with self.assertRaisesRegex(ValueError,'integrity'):self.registry.resolve(entry['id'])
        self.registry.remove(entry['id'])
        self.assertTrue(self.package.exists());self.assertTrue((self.source/'model.safetensors').exists())

    def test_duplicate_install_and_unowned_files_are_not_overwritten_or_removed(self):
        entry=self.registry.import_package(self.package)
        with self.assertRaisesRegex(ValueError,'already exists'):self.registry.import_package(self.package)
        extra=Path(entry['checkpoint']).parent/'personal-data.txt';extra.write_text('user data')
        with self.assertRaisesRegex(ValueError,'Unowned'):self.registry.remove(entry['id'])
        self.assertEqual(extra.read_text(),'user data')

    def test_invalid_import_quarantine_preserves_files_and_allows_clean_reimport(self):
        entry=self.registry.import_package(self.package)
        directory=self.registry.root/entry['id']
        extra=directory/'personal-data.txt';extra.write_text('preserve me')
        (directory/'module.json').write_text('{broken')
        before={p.relative_to(directory).as_posix():packages._hash(p)
                for p in directory.rglob('*') if p.is_file()}
        listing=self.registry.list()[0]
        self.assertTrue(listing['can_quarantine']);self.assertTrue(listing['error'])
        result=self.registry.quarantine(entry['id'])
        archived=Path(result['directory'])
        self.assertTrue(result['quarantined']);self.assertEqual(self.registry.list(),[])
        self.assertFalse(directory.exists())
        self.assertEqual({p.relative_to(archived).as_posix():packages._hash(p)
                          for p in archived.rglob('*') if p.is_file()},before)
        self.assertTrue(self.package.exists());self.assertTrue((self.source/'model.safetensors').exists())
        self.assertEqual(self.registry.import_package(self.package)['id'],entry['id'])

    def test_quarantine_rejects_valid_import_and_unsafe_paths(self):
        entry=self.registry.import_package(self.package)
        with self.assertRaisesRegex(ValueError,'Valid modules'):
            self.registry.quarantine(entry['id'])
        for value in ('../source','..','/source'):
            with self.assertRaises(ValueError):self.registry.quarantine(value)
        self.assertEqual(len(self.registry.list()),1)

    def test_concurrent_metadata_changes_remain_valid(self):
        self.registry.import_package(self.package)
        def configure(index):
            registry=packages.ModuleRegistry(self.registry.root)
            registry.configure('reach-module',{'timeout_seconds':index+1})
            return registry.list()[0]
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            entries=list(pool.map(configure,range(12)))
        self.assertTrue(all(1<=entry['config']['timeout_seconds']<=12 for entry in entries))
        self.assertEqual(len(self.registry.list()),1)

    def test_side_inference_only_locks_an_unambiguous_frozen_task(self):
        self.assertEqual(packages._task_side({'instruction':'Move the RIGHT gripper.'}),'right')
        self.assertEqual(packages._task_side({'instruction':'使用左臂。'}),'left')
        self.assertIsNone(packages._task_side({'instruction':'Move left and right arms.'}))
        self.assertIsNone(packages._task_side({'instruction':'Move to the bright target.'}))


if __name__=='__main__':unittest.main()
