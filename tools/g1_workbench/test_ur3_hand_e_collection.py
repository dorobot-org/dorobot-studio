"""Normal business route and offline Hand-E evidence checks; CPU only."""
from copy import deepcopy
from concurrent.futures import Future
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

from data_quality import validate_grasp_geometry,validate_grasp_terminal
from robot_profiles import UR3_HAND_E_ID,require_capture_scope,get_profile
from runtime import Runtime
from task_workflows import (UR3_BLOCK_TEMPLATE,UR3_BLOCK_POSITIONS,default_workflow,
                            normalize_workflow,task_semantics)
from test_ur3_hand_e_grasp import Endpoints,ASSET,HandECandidateModel
import test_ur3_hand_e_ui_route as ui_fixture
from ur3_hand_e_grasp import (HandEBlockEvaluator,HandEBlockTeacher,setup_episode,observation_context,task_contract)


@unittest.skipUnless((ASSET/'assembly.json').is_file(),'Prepared 9bfd assets required')
class HandECollection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):cls.prepared=HandECandidateModel(ASSET)

    def setUp(self):
        self.sim=Endpoints(self.prepared)
        self.task=dict(task_contract(self.sim),instruction='Pick up the wooden cube with the left Hand-E.',
                       workflow=default_workflow(UR3_BLOCK_TEMPLATE))

    def test_typed_template_keeps_discrete_starts_and_cannot_widen_the_domain(self):
        workflow=normalize_workflow(self.task['workflow'],instruction=self.task['instruction'])
        self.assertEqual(workflow,self.task['workflow'])
        self.assertEqual(workflow['collection']['variation']['object_positions_m'],[list(p) for p in UR3_BLOCK_POSITIONS])
        for mutation in ('position','jitter','teacher','threshold','bool'):
            changed=deepcopy(workflow)
            if mutation=='position':changed['collection']['variation']['object_positions_m'][0][0]+=.001
            if mutation=='jitter':changed['collection']['variation']['position_jitter_m']=.0001
            if mutation=='teacher':changed['teacher_id']='g1-teacher'
            if mutation=='threshold':changed['success']['max_penetration_m']=.003
            if mutation=='bool':changed['collection']['variation']['position_jitter_m']=False
            with self.subTest(mutation=mutation),self.assertRaises(ValueError):normalize_workflow(changed)
        self.assertEqual(task_semantics(self.task)['teacher_id'],workflow['teacher_id'])

    def test_only_begin_setup_resets_exact_anchor_and_source_groups_do_not_split_repetitions(self):
        groups=[]
        for index in range(10):
            context=setup_episode(self.sim,self.task,seed=index,index=index)
            np.testing.assert_allclose(np.asarray(context['initial_object_pose'])[:3,3],UR3_BLOCK_POSITIONS[index%5],rtol=0.,atol=1e-12)
            groups.append(context['source_group'])
            teacher=HandEBlockTeacher(self.sim,self.task,context)
            count=len(self.sim.reset_calls)
            teacher.update()
            self.assertEqual(len(self.sim.reset_calls),count)
        self.assertEqual(groups[:5],groups[5:])
        self.assertEqual(len(set(groups)),5)

    def test_offline_validation_uses_ur3_schema_and_measured_final_outcome(self):
        context=setup_episode(self.sim,self.task,seed=42,index=0)
        evaluator=HandEBlockEvaluator(self.sim,self.task,context)
        initial=evaluator.update()
        state=dict(sim_time=self.sim.time,sequence=self.sim.sequence,task_diagnostics=initial)
        validate_grasp_geometry(state,self.task)
        high=np.asarray(context['initial_object_pose'])[:3,3]+[0.,0.,.0825]
        for _ in range(30):
            self.sim.measure(high,bilateral=True,open_jaws=False);evaluator.update()
        for _ in range(26):
            self.sim.measure(context['placement_center']);assessment=evaluator.update()
        self.assertTrue(assessment['success'])
        frame=dict(sim_time=self.sim.time,sequence=self.sim.sequence,task_diagnostics=assessment)
        terminal=dict(schema='dorobot.ur3-hand-e-block-terminal.v1',sim_time=self.sim.time,
            sequence=self.sim.sequence,assessment=assessment,final_reason=assessment['reason'],requested_success=True)
        episode=dict(success=True,terminal_assessment=terminal)
        validate_grasp_terminal(episode,self.task,frame)
        for field,value in [('released',False),('placement_error_xy_m',.011),('lift_evidence',None)]:
            changed=deepcopy(episode);changed['terminal_assessment']['assessment'][field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):validate_grasp_terminal(changed,self.task,frame)
        stale=deepcopy(frame);stale['task_diagnostics']['geometry_quality']['native_samples']['table']['sequence']-=1
        with self.assertRaises(ValueError):validate_grasp_geometry(stale,self.task)

    def test_missing_physical_matrix_keeps_automatic_gate_closed(self):
        task=deepcopy(self.task)
        task['robot_profile_id']=UR3_HAND_E_ID
        require_capture_scope(task,self.sim.environment_contract)
        with patch('ur3_hand_e_teacher_gate.status',return_value=dict(qualified=False,reason='Not physically tested')):
            with self.assertRaisesRegex(ValueError,'five-anchor'):require_capture_scope(task,self.sim.environment_contract,automatic=True)
            self.assertFalse(get_profile(UR3_HAND_E_ID)['readiness']['automatic_teacher'])
        with patch('ur3_hand_e_teacher_gate.status',return_value=dict(qualified=True,positions_tested=5)):
            require_capture_scope(task,self.sim.environment_contract,automatic=True)
        legacy=deepcopy(task);legacy['workflow']=default_workflow('pick-place-left')
        with self.assertRaisesRegex(ValueError,'own fixed-bench'):require_capture_scope(legacy,self.sim.environment_contract,automatic=True)

    def test_runtime_agent_branch_uses_ur3_teacher_and_reuses_its_evaluator(self):
        owner=object.__new__(Runtime);owner.sim=self.sim;owner.task_id=self.task['id']
        owner.agent=dict(phase='new',workflow=self.task['workflow'],seed=42,index=1,hand_e_block=True,
            position_successes=[0]*5,position_quota=1)
        owner.store=SimpleNamespace(task=lambda _:self.task)
        owner.invalidate_preview=Mock();self.sim.apply_action=Mock()
        owner.begin_sampling=Mock(return_value=Future())
        with patch('grasp_task.GraspTeacher',side_effect=AssertionError('UR3 must never construct G1 teacher')):
            owner.agent_step()
        self.assertIsInstance(owner._grasp_teacher,HandEBlockTeacher)
        self.assertEqual(owner.agent['phase'],'pick-place')
        self.assertEqual(owner.agent['position_index'],1)
        self.assertEqual(len(owner.agent['grasp']['action_rates']),14)
        self.assertEqual(owner.begin_sampling.call_args.args[0],'agent/ur3-hand-e-block-contact-v1')
        context=owner.begin_sampling.call_args.kwargs['collection_context']
        self.assertEqual(context['source_group'],'ur3-hande-block-left-anchor-1')
        self.sim.apply_action.assert_called()


@unittest.skipUnless((ui_fixture.CACHE/'current.json').is_file(), 'Optional published Hand-E geometry integration requires explicitly prepared immutable assets; UR3 delivery is deferred')
class HandEUIAutomaticRoute(unittest.TestCase):
    def setUp(self):
        self.fixture=ui_fixture.HandEUIRoute();self.fixture.setUp();self.addCleanup(self.fixture.doCleanups)

    def test_ui_save_and_collect_enters_normal_agent_start_only_after_gate(self):
        owner=self.fixture.runtime();workflow=self.fixture.workflow(owner)
        from capture_results import CaptureResults
        owner.capture_results=CaptureResults(owner.root);owner._capture_operations={}
        task=workflow.command('workflow/task/save',dict(id='automatic',title='UR3 blocks',
            instruction='Pick up the wooden cube with the left Hand-E and place it on the blue marker.',
            workflow=default_workflow(UR3_BLOCK_TEMPLATE)))
        self.assertEqual(self.fixture.store.task('automatic')['workflow']['template_id'],UR3_BLOCK_TEMPLATE)
        self.assertEqual(task['operation_contract'],owner.sim.robot_model.operation_contract)
        with patch('ur3_hand_e_teacher_gate.status',return_value=dict(qualified=False,reason='matrix pending')):
            with self.assertRaisesRegex(ValueError,'five-anchor'):workflow.command('workflow/collect/start',dict(task_id=task['id']))
            self.assertFalse(owner.collection)
        with patch('ur3_hand_e_teacher_gate.status',return_value=dict(qualified=True,positions_tested=5)):
            result=workflow.command('workflow/collect/start',dict(task_id=task['id'],stop_on_failure=True))
        self.assertIn('Agent collection started',result['message'])
        self.assertTrue(owner.agent['hand_e_block']);self.assertTrue(owner.collection)
        self.assertEqual(owner.agent['position_quota'],10)
        self.assertTrue(owner.agent['stop_on_failure'])


if __name__=='__main__':unittest.main()
