"""Observable condition gates never turn a reply or missing evidence into success."""
import unittest
import copy
import json
import threading
from types import SimpleNamespace
from unittest.mock import Mock,patch
from studio_agent import evaluate_rules,validate_rules,orchestration_issues,observe_path,run_sequence,execute_agent_operation
from studio_runtime import Owner


class ObservableRules(unittest.TestCase):
    rule=dict(source='task_observation',path='assessment.success',operator='eq',value=True)

    def test_text_reply_does_not_supply_measured_task_evidence(self):
        self.assertIsNone(evaluate_rules(self.rule,dict(reply='Task completed successfully')))

    def test_missing_observation_remains_unassessed_in_groups(self):
        self.assertIsNone(evaluate_rules(dict(all=[self.rule]),{}))
        self.assertIsNone(evaluate_rules(dict(any=[self.rule]),{}))

    def test_actual_failed_and_successful_assessments_are_distinct(self):
        self.assertFalse(evaluate_rules(self.rule,dict(task_observation=dict(assessment=dict(success=False)))))
        self.assertTrue(evaluate_rules(self.rule,dict(task_observation=dict(assessment=dict(success=True)))))

    def test_llm_cannot_substitute_looser_threshold(self):
        with self.assertRaisesRegex(ValueError,'thresholds'):
            validate_rules(dict(source='task_observation',path='assessment.xy_error',operator='lte',value=99.))

    def test_unknown_observation_is_not_repaired(self):
        self.assertIsNone(observe_path(dict(assessment={}), 'assessment.success'))


class OrchestrationContracts(unittest.TestCase):
    def native_owner(self):
        owner=Owner.__new__(Owner);owner.execution_budget=None
        owner.role='manipulation'
        owner.stop=threading.Event();owner.cancel=threading.Event();owner.scene_ref=dict(id='scene',version=1);owner.model_ref=None;owner.model=None
        owner.runtime=SimpleNamespace(stop=threading.Event(),sim=SimpleNamespace(time=0.),request=Mock(return_value=dict(message='accepted')))
        owner.snapshot=Mock(return_value=dict(native_operation=dict(phase='completed',maximum_joint_error_rad=.001,scene_reset=False)))
        owner.emit=Mock()
        skill_ref=dict(id='skill',version=1);definition_ref=dict(id='definition',version=1);task_ref=dict(id='task',version=1)
        skill=dict(meta=dict(reference=skill_ref),definition=definition_ref,enabled=True,model=None,arguments={})
        owner.loaded_skills={'skill@1':skill}
        resources=dict(skill_instances={'skill@1':skill},skill_definitions={'definition@1':dict(meta=dict(reference=definition_ref),task=task_ref,call_schema=dict(type='object',properties={}))},
            tasks={'task@1':dict(meta=dict(reference=task_ref),scene=owner.scene_ref,configuration=dict(native_operation='home'))})
        return owner,dict(resources=resources,request=dict(operation='invoke_skill',skill=skill_ref,parameters={})),skill_ref

    def test_native_measured_completion_flows_through_skill_and_sequence(self):
        owner,context,skill=self.native_owner()
        success,evidence,_=owner.execute(context)
        self.assertIs(success,True)
        self.assertTrue(evaluate_rules(ObservableRules.rule,dict(task_observation=evidence)))
        success,evidence,_=run_sequence(owner,context,dict(parameters=dict(timeout_sim_s=30),steps=[dict(skill=skill,arguments={},simulation_stub=False)]))
        self.assertIs(success,True)
        self.assertTrue(evidence['steps'][0]['evidence']['assessment']['observed_completion'])

    def test_native_command_ack_remains_unassessed(self):
        owner,context,_=self.native_owner()
        context['request'].update(operation='native_operation',parameters=dict(operation='pause'))
        success,evidence,_=owner.execute(context)
        self.assertIsNone(success)
        self.assertIsNone(evaluate_rules(ObservableRules.rule,dict(task_observation=evidence)))

    def test_new_home_does_not_reuse_previous_published_completion(self):
        owner,context,_=self.native_owner()
        published=dict(phase='completed',sim_time=.3,maximum_joint_error_rad=.001)
        current=dict(phase='running',sim_time=.3)
        def request(operation,payload):
            if operation=='studio/snapshot':
                published.clear();published.update(current)
            return dict(message='accepted')
        owner.runtime.request.side_effect=request
        owner.snapshot.side_effect=lambda:dict(native_operation=dict(published))
        def wait(condition,**kwargs):
            self.assertIsNone(condition(), 'the new dispatch must not consume the prior completion')
            published.update(phase='completed',sim_time=.62,maximum_joint_error_rad=.002)
            return condition()
        owner.wait=wait
        success,evidence,_=owner.execute(context)
        self.assertTrue(success)
        self.assertEqual(evidence['sim_time'],.62)

    def test_native_measured_home_failure_preserves_original_measurements(self):
        owner,context,_=self.native_owner()
        original=dict(phase='failed',message='Robot Home convergence timed out',maximum_joint_error_rad=.02594,
            scene_reset=False,sim_time=30.)
        owner.snapshot.return_value=dict(native_operation=original)
        success,evidence,summary=owner.execute(context)
        self.assertIs(success,False)
        self.assertEqual({key:evidence[key] for key in original},original)
        self.assertEqual(evidence['assessment'],dict(success=False,operation='home',source='measured-native-operation',observed_completion=False))
        self.assertEqual(summary,original['message'])
        self.assertEqual(original['phase'],'failed')

    def test_unknown_native_error_and_unfinished_wait_are_not_measured_failures(self):
        for error in [RuntimeError('engine fault'),TimeoutError('unconfirmed convergence'),InterruptedError('cancelled')]:
            with self.subTest(error=error):
                owner,context,_=self.native_owner();owner.wait=Mock(side_effect=error)
                with self.assertRaises(type(error)) as caught:owner.execute(context)
                self.assertIs(caught.exception,error)
        owner,context,_=self.native_owner()
        owner.snapshot.return_value=dict(native_operation=dict(phase='failed',message='Motion failed'),error='engine fault')
        with self.assertRaisesRegex(RuntimeError,'engine fault'):owner.execute(context)
        context['request'].update(operation='native_operation',parameters=dict(operation='move_end_effector'))
        for message in ['Unknown native exception','Nonfinite measured native-control state; reset required',
                'Motion cancelled; measured joint pose held']:
            with self.subTest(message=message):
                owner.snapshot.return_value=dict(native_operation=dict(phase='failed',message=message))
                with self.assertRaisesRegex(RuntimeError,message):owner.execute(context)

    def test_single_step_past_budget_stops_owner_before_reporting_timeout(self):
        owner=Owner.__new__(Owner);owner.execution_budget=None
        owner.stop=threading.Event();owner.cancel=threading.Event()
        owner.runtime=SimpleNamespace(stop=threading.Event(),sim=SimpleNamespace(time=0.),request=Mock(return_value=dict(stopped=True)))
        reference=dict(id='skill',version=1);definition=dict(id='definition',version=1)
        resources=dict(skill_instances={'skill@1':dict(meta=dict(reference=reference),definition=definition,enabled=True)},
            skill_definitions={'definition@1':dict(meta=dict(reference=definition),call_schema=dict(type='object',properties={}))})
        context=dict(resources=resources,request={})
        def slow_step(request):owner.runtime.sim.time=10.;return True,dict(assessment=dict(success=True)),'Done'
        owner.execute=slow_step
        with self.assertRaisesRegex(TimeoutError,'confirmed stopped'):
            run_sequence(owner,context,dict(parameters=dict(timeout_sim_s=1),steps=[dict(skill=reference,arguments={},simulation_stub=False)]))
        owner.runtime.request.assert_called_once_with('studio/stop',dict(reason='Orchestration simulation budget exhausted'))
        self.assertIsNone(owner.execution_budget)

    def test_unsupported_branches_are_explicit(self):
        issues=orchestration_issues(dict(steps=[],parameters=dict(per_step=[dict(index=0,on_failure='retry')])),{})
        self.assertTrue(any('not implemented' in issue for issue in issues))

    def test_bindings_must_use_completed_earlier_steps(self):
        document=dict(steps=[{},{}],parameters=dict(bindings=[dict(from_step=1,from_path='evidence.object',to_step=0,to_argument='object')]))
        self.assertTrue(any('earlier' in issue for issue in orchestration_issues(document,{})))

    def test_global_cancel_cannot_be_disabled(self):
        self.assertTrue(any('cancellation' in issue for issue in orchestration_issues(dict(steps=[],parameters=dict(cancel_propagates=False)),{})))


class AgentMeasuredFailure(unittest.TestCase):
    def fixture(self):
        owner,context,skill_ref=OrchestrationContracts().native_owner()
        resources=context['resources'];skill=resources['skill_instances']['skill@1']
        skill.update(contract={},device=dict(id='device',version=1))
        resources['skill_definitions']['definition@1'].update(contract={},meta=dict(reference=skill['definition'],name='Home',description='Home'))
        resources['tasks']['task@1'].update(contract={},conditions={})
        resources['scenes']={'scene@1':dict(meta=dict(reference=owner.scene_ref),contract={})}
        resources['devices']={'device@1':dict(meta=dict(reference=skill['device']),contract={})}
        agent_ref=dict(id='agent',version=1)
        resources['agents']={'agent@1':dict(meta=dict(reference=agent_ref),skills=[skill_ref],parameters=dict(rules=ObservableRules.rule),
            endpoint='http://mock.invalid/v1',model='mock')}
        context['request']=dict(operation='run_agent',agent=agent_ref,parameters={})
        owner.check=Mock();owner.execute=Mock(return_value=(False,dict(phase='failed',message='Home timed out',
            maximum_joint_error_rad=.02594,assessment=dict(success=False)),'Home timed out'))
        return owner,context

    def test_agent_execution_delegates_to_octos_without_calling_old_endpoint(self):
        owner,context=self.fixture()
        expected=(False,dict(engine='octos',transport='dora-rs'),'Measured failure')
        with patch('studio_octos.run_octos_agent',return_value=expected) as run,patch('studio_agent.endpoint_reply') as old:
            self.assertEqual(execute_agent_operation(owner,context),expected)
        run.assert_called_once_with(owner,context,context['resources']['agents']['agent@1'])
        old.assert_not_called();owner.execute.assert_not_called()

    def test_octos_adapter_error_is_not_replaced_by_text_or_direct_execution(self):
        owner,context=self.fixture()
        error=RuntimeError('Dora unavailable')
        with patch('studio_octos.run_octos_agent',side_effect=error),patch('studio_agent.endpoint_reply') as old:
            with self.assertRaises(RuntimeError) as caught:execute_agent_operation(owner,context)
        self.assertIs(caught.exception,error);old.assert_not_called();owner.execute.assert_not_called()


if __name__=='__main__':unittest.main()
