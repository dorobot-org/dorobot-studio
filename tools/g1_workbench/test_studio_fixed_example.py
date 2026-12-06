"""Scene preparation admission and measured receipts, without GPU or user data."""
import copy
import json
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

from studio_fixed_example import prepare_fixed_example, require_fixed_example, prepare_task_initial_state, _prepare_initial_state
from studio_runtime import Owner, StudioRuntime
from task_workflows import default_workflow


class FixedExamplePreparation(unittest.TestCase):
    def test_hand_authored_preparation_skill_is_rejected_before_scene_reset(self):
        owner = Owner.__new__(Owner)
        owner.role = 'manipulation'
        owner._ensure_scene = Mock(); owner.scene_ref = dict(id='scene',version=1)
        owner.runtime = SimpleNamespace(request=Mock())
        ref = dict(id='prep',version=1)
        instance = dict(meta=dict(reference=ref),enabled=True,definition=ref)
        definition = dict(meta=dict(reference=ref),task=ref)
        task = dict(meta=dict(reference=ref),scene=owner.scene_ref,configuration=dict(native_operation='prepare_fixed_example'))
        resources = dict(skill_instances={'prep@1':instance},skill_definitions={'prep@1':definition},tasks={'prep@1':task})
        owner.loaded_skills = {'prep@1':instance}
        context = dict(resources=resources,request=dict(operation='invoke_skill',skill=ref,scene=owner.scene_ref))
        for operation in ('prepare_fixed_example','prepare_task_initial_state'):
            task['configuration']['native_operation']=operation
            with self.assertRaisesRegex(ValueError, 'cannot be invoked as a skill'):
                owner.execute(context)
        owner.runtime.request.assert_not_called()

    def fixture(self):
        workflow = default_workflow('pick-place-left')
        workflow['collection']['variation'].update(position_jitter_m=0., yaw_jitter_rad=0.)
        task = dict(id='isolated-source', instruction='Pick and place with the left gripper', workflow=workflow)
        manifest = dict(task=copy.deepcopy(task), diagnostic_only=True,
            sampling_scope=dict(kind='single-training-episode-overfit', episode_ids=['retained-source']),
            physics_contract=dict(base_mode='fixed'))
        parameters = dict(fixed_example_mode=True, diagnostic_episode='retained-source')
        pose = np.eye(4)
        pose[:3, 3] = workflow['collection']['variation']['object_positions_m'][0]
        sim = SimpleNamespace(time=0., sequence=0, names=['ready_joint'],
            physics=SimpleNamespace(base_mode='fixed', positions=[.4],
                world_from_objects={workflow['success']['object_id']: pose}))
        runtime = SimpleNamespace(running=False, collection=False, store=SimpleNamespace(active=None),
            modules=SimpleNamespace(active=None), native_motion=None, policy=None,
            studio_evaluator=None, studio_home=None, lease=None, agent=None, sim=sim, studio_outcome=None)
        return runtime, task, manifest, parameters

    def test_explicit_confirmation_episode_and_fixed_domain_required(self):
        _, _, manifest, parameters = self.fixture()
        for changed in ({}, dict(parameters, diagnostic_episode='other')):
            with self.assertRaises(ValueError): require_fixed_example(manifest, changed)
        for field, value in (('position_jitter_m', .001), ('yaw_jitter_rad', .01)):
            changed = copy.deepcopy(manifest)
            changed['task']['workflow']['collection']['variation'][field] = value
            with self.assertRaisesRegex(ValueError, 'zero-jitter'): require_fixed_example(changed, parameters)

    def test_controller_capture_model_and_paused_trial_block_before_reset(self):
        for attribute in ('running', 'collection', 'native_motion', 'policy', 'studio_evaluator', 'studio_home', 'lease', 'agent'):
            runtime, task, manifest, parameters = self.fixture()
            setattr(runtime, attribute, True)
            with patch('grasp_task.setup_episode') as setup:
                with self.assertRaisesRegex(ValueError, 'unload the model'):
                    prepare_fixed_example(runtime, task, manifest, parameters)
                setup.assert_not_called()

    def test_source_physical_change_rejected_before_reset(self):
        runtime, task, manifest, parameters = self.fixture()
        task['workflow']['collection']['seed'] += 1
        with patch('grasp_task.setup_episode') as setup:
            with self.assertRaisesRegex(ValueError, 'physical task differs'):
                prepare_fixed_example(runtime, task, manifest, parameters)
            setup.assert_not_called()

    def test_measured_receipt_is_scene_preparation_and_preserves_source(self):
        runtime, task, manifest, parameters = self.fixture()
        original = copy.deepcopy(manifest)
        with patch('grasp_task.setup_episode', return_value=dict(generation_method='native-contact-episode-setup')) as setup, \
                patch('grasp_task.posture_profile', return_value=dict(ready_arm=dict(ready_joint=.4))):
            receipt = prepare_fixed_example(runtime, task, manifest, parameters)
        setup.assert_called_once_with(runtime.sim, task, seed=task['workflow']['collection']['seed'], index=0, position_index=0)
        self.assertTrue(receipt['prepared']); self.assertTrue(receipt['scene_reset'])
        self.assertFalse(receipt['teacher_executed']); self.assertFalse(receipt['teacher_fallback'])
        self.assertNotIn('success', receipt)
        self.assertEqual(receipt['measurement']['object_position_error_m'], 0.)
        self.assertEqual(receipt['measurement']['maximum_joint_error_rad'], 0.)
        self.assertEqual(manifest, original)

    def test_bad_measured_pose_never_receives_prepared_receipt(self):
        runtime, task, manifest, parameters = self.fixture()
        runtime.studio_outcome = dict(assessment=dict(success=True))
        runtime.sim.physics.positions = [.421]
        with patch('grasp_task.setup_episode', return_value={}), \
                patch('grasp_task.posture_profile', return_value=dict(ready_arm=dict(ready_joint=.4))):
            with self.assertRaisesRegex(ValueError, 'measured initial-pose') as raised:
                prepare_fixed_example(runtime, task, manifest, parameters)
        self.assertIsNone(runtime.studio_outcome)
        self.assertFalse(raised.exception.evidence['prepared'])
        self.assertTrue(raised.exception.evidence['scene_reset'])
        self.assertAlmostEqual(raised.exception.evidence['measurement']['maximum_joint_error_rad'], .021)

    def test_partial_setup_failure_clears_old_assessment_and_reports_unknown_reset(self):
        runtime, task, manifest, parameters = self.fixture()
        runtime.studio_outcome = dict(assessment=dict(success=True))
        with patch('grasp_task.setup_episode', side_effect=RuntimeError('partial setup failed')):
            with self.assertRaisesRegex(RuntimeError, 'partial setup') as raised:
                prepare_fixed_example(runtime, task, manifest, parameters)
        self.assertIsNone(runtime.studio_outcome)
        evidence = raised.exception.evidence
        self.assertTrue(evidence['scene_reset_attempted'])
        self.assertIsNone(evidence['scene_reset'])
        self.assertFalse(evidence['prepared'])

    def test_nonfinite_failed_measurement_still_serializes_as_evidence(self):
        runtime, task, manifest, parameters = self.fixture()
        runtime.sim.physics.positions = [float('nan')]
        with patch('grasp_task.setup_episode', return_value={}), \
                patch('grasp_task.posture_profile', return_value=dict(ready_arm=dict(ready_joint=.4))):
            with self.assertRaisesRegex(ValueError, 'measured initial-pose') as raised:
                prepare_fixed_example(runtime, task, manifest, parameters)
        self.assertIsNone(raised.exception.evidence['measurement']['maximum_joint_error_rad'])
        json.dumps(raised.exception.evidence, allow_nan=False)


class TaskInitialStatePreparation(unittest.TestCase):
    def fixture(self):
        runtime,task,manifest,parameters=FixedExamplePreparation().fixture()
        task.update(robot_contract=dict(profile_id='g1-23dof-rev-1-0-dex1-3cam-candidate-v1'),physics_contract=dict(base_mode='fixed'))
        return runtime,task,manifest,dict(confirmed_task_initial_state=True)

    def test_new_and_legacy_entry_share_actual_measured_helper_without_task_execution(self):
        runtime,task,_,parameters=self.fixture();original=copy.deepcopy(task)
        with patch('grasp_task.setup_episode',return_value=dict(generation_method='native-contact-episode-setup')) as setup, \
                patch('grasp_task.posture_profile',return_value=dict(ready_arm=dict(ready_joint=.4))), \
                patch('studio_fixed_example._prepare_initial_state',wraps=_prepare_initial_state) as common, \
                patch('grasp_task.GraspTeacher') as teacher:
            result=StudioRuntime._command(runtime,'studio/task/prepare_initial_state',dict(task=task,parameters=parameters))
            old_runtime,old_task,manifest,old_parameters=FixedExamplePreparation().fixture()
            legacy=StudioRuntime._command(old_runtime,'studio/task/prepare_fixed_example',dict(task=old_task,manifest=manifest,parameters=old_parameters))
            teacher.assert_not_called()
        self.assertEqual(common.call_count,2)
        self.assertEqual(setup.call_args_list[0].kwargs,dict(seed=task['workflow']['collection']['seed'],index=0,position_index=0))
        self.assertEqual(task,original)
        self.assertTrue(result['prepared']);self.assertIsNone(result['task_success'])
        self.assertFalse(result['teacher_executed']);self.assertFalse(result['teacher_fallback'])
        self.assertEqual(result['preparation'],'task-first-example')
        self.assertIsNone(result['diagnostic_episode'])
        self.assertEqual(result['measurement']['object_position_error_m'],0.)
        self.assertEqual(legacy['diagnostic_episode'],'retained-source')
        self.assertFalse(runtime.running)

    def test_confirmation_domain_and_all_occupants_reject_before_reset(self):
        for mutation in ('confirmation','profile','jitter','running','collection','collection_stopping','policy','agent','lease','observer','replay','studio_evaluator','studio_home','native_motion','store','module','module_future'):
            with self.subTest(mutation=mutation):
                runtime,task,_,parameters=self.fixture()
                if mutation=='confirmation':parameters={}
                elif mutation=='profile':task['robot_contract']['profile_id']='imported:unknown'
                elif mutation=='jitter':task['workflow']['collection']['variation']['position_jitter_m']=.001
                elif mutation=='store':runtime.store.active=True
                elif mutation=='module':runtime.modules.active=True
                elif mutation=='module_future':runtime.modules.future=True
                else:setattr(runtime,mutation,True)
                with patch('grasp_task.setup_episode') as setup:
                    with self.assertRaises(ValueError):prepare_task_initial_state(runtime,task,parameters)
                    setup.assert_not_called()

    def test_failed_reset_and_measured_failure_keep_evidence_and_clear_old_success(self):
        for failure in ('partial','measurement'):
            runtime,task,_,parameters=self.fixture();runtime.studio_outcome=dict(assessment=dict(success=True))
            runtime.sim.physics.positions=[.43]
            with patch('grasp_task.setup_episode',side_effect=RuntimeError('partial reset') if failure=='partial' else None,return_value={}), \
                    patch('grasp_task.posture_profile',return_value=dict(ready_arm=dict(ready_joint=.4))):
                with self.assertRaises((ValueError,RuntimeError)) as raised:prepare_task_initial_state(runtime,task,parameters)
            evidence=raised.exception.evidence
            self.assertIsNone(runtime.studio_outcome);self.assertFalse(evidence['prepared']);self.assertIsNone(evidence['task_success'])
            self.assertTrue(evidence['scene_reset_attempted'])
            if failure=='measurement':self.assertAlmostEqual(evidence['measurement']['maximum_joint_error_rad'],.03)
            else:
                self.assertIsNone(evidence['scene_reset'])
                self.assertAlmostEqual(evidence['measurement']['maximum_joint_error_rad'],.03)

    def test_owner_exact_task_binding_and_unloaded_resources_checked_before_resident_reset(self):
        runtime,native,_,parameters=self.fixture()
        ref=dict(id='task',version=3);scene_ref=dict(id='scene',version=4);device_ref=dict(id='g1',version=2)
        contract=dict(robot_profile='g1-23dof-rev-1-0-dex1-3cam-candidate-v1',base_mode='fixed')
        task=dict(meta=dict(reference=ref),scene=scene_ref,contract=contract,configuration={})
        scene=dict(meta=dict(reference=scene_ref),principal_device=device_ref,contract=contract)
        device=dict(meta=dict(reference=device_ref),contract=contract)
        resources=dict(tasks={'task@3':task},scenes={'scene@4':scene},devices={'g1@2':device})
        owner=Owner.__new__(Owner);owner.role='manipulation';owner.runtime=runtime;owner.scene_ref=scene_ref
        owner.model_ref=None;owner.loaded_skills={};owner._ensure_scene=Mock();owner.bind_task=Mock(return_value=native)
        runtime.request=Mock(return_value=dict(prepared=True,task_success=None))
        context=dict(resources=resources,request=dict(operation='native_operation',task=ref,scene=scene_ref,robot_id='g1',parameters=dict(parameters,operation='prepare_task_initial_state')))
        success,evidence,_=owner.execute(context)
        self.assertIsNone(success);self.assertEqual(evidence['task'],ref);self.assertEqual(evidence['device'],device_ref)
        runtime.request.assert_called_once_with('studio/task/prepare_initial_state',dict(task=native,parameters=context['request']['parameters']))
        for mutation in ('scene','device','loaded_model','loaded_skill'):
            changed=copy.deepcopy(context);owner.model_ref=None;owner.loaded_skills={};runtime.request.reset_mock();owner.bind_task.reset_mock()
            if mutation=='scene':changed['request']['scene']=dict(id='other',version=1)
            elif mutation=='device':changed['request']['robot_id']='other'
            elif mutation=='loaded_model':owner.model_ref=dict(id='model',version=1)
            else:owner.loaded_skills={'loaded':{}}
            with self.assertRaises(ValueError):owner.execute(changed)
            runtime.request.assert_not_called();owner.bind_task.assert_not_called()


if __name__ == '__main__': unittest.main()
