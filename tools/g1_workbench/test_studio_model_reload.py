"""Persistent package reload contracts on CPU; no renderer or native session."""
import copy
import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock
import zipfile

import numpy as np
from safetensors.numpy import save_file

from native_ppo_profiles import STAND23,WALK23,binding
from studio_runtime import Owner,ref_key
from task_packages import ModuleRegistry


class ModelReload(unittest.TestCase):
    def setUp(self):
        scratch=Path(__file__).resolve().parents[2]/'tmp/model-reload-fix/fixtures'
        scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)

    def model(self,runner=WALK23):
        profile=binding(runner);contract=profile.core('contract');stack=profile.core('stack')
        checkpoint=self.root/runner/'policy.safetensors';checkpoint.parent.mkdir()
        tensors={}
        for prefix,widths in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
            for i,(a,b) in enumerate(zip(widths,widths[1:])):
                tensors[f'{prefix}.w_{i}']=np.zeros((b,a),np.float32)
                tensors[f'{prefix}.b_{i}']=np.zeros(b,np.float32)
        for prefix,width in [('obs_norm',79),('critic_norm',90)]:
            for field,n in [('count',1),('mean',width),('m2',width)]:
                tensors[prefix+'.'+field]=np.ones(n,np.float32) if field=='count' else np.zeros(n,np.float32)
        tensors['lr']=np.array([.0001],np.float32);tensors['log_std']=np.zeros(12,np.float32)
        tag=(stack.identities()['task_identity'] if runner==STAND23 else
            json.loads((stack.DATA/'profile.json').read_bytes())['checkpoint_tag'])
        save_file(tensors,str(checkpoint),metadata={'dorobot_walk_contract':tag})
        checkpoint.with_suffix('.json').write_text(json.dumps(contract.metadata(checkpoint,seed=42)),encoding='utf-8')
        model=dict(meta=dict(reference=dict(id='persisted-'+runner,version=1),name='CPU '+runner,description=''),path=str(checkpoint))
        return model,tensors,contract,tag

    def owner(self,model,*,load_failure=False,stale=False,import_failure=False):
        root=self.root/'runtime';registry=ModuleRegistry(root/'modules')
        state={};calls=[];counter=0
        def request(operation,arguments):
            nonlocal counter
            calls.append((operation,copy.deepcopy(arguments)))
            if operation=='module/enable':return registry.set_enabled(arguments['id'],arguments['enabled'])
            counter+=1;operation_id='session-op-'+str(counter)
            if stale and operation=='module/load':
                state.update(module_operation=dict(id='previous-session-op',kind='load',phase='completed'),
                    module_session=dict(id=arguments['id'],phase='ready'))
                return dict(operation_id=operation_id)
            op=dict(id=operation_id,kind=operation.split('/')[1],phase='completed')
            try:
                if operation=='module/import':
                    if import_failure:raise ValueError('CPU import rejected')
                    registry.import_package(arguments['path'])
                elif operation=='module/load':
                    if load_failure:raise ValueError('CPU controller admission rejected')
                    entry=registry.resolve(arguments['id'])
                    state['module_session']=dict(id=entry['id'],phase='ready')
                else:raise AssertionError(operation)
            except Exception as error:op.update(phase='failed',error=str(error))
            state['module_operation']=op
            return dict(operation_id=operation_id)
        def wait(condition,**_):
            for _ in range(3):
                value=condition()
                if value is not None and value is not False:return value
            raise TimeoutError('CPU fixture: no matching current operation became ready')
        owner=Owner.__new__(Owner);owner.role='rl';owner.model_ref=None;owner.model=None
        owner._ensure_scene=Mock();owner.emit=Mock();owner.wait=wait
        owner.runtime=SimpleNamespace(root=root,modules=SimpleNamespace(registry=registry),request=request)
        owner.snapshot=lambda:copy.deepcopy(state)
        context=dict(request=dict(operation='load_model',model=model['meta']['reference'],parameters={}),
            resources=dict(models={ref_key(model['meta']['reference']):model}))
        return owner,context,calls,state

    def digest_tree(self,root):
        return {p.relative_to(root).as_posix():hashlib.sha256(p.read_bytes()).hexdigest()
            for p in root.rglob('*') if p.is_file() and p.name!='.registry.lock'}

    def test_restart_reuses_exact_stand_and_walk_package_preserving_configuration(self):
        for runner in (STAND23,WALK23):
            with self.subTest(runner=runner):
                model,_,_,_=self.model(runner)
                owner,context,calls,_=self.owner(model);owner.execute(context)
                # Select the exact module, since both profile cases share this fixture registry.
                module='studio-model-'+hashlib.sha256(ref_key(model['meta']['reference']).encode()).hexdigest()[:20]
                registry=owner.runtime.modules.registry
                registry.configure(module,dict(timeout_seconds=17))
                registry.set_enabled(module,False)
                before=self.digest_tree(registry.root/module)
                original_model=self.digest_tree(Path(model['path']).parent)
                package=self.root/'runtime/model-packages'/module/'task-package.zip';package_hash=hashlib.sha256(package.read_bytes()).hexdigest()
                restarted,context,reload_calls,_=self.owner(model)
                restarted.execute(context)
                self.assertEqual([c[0] for c in reload_calls],['module/enable','module/load'])
                entry=restarted.runtime.modules.registry.resolve(module)
                self.assertEqual(entry['config']['timeout_seconds'],17)
                self.assertTrue(entry['enabled']);self.assertEqual(restarted.model_ref,model['meta']['reference'])
                after=self.digest_tree(registry.root/module)
                self.assertEqual({k:v for k,v in before.items() if k!='module.json'},{k:v for k,v in after.items() if k!='module.json'})
                self.assertEqual(hashlib.sha256(package.read_bytes()).hexdigest(),package_hash)
                self.assertEqual(self.digest_tree(Path(model['path']).parent),original_model)
                self.assertEqual(restarted.emit.call_args.args[1],'model_loaded')

    def test_same_id_changed_weights_or_contract_rejected_without_mutating_registry_or_package(self):
        model,tensors,contract,tag=self.model();owner,context,_,_=self.owner(model);owner.execute(context)
        checkpoint=Path(model['path']);original=checkpoint.read_bytes();metadata=checkpoint.with_suffix('.json').read_bytes()
        for changed in ('weights','contract'):
            with self.subTest(changed=changed):
                checkpoint.write_bytes(original);checkpoint.with_suffix('.json').write_bytes(metadata)
                if changed=='weights':
                    tensors['actor.b_0'][0]=.1;save_file(tensors,str(checkpoint),metadata={'dorobot_walk_contract':tag})
                checkpoint.with_suffix('.json').write_text(json.dumps(contract.metadata(checkpoint,seed=43)),encoding='utf-8')
                before=self.digest_tree(self.root/'runtime')
                restarted,context,calls,_=self.owner(model)
                with self.assertRaisesRegex(ValueError,'differs|different content'):restarted.execute(context)
                self.assertEqual(calls,[]);restarted.emit.assert_not_called();self.assertIsNone(restarted.model_ref)
                self.assertEqual(self.digest_tree(self.root/'runtime'),before)

    def test_valid_registered_same_id_with_different_manifest_is_not_replaced(self):
        model,_,_,_=self.model();owner,context,_,_=self.owner(model);owner.execute(context)
        registry=owner.runtime.modules.registry;module=registry.list()[0]['id']
        manifest_path=registry.root/module/'manifest.json'
        manifest=json.loads(manifest_path.read_bytes());manifest['description']='A different valid deployment contract'
        manifest_path.write_text(json.dumps(manifest),encoding='utf-8')
        install_path=registry.root/module/'module.json';install=json.loads(install_path.read_bytes())
        install['manifest_sha256']=hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        install_path.write_text(json.dumps(install),encoding='utf-8')
        registry._entry(module,verify=True)  # Valid entry, not merely corrupt JSON.
        before=self.digest_tree(self.root/'runtime')
        restarted,context,calls,_=self.owner(model)
        with self.assertRaisesRegex(ValueError,'already exists with different content or contract'):restarted.execute(context)
        self.assertEqual(calls,[]);restarted.emit.assert_not_called();self.assertIsNone(restarted.model_ref)
        self.assertEqual(self.digest_tree(self.root/'runtime'),before)

    def test_corrupt_install_or_cached_package_is_rejected_without_enable_load_or_repair(self):
        model,_,_,_=self.model();owner,context,_,_=self.owner(model);owner.execute(context)
        module=owner.runtime.modules.registry.list()[0]['id']
        for relative in ('modules/'+module+'/module.json','modules/'+module+'/model/policy.safetensors',
                         'model-packages/'+module+'/task-package.zip'):
            with self.subTest(relative=relative):
                path=self.root/'runtime'/relative;original=path.read_bytes();path.write_bytes(b'corrupt CPU fixture')
                before=self.digest_tree(self.root/'runtime')
                restarted,context,calls,_=self.owner(model)
                with self.assertRaises((ValueError,zipfile.BadZipFile)):restarted.execute(context)
                self.assertEqual(calls,[]);restarted.emit.assert_not_called();self.assertIsNone(restarted.model_ref)
                self.assertEqual(self.digest_tree(self.root/'runtime'),before)
                path.write_bytes(original)

    def test_load_failure_or_previous_ready_never_emits_model_loaded(self):
        model,_,_,_=self.model();owner,context,_,_=self.owner(model);owner.execute(context)
        for options,error,message in ((dict(load_failure=True),RuntimeError,'admission rejected'),
                                      (dict(stale=True),TimeoutError,'matching current operation')):
            with self.subTest(options=options):
                restarted,context,_,state=self.owner(model,**options)
                state['module_session']=dict(id=owner.model_ref['id'],phase='ready')
                with self.assertRaisesRegex(error,message):restarted.execute(context)
                restarted.emit.assert_not_called();self.assertIsNone(restarted.model_ref)

    def test_import_failure_cannot_proceed_to_enable_or_load(self):
        model,_,_,_=self.model();owner,context,calls,_=self.owner(model,import_failure=True)
        with self.assertRaisesRegex(RuntimeError,'CPU import rejected'):owner.execute(context)
        self.assertEqual([c[0] for c in calls],['module/import'])
        owner.emit.assert_not_called();self.assertIsNone(owner.model_ref)


if __name__=='__main__':unittest.main()
