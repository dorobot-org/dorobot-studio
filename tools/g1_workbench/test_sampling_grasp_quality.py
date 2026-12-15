"""Finite CPU regression checks for passive capture and terminal persistence."""
import copy
from concurrent.futures import Future
import json
from pathlib import Path
import unittest
from types import SimpleNamespace
from unittest.mock import Mock,patch

from grasp_task import GraspEvaluator,observation_context,setup_episode
from runtime import Runtime
from test_grasp_task import MeasuredSimulation
from task_workflows import default_workflow
from test_sampling import SamplingTests


class PassiveAndTerminal(unittest.TestCase):
    def setUp(self):
        self.sim=MeasuredSimulation()
        self.task=dict(id='grasp',instruction='Pick up the red block and put it on the blue target.',
            environment_contract=self.sim.environment_contract,workflow=default_workflow('pick-place-left'))

    def runtime(self):
        r=Runtime.__new__(Runtime);r.sim=self.sim;r.task_id='grasp';r.sampling_token=None
        r.preview=SimpleNamespace(epoch=0);r.invalidate_preview=Mock();r.store=SimpleNamespace(task=lambda _:self.task,active=None)
        r.sampling=SimpleNamespace(begin=Mock(return_value=Future()),finish=Mock(return_value=Future()),fail=Mock())
        r._set_sampling_wait=Mock();r.sim.hold=Mock();return r

    def begin(self,r,context=None):
        with patch('sampling.freeze_sample',return_value=object()):r.begin_sampling('manual',context)

    def test_manual_nonzero_start_is_passive_and_timeout_is_relative(self):
        self.sim.measured(20.,[.3,.2,.74],bilateral=True)
        self.sim.command=Mock(side_effect=AssertionError('observer must not command'))
        before=copy.deepcopy(self.sim.reset_calls);context=observation_context(self.sim,self.task)
        e=GraspEvaluator(self.task,context);first=e.update(self.sim)
        self.assertEqual(self.sim.reset_calls,before);self.sim.command.assert_not_called()
        self.assertTrue(first['contact_sample']['solver_sample_valid'])
        self.assertEqual(first['sim_seconds'],0.);self.assertFalse(first['done'])
        self.sim.measured(20.1,[.3,.2,.74]);self.assertFalse(e.update(self.sim)['done'])
        self.sim.measured(35.,[.3,.2,.74]);last=e.update(self.sim)
        self.assertTrue(last['done']);self.assertFalse(last['success']);self.assertEqual(last['sim_seconds'],15.)
    def test_auto_capture_reuses_teacher_evaluator(self):
        context=setup_episode(self.sim,self.task,seed=42);context['generation_method']='native-contact-pose-teacher'
        r=self.runtime();e=GraspEvaluator(self.task,context);r._grasp_teacher=SimpleNamespace(evaluator=e)
        r.agent={'phase':'pick-place'}
        self.begin(r,context)
        self.assertIs(r._sampling_grasp_evaluator,e)

    def test_manual_begin_records_initial_quality_without_moving_robot(self):
        self.sim.measured(25.,[.3,.2,.74]);r=self.runtime();self.begin(r)
        self.assertEqual(r._sampling_grasp_evaluator.started,25.)
        self.assertEqual(r.sampling.begin.call_args.kwargs['collection_context']['initial_sim_time'],25.)
        self.assertEqual(self.sim.task_diagnostics['geometry_quality']['native']['sim_time'],25.)
        self.assertEqual(self.sim.reset_calls,[])

    def test_reset_contact_invalidity_comes_from_native_not_episode_start(self):
        e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
        result=e.update(self.sim,contacts=dict(available=False,sample_valid=False,source='nexus-debug-contact-impulses',
            reason='No solver contact sample exists after initialization/reset until a physics step completes',
            sample_substep_ending_time=None,sim_time=0.,sample_substep_seconds=.0025,normal_contacts=[]))
        self.assertFalse(result['contact_sample']['solver_sample_valid'])
        self.sim.measured(.02,[.3,.2,.74]);result=e.update(self.sim,force_score=True)
        self.assertTrue(result['contact_sample']['solver_sample_valid'])

    def test_unavailable_empty_contacts_at_nonzero_time_are_rejected(self):
        self.sim.measured(20.,[.3,.2,.74]);e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
        with self.assertRaisesRegex(ValueError,'unavailable'):
            e.update(self.sim,contacts=dict(available=False,sample_valid=False,sim_time=20.,sample_substep_seconds=.0025,normal_contacts=[]))
        self.sim.time=0.;e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
        with self.assertRaisesRegex(ValueError,'unavailable'):
            e.update(self.sim,contacts=dict(available=False,sample_valid=False,sim_time=0.,sample_substep_seconds=.0025,normal_contacts=[]))

    def test_reset_exception_requires_every_explicit_native_boundary_field(self):
        reset=dict(available=False,sample_valid=False,source='nexus-debug-contact-impulses',sim_time=0.,
            reason='No solver contact sample exists after initialization/reset until a physics step completes',
            sample_substep_ending_time=None,sample_substep_seconds=.0025,normal_contacts=[])
        for field in ('available','sample_valid','source','sim_time','reason','sample_substep_ending_time','normal_contacts'):
            with self.subTest(field=field):
                broken=copy.deepcopy(reset);del broken[field]
                e=GraspEvaluator(self.task,observation_context(self.sim,self.task))
                with self.assertRaises(ValueError):e.update(self.sim,contacts=broken)

    def test_post_step_observer_failure_stops_capture_but_discard_still_finalizes(self):
        r=self.runtime();self.begin(r);r.agent={'phase':'pick-place'}
        r._sampling_grasp_evaluator.update=Mock(side_effect=ValueError('geometry readback unavailable'))
        self.assertIsNone(r.observe_sampling_grasp());self.assertFalse(r.running)
        self.assertEqual(r.agent['phase'],'failed');r.sampling.fail.assert_called_once()
        with self.assertRaisesRegex(ValueError,'terminal diagnostics'):r.finish_sampling(True,True)
        r.finish_sampling(False,True)
        args=r.sampling.finish.call_args;self.assertEqual(args.args[1:],(False,False))
        terminal=args.kwargs['terminal_assessment']
        self.assertFalse(terminal['assessment']['geometry_quality']['quality_valid'])
        self.assertFalse(terminal['assessment']['geometry_quality']['native']['available'])

    def test_off_grid_violation_is_frozen_before_hold_and_payload_cannot_override(self):
        r=self.runtime();self.begin(r)
        self.sim.measured(8.1,[.3,.2,.74]);r.observe_sampling_grasp()
        self.sim.measured(8.12,[.3,.2,.74]);self.sim.penetration=.00248
        r.sim.hold=Mock(side_effect=lambda:setattr(self.sim,'time',99.))
        r.finish_sampling(True,True,final_reason='Teacher observed collision failure')
        args=r.sampling.finish.call_args;terminal=args.kwargs['terminal_assessment']
        self.assertFalse(args.args[2]);self.assertEqual(terminal['schema'],'dorobot.g1-pick-place-terminal.v1')
        self.assertEqual(terminal['sim_time'],8.12);self.assertEqual(terminal['sequence'],406)
        self.assertTrue(terminal['requested_success']);self.assertEqual(terminal['final_reason'],'Teacher observed collision failure')
        self.assertTrue(terminal['assessment']['geometry_quality']['violation_latched'])
        self.assertEqual(terminal['assessment']['geometry_quality']['native']['sim_time'],8.12)

    def test_terminal_forces_actual_off_grid_score_and_incomplete_is_failure(self):
        r=self.runtime();self.begin(r)
        self.sim.measured(.1,[.3,.2,.74]);r.observe_sampling_grasp()
        self.sim.measured(.12,[.32,.2,.74]);r.finish_sampling(True,True,final_reason='Teacher IK failed')
        args=r.sampling.finish.call_args;t=args.kwargs['terminal_assessment']
        self.assertFalse(args.args[2]);self.assertEqual(t['assessment']['contact_sample']['sim_time'],.12)
        self.assertEqual(t['assessment']['object_position'],[.32,.2,.74]);self.assertEqual(t['final_reason'],'Teacher IK failed')

    def test_other_tasks_keep_legacy_success_without_terminal_keyword(self):
        r=self.runtime();r.sampling_token='legacy';r.finish_sampling(True,True)
        self.assertEqual(r.sampling.finish.call_args.args,('legacy',True,True))
        self.assertEqual(r.sampling.finish.call_args.kwargs,{})

    def test_verified_manual_episode_saves_measured_success_even_payload_false(self):
        r=self.runtime();self.begin(r)
        self.sim.measured(.1,[.3,.2,.78],bilateral=True,open_jaws=False);r.observe_sampling_grasp()
        for tick in range(2,6):
            self.sim.measured(tick*.1,[.3,.16,.74]);r.observe_sampling_grasp()
        r.finish_sampling(True,False)
        args=r.sampling.finish.call_args
        self.assertTrue(args.args[2]);self.assertFalse(args.kwargs['terminal_assessment']['requested_success'])
        self.assertTrue(args.kwargs['terminal_assessment']['assessment']['released'])

    def test_discarded_physical_success_does_not_fill_position_quota(self):
        r=self.runtime();r.sampling_token=None
        r.agent=dict(phase='finishing',workflow=self.task['workflow'],remaining=1,index=0,successes=0,failures=0,
            last_success=True,position_index=0,position_successes=[0]*5)
        r._agent_future=Future();r._agent_future.set_result(dict(status='discarded',success=True));r.agent_step()
        self.assertEqual(r.agent['remaining'],1);self.assertEqual(r.agent['position_successes'],[0]*5)
        self.assertEqual(r.agent['successes'],0);self.assertEqual(r.agent['failures'],1)


class TerminalPersistence(unittest.TestCase):
    def setUp(self):SamplingTests.setUp(self)
    def tearDown(self):SamplingTests.tearDown(self)
    sample=SamplingTests.sample

    def test_writer_and_store_detach_terminal_without_inserting_off_grid_frame(self):
        self.writer.begin(self.sample(),'task','test').result(5)
        self.renderer.release.clear();self.writer.submit(self.sample(1));terminal=dict(schema='dorobot.g1-pick-place-terminal.v1',sim_time=.12,sequence=6,
            assessment={'geometry_quality':{'max_observed_penetration_m':.00248}},final_reason='collision',requested_success=True)
        future=self.writer.finish('a',True,False,terminal_assessment=terminal)
        terminal['assessment']['geometry_quality']['max_observed_penetration_m']=0.
        self.renderer.release.set();saved=future.result(5)
        self.assertEqual(saved['frames'],2);self.assertEqual(saved['terminal_assessment']['sim_time'],.12)
        self.assertEqual(saved['terminal_assessment']['assessment']['geometry_quality']['max_observed_penetration_m'],.00248)
        raw=json.loads((self.root/'episodes'/saved['id']/'episode.json').read_text())
        self.assertFalse(raw['success']);self.assertEqual(raw['terminal_assessment'],saved['terminal_assessment'])
        self.assertFalse((self.root/'episodes'/saved['id']/'000002.json').exists())


if __name__=='__main__':unittest.main()
