"""Synthetic CPU package/scene gates; no real policy, native step or readiness qualification."""
import copy
import json
from pathlib import Path
import struct
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch,MagicMock
import numpy as np

from assets import ROOT
import test_ur3_hand_e_data as data_fixture
ASSET=data_fixture.ASSET
from robot_contracts import (hand_e_selected_scene,require_hand_e_scene,validate_hand_e_operation)
from ur3_hand_e_core import HandERuntimeModel
from ur3_hand_e_model import PROFILE_ID
from environment_catalog import load_environment,environment_contract
from task_workflows import default_workflow
from policy_session import validate_contract,validate_live_input,PolicySession
from module_runtime import hand_e_prediction_input,TaskModules
import task_packages as packages


@unittest.skipUnless((ASSET/'assembly.json').is_file(),'Explicit read-only 9bfd asset required')
class HandEInferenceGates(unittest.TestCase):
    @classmethod
    def setUpClass(cls):data_fixture.HandEDataFixtures.setUpClass()

    def setUp(self):
        base=ROOT/'tmp/ur3-hande-inference/fixtures';base.mkdir(parents=True,exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.area.cleanup);self.root=Path(self.area.name)
        fixture=data_fixture.HandEDataFixtures('test_fourteen_labels_use_both_fingers_and_native_name_order')
        self.frame=fixture.frame(12);self.prepared=fixture.model
        self.view=HandERuntimeModel(self.prepared,home_action=[0.]*12+[.05,.05],action_rates=[.2]*12+[.02,.02],environment_roles={})
        self.capture_count=0
        def capture():
            self.capture_count+=1
            return copy.deepcopy(self.frame),{n:np.zeros((480,640,3),np.uint8) for n in packages.CAMERAS},{n:np.zeros((480,640),np.float32) for n in packages.CAMERAS}
        self.sim=SimpleNamespace(robot_model=self.view,digest=self.view.digest,environment=load_environment('flat'),
            environment_contract=environment_contract(load_environment('flat')),state=lambda:copy.deepcopy(self.frame),capture=capture,
            reset=lambda:None,time=self.frame['sim_time'],sequence=12,target=None)
        self.scene=hand_e_selected_scene(self.sim)
        self.task=dict(id='hand-e-fixture',title='CPU fixture',instruction='Fixture: observe both arms.',
            robot_profile_id=PROFILE_ID,robot_contract=copy.deepcopy(self.frame['robot_contract']),
            physics_contract=copy.deepcopy(self.frame['physics_contract']),environment_contract=copy.deepcopy(self.frame['environment_contract']),
            observation_profile=copy.deepcopy(self.frame['observation_profile']),workflow=default_workflow('freeform'))
        self.contract=dict(schema=packages.VLA,model_sha256=self.view.digest,robot_profile_id=PROFILE_ID,
            robot_contract=self.task['robot_contract'],action_names=list(self.view.action_names),cameras=packages.CAMERAS,fps=10,
            task=self.task,physics_contract=self.task['physics_contract'],environment_contract=self.task['environment_contract'],
            observation_profile=self.task['observation_profile'],action_label_source='requested_target')
        self.source=self.root/'source';self.source.mkdir()
        (self.source/'g1-contract.json').write_text(json.dumps(self.contract))
        features={'observation.state':{'shape':[14]},**{f'observation.images.camera{i}':{'shape':[3,480,640]} for i in (1,2,3)}}
        (self.source/'config.json').write_text(json.dumps(dict(type='smolvla',input_features=features,output_features={'action':{'shape':[14]}})))
        (self.source/'dataset-stats.json').write_text(json.dumps({k:dict(mean=[0.]*14,std=[1.]*14) for k in ('action','observation.state')}))
        header=json.dumps({'fixture.weight':dict(dtype='F32',shape=[1],data_offsets=[0,4])}).encode();header+=b' '*((-len(header))%8)
        (self.source/'model.safetensors').write_bytes(struct.pack('<Q',len(header))+header+struct.pack('<f',.5))

    def test_pure_package_needs_no_local_asset_factory_and_import_stays_disabled(self):
        with patch('robot_contracts.data_model',side_effect=AssertionError('Local asset lookup')),patch('robot_contracts.model_for_profile',side_effect=AssertionError('Factory lookup')):
            report=packages.export_task_package(dict(checkpoint=str(self.source),output=str(self.root/'export'),id='hande-fixture',title='CPU fixture'))
            registry=packages.ModuleRegistry(self.root/'modules');entry=registry.import_package(report['package'])
            self.assertFalse(entry['enabled'])
            with self.assertRaisesRegex(ValueError,'disabled'):registry.resolve(entry['id'])
            registry.set_enabled(entry['id'],True)
            enabled=registry.resolve(entry['id']);self.assertTrue(enabled['enabled'])
            self.assertEqual(enabled['manifest']['input_schema']['state']['shape'],[14])
            self.assertEqual(enabled['manifest']['output_schema']['shape'],[14])
        self.assertNotIn(str(self.prepared.asset_root),json.dumps(enabled['manifest']))

    def test_operation_is_explicit_portable_and_bound_to_scene(self):
        operation=self.scene['operation_contract']
        self.assertEqual(validate_hand_e_operation(operation,self.frame['robot_contract']),operation)
        for field,value in [('home_action',[0.]*12),('action_rates',[0.]*14),('assembly_sha256','f'*64),('environment_roles',{'unknown':'environment'})]:
            bad=copy.deepcopy(operation);bad[field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):validate_hand_e_operation(bad,self.frame['robot_contract'])
        bad=copy.deepcopy(operation);bad['prepared_path']=str(self.prepared.asset_root)
        with self.assertRaises(ValueError):validate_hand_e_operation(bad,self.frame['robot_contract'])
        with self.assertRaises(ValueError):validate_hand_e_operation(None,self.frame['robot_contract'])

    def test_selected_scene_matches_and_single_field_mismatches_reject(self):
        validate_contract(self.source,self.view.digest,self.task,expected_scene=self.scene)
        for mutate in (lambda x:x['physics_contract']['engine'].pop('variant'),
                lambda x:x['sensor_sampling_contract']['head'].__setitem__('width',320),
                lambda x:x['camera_calibration']['head'].__setitem__('near',.9),
                lambda x:x['operation_contract']['home_action'].__setitem__(0,9.),
                lambda x:x['robot_contract'].__setitem__('model_sha256','f'*64)):
            scene=copy.deepcopy(self.scene);mutate(scene)
            with self.assertRaises(ValueError):validate_contract(self.source,self.view.digest,self.task,expected_scene=scene)
        manifest=copy.deepcopy(self.contract);manifest['operation_contract']=copy.deepcopy(self.scene['operation_contract'])
        scene=copy.deepcopy(self.scene);scene['operation_contract']['action_rates'][0]=.1
        with self.assertRaisesRegex(ValueError,'operation'):require_hand_e_scene(manifest,scene)
        from scene_profiles import observation_contract
        bad=copy.deepcopy(self.contract);bad['observation_profile']=observation_contract('nexus-balanced-v1')
        bad['task']['observation_profile']=bad['observation_profile']
        with self.assertRaisesRegex(ValueError,'RGB-D v2'):packages._validate_contract(bad,'smolvla')
        bad=copy.deepcopy(self.contract);bad['task']['workflow']=default_workflow('pick-place-left')
        with self.assertRaisesRegex(ValueError,'teacher'):packages._validate_contract(bad,'smolvla')

    def test_same_tick_prediction_has_three_rgbd_inputs_and_raw_state(self):
        value=hand_e_prediction_input(self.sim,self.task['instruction'])
        self.assertEqual(self.capture_count,1);self.assertEqual((value['sequence'],value['sim_time']),(self.frame['sequence'],self.frame['sim_time']))
        self.assertEqual(value['camera_names'],list(packages.CAMERAS));self.assertEqual(len(value['state']),14)
        self.assertAlmostEqual(value['state'][-2],.044009)
        validate_live_input(value,self.contract,'vla',expected_scene=self.scene)
        for mutate in (lambda x:x['images'].__setitem__(0,np.zeros((4,4,3),np.uint8)),
                lambda x:x['state'].__setitem__(0,True),lambda x:x['state'].pop(),
                lambda x:x['camera_names'].reverse(),lambda x:x['operation_contract']['action_rates'].__setitem__(0,.1),
                lambda x:x['world_from_optical']['head'][0].__setitem__(0,2.),lambda x:x.__setitem__('instruction','another task'),
                lambda x:x['end_effectors'].pop('right')):
            bad=copy.deepcopy(value);mutate(bad)
            with self.assertRaises(ValueError):validate_live_input(bad,self.contract,'vla',expected_scene=self.scene)

    def test_output_gate_requires_fourteen_finite_numeric_values(self):
        session=object.__new__(PolicySession);session.kind='vla';session.action_dimension=14;session.expected_scene=self.scene
        self.assertEqual(session.decode_action({'action':[0.]*14}),[0.]*14)
        for action in ([0.]*12,[0.]*16,[True]+[0.]*13,['0']*14,[float('nan')]*14):
            with self.subTest(action=action),self.assertRaises(ValueError):session.decode_action({'action':action})

    def test_missing_or_mismatched_task_scene_and_missing_assets_never_spawn(self):
        with patch('policy_session.mp.get_context',side_effect=AssertionError('Worker allocated')):
            with self.assertRaisesRegex(ValueError,'selected scene'):PolicySession(self.source,self.view.digest,'cpu',self.task)
            changed=copy.deepcopy(self.task);changed['instruction']='Different task revision.'
            with self.assertRaisesRegex(ValueError,'different task'):
                PolicySession(self.source,self.view.digest,'cpu',changed,expected_scene=self.scene)
            changed_scene=copy.deepcopy(self.scene);changed_scene['operation_contract']['home_action'][0]=9.
            with self.assertRaises(ValueError):
                PolicySession(self.source,self.view.digest,'cpu',self.task,expected_scene=changed_scene)
            with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
                with self.assertRaisesRegex(ValueError,'published Hand-E simulation assets'):
                    PolicySession(self.source,self.view.digest,'cpu',self.task,expected_scene=self.scene)
        from vla import rollout
        with patch('simulation.Simulation',side_effect=AssertionError('Native scene allocated')):
            with self.assertRaises(ValueError):rollout(dict(output=str(self.root)),None,None,None,None,self.contract)
            with self.assertRaisesRegex(ValueError,'runtime model'):rollout(dict(output=str(self.root),operation_contract=self.scene['operation_contract']),None,None,None,None,self.contract)

    def test_normal_policy_launch_needs_no_special_qualification_context(self):
        from policy_session import worker
        with patch('policy_session.mp.get_context') as spawn,patch('policy_session.threading.Thread'):
            spawn.return_value.Pipe.return_value=(MagicMock(),MagicMock())
            session=PolicySession(self.source,self.view.digest,'cpu',self.task,expected_scene=self.scene)
        call=spawn.return_value.Process.call_args
        self.assertIs(call.kwargs['target'],worker)
        self.assertEqual(len(call.kwargs['args']),6)
        self.assertEqual(call.kwargs['args'][-1],self.scene)
        self.assertEqual(session.action_dimension,14)

    def test_normal_module_load_passes_checked_scene(self):
        runtime=SimpleNamespace(root=self.root,sim=self.sim,collection=False,running=False,lease=None)
        module=object.__new__(TaskModules);module.runtime=runtime;module.active=None;module.check_control_available=lambda:None
        entry=dict(id='fixture',runner='smolvla',checkpoint=str(self.source),config={'device':'cpu','timeout_seconds':5},manifest={'task':self.task})
        with patch('module_runtime.PolicySession',return_value=SimpleNamespace(status='loading')) as session:
            module.load(entry)
        self.assertEqual(session.call_args.kwargs['expected_scene'],self.scene)
        self.assertEqual(module.phase,'loading');self.assertFalse(runtime.running)

    def block_contract(self):
        from ur3_hand_e_release import default_operation
        operation=default_operation()
        task=copy.deepcopy(self.task)
        task.update(instruction='Use the left arm to pick up the wooden block and place it on the marker.',
            environment_contract=operation['environment_contract'],operation_contract=operation,
            workflow=default_workflow('ur3-hande-block-left'))
        contract=copy.deepcopy(self.contract)
        contract.update(task=task,environment_contract=task['environment_contract'],operation_contract=operation)
        return task,contract

    def test_block_policy_contract_accepts_own_evaluator_and_rejects_changed_operation(self):
        task,contract=self.block_contract()
        packages._validate_contract(contract,'smolvla')
        (self.source/'g1-contract.json').write_text(json.dumps(contract))
        validate_contract(self.source,self.view.digest,task)
        for field in ('action_names','model_sha256'):
            bad=copy.deepcopy(contract);bad[field]=[] if field=='action_names' else 'f'*64
            with self.subTest(field=field),self.assertRaises(ValueError):packages._validate_contract(bad,'smolvla')
        bad=copy.deepcopy(contract);bad['task']['operation_contract']=copy.deepcopy(bad['task']['operation_contract'])
        bad['task']['operation_contract']['action_rates'][0]=.1
        with self.assertRaisesRegex(ValueError,'operation'):packages._validate_contract(bad,'smolvla')

    def test_block_module_only_sets_up_endpoint_evaluator_never_teacher_motion(self):
        from ur3_hand_e_factory import model_for_operation
        task,contract=self.block_contract();operation=task['operation_contract']
        self.view=model_for_operation(operation,prepared_directory=ASSET,environment=operation['environment'])
        self.sim.robot_model=self.view;self.sim.environment=operation['environment']
        self.sim.environment_contract=operation['environment_contract']
        self.frame['environment_contract']=operation['environment_contract']
        (self.source/'g1-contract.json').write_text(json.dumps(contract))
        runtime=SimpleNamespace(root=self.root,sim=self.sim,collection=False,running=False,lease=None)
        module=object.__new__(TaskModules);module.runtime=runtime;module.active=None;module.check_control_available=lambda:None
        entry=dict(id='block-fixture',runner='smolvla',checkpoint=str(self.source),config={'device':'cpu','timeout_seconds':5},manifest={'task':task})
        with patch('module_runtime.PolicySession',return_value=SimpleNamespace(status='loading')),\
             patch('ur3_hand_e_grasp.setup_episode',return_value={'unit_test_context':True}) as setup,\
             patch('ur3_hand_e_grasp.HandEBlockEvaluator',return_value=SimpleNamespace()) as evaluator,\
             patch('ur3_hand_e_grasp.HandEBlockTeacher',side_effect=AssertionError('Teacher substituted for policy')),\
             patch('grasp_task.setup_episode',side_effect=AssertionError('G1 episode setup selected')):
            module.load(entry)
        setup.assert_called_once();evaluator.assert_called_once()
        self.assertEqual(module.evaluation_protocol(),'dorobot.ur3-hand-e-block.endpoint-score.v1')

    def test_normal_training_is_portable_and_special_qualification_stays_bounded(self):
        from hand_e_adapters import validate_task,_Qualification,_ISSUER
        from robot_profiles import require_training_profile
        task,_=self.block_contract()
        with patch('ur3_hand_e_release.published_directory',side_effect=AssertionError('Live cache consulted')):
            validate_task(task,prepared_model=self.prepared)
            self.assertTrue(require_training_profile(PROFILE_ID)['readiness']['training_adapter'])
        context=_Qualification(_ISSUER,self.root,task,self.prepared,self.root/'qualification')
        config=dict(kind='vla_train',device='cpu',steps=2,batch_size=1,microbatch_size=1,
            data_root=str(self.root/'workbench-data'),output=str(self.root/'qualification'))
        for field,value in [('steps',3),('device','cuda'),('checkpoint','anything'),('batch_size',2),('output',str(self.root/'other'))]:
            bad=dict(config);bad[field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):context.training(bad,task,self.prepared)
        with self.assertRaises(ValueError):_Qualification(None,self.root,task,self.prepared,self.root/'qualification')
        with self.assertRaises(ValueError):PolicySession(self.source,self.view.digest,'cpu',self.task,
            expected_scene=self.scene,_adapter_qualification=object())

    def test_registered_rgbd_v3_is_distinct_and_new_qualification_rejects_v2(self):
        from scene_profiles import observation_contract
        from hand_e_adapters import qualification_for_bundle
        task,contract=self.block_contract()
        with self.assertRaisesRegex(ValueError,'v3 captures'):
            qualification_for_bundle(self.root,{'task':task},self.prepared,self.root/'qualification')
        for name in ('nexus-balanced-rgbd-v2','nexus-balanced-rgbd-v3'):
            updated=copy.deepcopy(contract)
            updated['observation_profile']=observation_contract(name)
            updated['task']['observation_profile']=observation_contract(name)
            packages._validate_contract(updated,'smolvla')
            (self.source/'g1-contract.json').write_text(json.dumps(updated))
            validate_contract(self.source,self.view.digest,updated['task'])
        updated['observation_profile']['visual_revision']='f'*64
        with self.assertRaises(ValueError):packages._validate_contract(updated,'smolvla')


if __name__=='__main__':unittest.main()
