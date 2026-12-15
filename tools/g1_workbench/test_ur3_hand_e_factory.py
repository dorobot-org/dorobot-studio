"""Explicit entry gates with real assets and synthetic native replies; CPU only."""
from copy import deepcopy
from functools import partial
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

from assets import ROOT
from environment_catalog import environment_contract
from nexus_physics import NexusPhysics
from physics_contract import CONTACT_VARIANT, physics_contract
from robot_contracts import freeze_robot_contract, model_for_profile
from robot_profiles import G1_ID, UR3_HAND_E_ID, get_profile, require_capture_scope
from runtime import Runtime
from scene_profiles import DEFAULT_SENSOR_PROFILE
from simulation import Simulation
from task_workflows import default_workflow
from test_ur3_hand_e_adapter import fixture_environment
from test_ur3_hand_e_core import NativeMessages
from ur3_hand_e_adapter import ASSEMBLY_SHA256, MODEL_SHA256
from ur3_hand_e_factory import BoundHandERuntimeModel, model_for_operation
from ur3_hand_e_model import CAMERAS, HandECandidateModel, PROFILE_ID

ASSET = ROOT/'tmp/ur3-hande-product/qualification/a'/ASSEMBLY_SHA256


@unittest.skipUnless((ASSET/'assembly.json').is_file(), 'Explicit read-only 9bfd assets required')
class HandEFactory(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.prepared = HandECandidateModel(ASSET)
        cls.robot = freeze_robot_contract(cls.prepared)

    def setUp(self):
        self.scene, roles = fixture_environment()
        self.operation = dict(schema='dorobot.hand-e-operation.v1', robot_profile_id=PROFILE_ID,
            model_sha256=MODEL_SHA256, assembly_sha256=ASSEMBLY_SHA256,
            environment=deepcopy(self.scene), environment_contract=environment_contract(self.scene),
            physics_contract=physics_contract('fixed', variant=CONTACT_VARIANT),
            home_action=[.1]*12+[.05,.04], action_rates=[.9]*12+[.07,.07], environment_roles=roles)
        self.runtime = object.__new__(Runtime)
        self.runtime.workspace = 'manipulation'

    def model(self, operation=None, scene=None):
        return model_for_operation(self.operation if operation is None else operation,
            prepared_directory=ASSET, environment=self.scene if scene is None else scene)

    def test_explicit_runtime_entry_sends_genuine_bound_native_configuration(self):
        native_factory = Mock()
        def construct(**kwargs):
            native = NativeMessages(kwargs['robot_model'], kwargs['environment'])
            native_factory.return_value = native
            return Simulation(render=False, physics_factory=partial(NexusPhysics,
                backend='webgpu', native_factory=native_factory), **kwargs)
        with patch('runtime.Simulation', side_effect=construct):
            sim = self.runtime.create_scene(self.scene, robot_profile_id=PROFILE_ID,
                operation_contract=self.operation, prepared_directory=ASSET)
        self.addCleanup(sim.close)
        self.assertIsInstance(sim.robot_model, BoundHandERuntimeModel)
        native_factory.assert_called_once_with(variant=CONTACT_VARIANT)
        init = native_factory.return_value.calls[0][1]
        self.assertEqual(init, sim.robot_model.native_config(self.scene,'webgpu',.0025,None).native_init)
        self.assertEqual(init['environment'], self.scene)
        self.assertEqual(init['base_mode'], 'fixed')
        self.assertTrue(init['deterministic'])
        self.assertEqual(len(init['controller']),16)
        self.assertEqual(init['controller'][0]['home'],.1)
        sim.step()
        state, frame = sim.state(), sim.render_snapshot()
        self.assertEqual(len(state['observation']),14)
        self.assertEqual(state['hand_e_measured']['raw_fingers']['left']['positions_m'],[-.000009,.003])
        self.assertAlmostEqual(state['observation'][12],.047009)
        self.assertEqual((state['sequence'],state['sim_time']),(frame.sequence,frame.sim_time))
        for name, link in CAMERAS.items():
            np.testing.assert_array_equal(frame.world_from_optical[name],sim.physics.transforms[link])

    def test_operation_and_returned_contract_are_detached_and_ignore_current_pointer(self):
        with patch('ur3_hand_e_model.CACHE', ROOT/'tmp/ur3-hande-product/normal-entry-01/no-current'):
            model = self.model()
        self.operation['home_action'][0]=2.
        returned=model.operation_contract
        returned['environment']['id']='tampered-scene'
        self.assertEqual(model.home_action[0],.1)
        self.assertEqual(model.operation_contract['environment'],self.scene)
        self.assertEqual(model.sensor_sampling,self.prepared.sensor_sampling)

    def test_missing_explicit_context_never_allocates_a_simulation(self):
        for kwargs in ({}, {'operation_contract':self.operation}, {'prepared_directory':ASSET}):
            with self.subTest(kwargs=list(kwargs)), patch('runtime.Simulation') as allocation:
                with self.assertRaises(ValueError):
                    self.runtime.create_scene(self.scene,robot_profile_id=PROFILE_ID,**kwargs)
                allocation.assert_not_called()

    def test_invalid_operation_or_scene_never_allocates_a_simulation(self):
        mutations = (
            lambda x:x.__setitem__('model_sha256','f'*64),
            lambda x:x.__setitem__('assembly_sha256','f'*64),
            lambda x:x.__setitem__('home_action',[0.]*12),
            lambda x:x.__setitem__('action_rates',[0.]*14),
            lambda x:x['home_action'].__setitem__(0,True),
            lambda x:x['action_rates'].__setitem__(0,float('inf')),
            lambda x:x['physics_contract']['engine'].pop('variant'),
            lambda x:x['environment_roles'].pop('block-under-test'),
            lambda x:x['environment_roles'].__setitem__('block-under-test','left_mount'),
            lambda x:x['environment']['objects'][0]['position'].__setitem__(0,4.),
            lambda x:x.__setitem__('prepared_directory',str(ASSET)),
        )
        for mutate in mutations:
            operation=deepcopy(self.operation);mutate(operation)
            with self.subTest(mutation=mutations.index(mutate)), patch('runtime.Simulation') as allocation:
                with self.assertRaises((ValueError,KeyError)):
                    self.runtime.create_scene(self.scene,robot_profile_id=PROFILE_ID,
                        operation_contract=operation,prepared_directory=ASSET)
                allocation.assert_not_called()
        other=deepcopy(self.scene);other['objects'][0]['position'][0]+=1.
        with patch('runtime.Simulation') as allocation:
            with self.assertRaisesRegex(ValueError,'environment'):
                self.runtime.create_scene(other,robot_profile_id=PROFILE_ID,
                    operation_contract=self.operation,prepared_directory=ASSET)
            allocation.assert_not_called()

    def test_wrong_sensor_profile_or_missing_assets_never_allocates(self):
        for kwargs in ({'observation_profile':'nexus-balanced-v1','prepared_directory':ASSET},
                       {'prepared_directory':ASSET/'absent-isolated-fixture'}):
            with self.subTest(kwargs=kwargs), patch('runtime.Simulation') as allocation:
                with self.assertRaises((ValueError,FileNotFoundError)):
                    self.runtime.create_scene(self.scene,robot_profile_id=PROFILE_ID,
                        operation_contract=self.operation,**kwargs)
                allocation.assert_not_called()

    def test_changed_binding_or_scene_refuses_before_native_allocation(self):
        mutations=(lambda m:setattr(m,'home_action',tuple([.2]*12+[.05,.04])),
            lambda m:setattr(m,'action_rates',tuple([.8]*12+[.07,.07])),
            lambda m:m.environment_roles.__setitem__('bench-top','left_mount'),
            lambda m:m.physics_contract['engine'].__setitem__('variant','default'))
        for mutate in mutations:
            model=self.model();mutate(model);native=Mock()
            with self.subTest(mutation=mutations.index(mutate)),self.assertRaisesRegex(ValueError,'changed'):
                NexusPhysics(robot_model=model,environment=self.scene,deterministic=True,native_factory=native)
            native.assert_not_called()
        model=self.model();scene=deepcopy(self.scene);scene['objects'][0]['position'][0]+=.1;native=Mock()
        with self.assertRaisesRegex(ValueError,'selected operation'):
            NexusPhysics(robot_model=model,environment=scene,deterministic=True,native_factory=native)
        native.assert_not_called()

    def test_non_hand_e_and_non_manipulation_cannot_accept_operation(self):
        for role,robot in (('manipulation',G1_ID),('rl',PROFILE_ID),('showcase',PROFILE_ID)):
            self.runtime.workspace=role
            with self.subTest(role=role),patch('runtime.Simulation') as allocation:
                with self.assertRaises(ValueError):
                    self.runtime.create_scene(self.scene,robot_profile_id=robot,
                        operation_contract=self.operation,prepared_directory=ASSET)
                allocation.assert_not_called()

    def test_existing_robot_factory_route_is_preserved(self):
        with patch('robot_contracts.model_for_profile',return_value=None) as factory,patch('runtime.Simulation') as allocation:
            self.runtime.create_scene(self.scene,robot_profile_id=G1_ID)
        factory.assert_called_once_with(G1_ID)
        allocation.assert_called_once_with(environment=self.scene,robot_model=None)

    def test_unpublished_runtime_stays_closed_while_offline_training_is_available(self):
        self.model()
        with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
            profile=get_profile(PROFILE_ID)
        self.assertFalse(profile['available'])
        self.assertFalse(profile['runtime_ready'])
        self.assertFalse(profile['capture_ready'])
        self.assertTrue(profile['training_ready'])
        self.assertTrue(profile['readiness']['training_adapter'])
        for name in ('assembly_runtime','capture_contract','policy_adapter','automatic_teacher',
                     'learned_policy_success','continuous_pose_domain','hardware_fit'):
            self.assertFalse(profile['readiness'][name],name)
        for require_ready in (False,True):
            with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
                with self.assertRaises((ValueError,FileNotFoundError)):model_for_profile(PROFILE_ID,require_ready=require_ready)

    def test_manual_collection_and_automatic_teacher_have_independent_gates(self):
        task=dict(robot_profile_id=UR3_HAND_E_ID,robot_contract=deepcopy(self.robot),
            instruction='Record a manual demonstration.',workflow=default_workflow('freeform'))
        require_capture_scope(task,environment_contract(self.scene))
        with self.assertRaisesRegex(ValueError,'teacher'):
            require_capture_scope(task,environment_contract(self.scene),automatic=True)
        task['workflow']=default_workflow('pick-place-left')
        with self.assertRaisesRegex(ValueError,'teacher'):
            require_capture_scope(task,environment_contract(self.scene))

    def test_collection_validates_selected_contact_physics_and_refuses_baseline(self):
        task=dict(id='manual-hande',robot_profile_id=PROFILE_ID,robot_contract=deepcopy(self.robot),
            instruction='Record a manual demonstration.',workflow=default_workflow('freeform'),
            environment_contract=environment_contract(self.scene),physics_contract=deepcopy(self.operation['physics_contract']))
        from scene_profiles import observation_contract
        task['observation_profile']=observation_contract(DEFAULT_SENSOR_PROFILE)
        task['operation_contract']=deepcopy(self.operation)
        model=self.model()
        runtime=self.runtime
        runtime.sim=SimpleNamespace(robot_model=model,digest=model.digest,environment_contract=task['environment_contract'],
            state=lambda:dict(physics_contract=deepcopy(self.operation['physics_contract']),observation_profile=task['observation_profile']))
        runtime.store=SimpleNamespace(active=None,task=lambda _:task)
        for field in ('policy','agent','replay','native_motion','observer','lease'):setattr(runtime,field,None)
        runtime.modules=SimpleNamespace(active=None,future=None,operation={})
        runtime._command('collection/start',dict(task_id=task['id']))
        self.assertTrue(runtime.collection)
        runtime.collection=False
        task['physics_contract']=physics_contract()
        with self.assertRaises(ValueError):runtime._command('collection/start',dict(task_id=task['id']))
        self.assertFalse(runtime.collection)


if __name__=='__main__':unittest.main()
