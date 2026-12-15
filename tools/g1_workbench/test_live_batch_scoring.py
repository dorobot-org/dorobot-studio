"""Actual live/batch entry points with shared measured CPU trajectory and evaluator."""
import copy
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import numpy as np
from assets import ROOT
from grasp_task import GraspEvaluator, PICK_PLACE_EVALUATION_PROTOCOL
from module_runtime import TaskModules
from physics_contract import physics_contract
from scene_profiles import observation_contract
from task_workflows import default_workflow
from test_grasp_task import MeasuredSimulation
from test_module_control import Session
from vla import rollout


class MeasuredTrajectory(MeasuredSimulation):
    instances=[]
    def __init__(self,**kwargs):
        super().__init__();self.geometry_ticks=[];self.steps=[];self.closed=False;self.fail_geometry=False;self.robot_model=None
        from robot_contracts import legacy_model_identity
        self.digest=legacy_model_identity()[1];self.instances.append(self)
    def reset(self,**kwargs):
        if not kwargs:kwargs=dict(joint_positions=dict(zip(self.names,self.physics.positions)),object_poses={})
        super().reset(**kwargs)
    def observation(self):return np.zeros(16,np.float32)
    def render(self,name=None):return np.zeros((4,4,3),np.uint8)
    def state(self):return dict(physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'),
        environment_contract=self.environment_contract,sim_time=self.time,sequence=self.sequence)
    def apply_action(self,action):pass
    def hold(self):pass
    def step(self,dt=.02):
        t=round(self.time+dt,10);lift=t<=.10000001
        self.measured(t,[.3,.2,.78] if lift else [.3,.16,.74],bilateral=lift,open_jaws=not lift)
        self.steps.append(dt)
    def geometry(self,links,object_id):
        if self.fail_geometry:raise RuntimeError('CPU fixture readback unavailable')
        self.geometry_ticks.append((self.time,self.sequence))
        return super().geometry(links,object_id)
    def close(self):self.closed=True


class TrackedEvaluator(GraspEvaluator):
    instances=[]
    def __init__(self,*args):super().__init__(*args);self.scores=[];self.instances.append(self)
    def update(self,sim,**kwargs):
        previous=self.previous_time;initial=self.last is None
        result=super().update(sim,**kwargs)
        if initial or self.previous_time!=previous:self.scores.append(self.previous_time)
        return result


class Actor:
    config=SimpleNamespace(chunk_size=50,n_action_steps=20)
    def __init__(self):self.calls=0;self.inputs=[]
    def reset(self):pass
    def select_action(self,value):
        import torch
        self.calls+=1;self.inputs.append(set(value));return torch.zeros(16)


class LiveBatchScoring(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/vla-improvement/snapshot-phase-review/live-batch-scoring-candidate/test-runs'
        base.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=base);self.addCleanup(temporary.cleanup);self.root=Path(temporary.name)
        self.patch=patch('grasp_task.GraspEvaluator',TrackedEvaluator);self.patch.start();self.addCleanup(self.patch.stop)
        sim=MeasuredTrajectory();self.task=dict(id='grasp',instruction='Pick up the red block and put it on the blue target.',
            environment_contract=sim.environment_contract,physics_contract=physics_contract(),
            observation_profile=observation_contract('nexus-balanced-v1'),workflow=default_workflow('pick-place-left'))
        self.r=SimpleNamespace(root=self.root,sim=sim,store=SimpleNamespace(active=None),agent=None,replay=None,
            observer=None,policy=None,lease=None,running=False,collection=False)
        self.module=TaskModules(self.r);self.r.modules=self.module;self.addCleanup(self.module.close)
        self.session=Session();self.session.execution={'device':'cpu'}
        self.entry=dict(id='grasp',runner='smolvla',checkpoint='fixture',manifest=dict(task=self.task),
            config=dict(device='cpu',side='left',timeout_seconds=30.))
        with patch('policy_session.validate_contract',return_value=('vla',dict(physics_contract=physics_contract(),observation_profile=self.task['observation_profile']))),patch('module_runtime.PolicySession',return_value=self.session):
            self.module.load(self.entry)
        self.module.poll();self.module.command('module/run',dict(id='grasp'))
    def tick(self):
        m=self.module;m.poll()
        if m.session.pending:m.session.deliver(0.);m.poll()
        if self.r.running and m.can_advance_simulation():self.r.sim.step(m.step_seconds())
    def start_action(self):
        self.module.poll();self.session.deliver(0.);self.module.poll()
        self.assertEqual(self.module.grasp_evaluator.scores,[0.])
    def batch(self):
        output=self.root/'batch';output.mkdir();actor=Actor()
        manifest=dict(task=self.task,physics_contract=physics_contract(),observation_profile=self.task['observation_profile'],environment_contract=self.task['environment_contract'])
        with patch('simulation.Simulation',MeasuredTrajectory):rollout(dict(output=str(output),seed=42,episodes=1),None,actor,lambda x:x,lambda x:x,manifest)
        return json.loads((output/'evaluation.json').read_text()),TrackedEvaluator.instances[-1],MeasuredTrajectory.instances[-1],actor
    def test_actual_batch_and_live_entries_have_same_initial_score_phase_and_outcome(self):
        for _ in range(100):
            self.tick()
            if self.module.phase=='completed':break
        self.assertTrue(self.module.result['success'])
        live=self.module.grasp_evaluator;report,batch,sim,actor=self.batch()
        self.assertTrue(report['results'][0]['success']);self.assertEqual(live.scores,batch.scores)
        self.assertEqual(batch.scores,[0.,.1,.2,.3,.4,.5])
        self.assertEqual(self.r.sim.geometry_ticks,sim.geometry_ticks)
        self.assertEqual(sim.geometry_ticks,[(round(i*.02,10),i) for i in range(26)])
        self.assertEqual(len(sim.steps),25);self.assertTrue(sim.closed)
        self.assertEqual(report['evaluation_protocol'],PICK_PLACE_EVALUATION_PROTOCOL)
        self.assertEqual(self.module.state()['evaluation_protocol'],PICK_PLACE_EVALUATION_PROTOCOL)
        self.assertTrue(all(keys=={'task','observation.state',*[f'observation.images.camera{i}' for i in (1,2,3)]} for keys in actor.inputs))
    def test_wall_terminal_measures_latest_geometry_and_keeps_failure_reason(self):
        self.start_action();self.r.sim.step(.02);self.r.sim.penetration=.003
        self.module.run_started-=31.;self.module.poll()
        result=self.module.result;self.assertFalse(result['success'])
        self.assertIn('penetration',result['reason']);self.assertEqual(result['grasp']['sim_time'],.02)
        self.assertFalse(result['grasp']['geometry_quality']['quality_valid'])
        self.assertEqual(result['grasp']['last_score_sim_time'],.02)
    def test_unload_terminal_writes_latest_geometry_in_audit(self):
        self.start_action();self.r.sim.step(.02);self.r.sim.penetration=.003;directory=self.module.audit
        self.module.command('module/unload',{})
        result=json.loads((directory/'result.json').read_text())['result']
        self.assertFalse(result['success']);self.assertIn('penetration',result['reason'])
        self.assertEqual(result['grasp']['last_score_sim_time'],.02)
        self.assertFalse(result['grasp']['geometry_quality']['quality_valid'])
        self.assertEqual(result['termination'],'unloaded')
    def test_pause_refreshes_geometry_without_score_hold_or_resume_phase_change(self):
        self.start_action();self.r.sim.step(.02);e=self.module.grasp_evaluator
        before=(e.previous_time,e.held_seconds,e.bilateral_lift_seconds)
        self.module.pause()
        self.assertEqual((e.previous_time,e.held_seconds,e.bilateral_lift_seconds),before)
        self.assertEqual(self.module.last_grasp_result['geometry_quality']['native']['sim_time'],.02)
        self.assertEqual(self.module.last_grasp_result['last_score_sim_time'],0.)
        self.assertFalse(self.module.last_grasp_result['score_is_current']);self.assertEqual(self.module.phase,'paused')
        self.module.command('module/run',dict(id='grasp'))
        for _ in range(100):
            self.tick()
            if self.module.phase=='completed':break
        self.assertEqual(e.scores,[0.,.1,.2,.3,.4,.5]);self.assertTrue(self.module.result['success'])
    def test_missing_current_readback_is_explicit_and_never_reuses_safe_quality(self):
        self.start_action();self.r.sim.step(.02);self.r.sim.fail_geometry=True
        e=self.module.grasp_evaluator;self.module.pause()
        self.assertEqual(e.previous_time,0.);self.assertEqual(self.module.phase,'paused')
        self.assertFalse(self.module.last_grasp_result['available'])
        self.assertFalse(self.module.last_grasp_result['geometry_quality']['quality_valid'])
        directory=self.module.audit;self.module.unload()
        result=json.loads((directory/'result.json').read_text())['result']
        self.assertFalse(result['success']);self.assertFalse(result['grasp']['available'])
        self.assertIn('unavailable',result['reason'])
    def test_pause_latches_current_geometry_without_automatic_completion(self):
        self.start_action();self.r.sim.step(.02);self.r.sim.penetration=.003;e=self.module.grasp_evaluator
        self.module.pause()
        self.assertEqual(self.module.phase,'paused');self.assertEqual(e.previous_time,0.)
        self.assertFalse(self.module.last_grasp_result['geometry_quality']['quality_valid'])
        self.module.command('module/run',dict(id='grasp'));self.tick()
        self.assertEqual(self.module.phase,'completed');self.assertFalse(self.module.result['success'])
        self.assertEqual(len(self.r.sim.steps),1)
    def test_failed_policy_cannot_accrue_terminal_hold_on_unload(self):
        while self.r.sim.time<.42-1e-8:self.tick()
        self.assertAlmostEqual(self.module.grasp_evaluator.held_seconds,.2)
        self.module.fail('Invalid model reply');directory=self.module.audit;self.module.unload()
        value=json.loads((directory/'result.json').read_text())
        self.assertEqual(value['phase'],'failed');self.assertIsNone(value['result']['grasp']['success'])
        self.assertEqual(value['result']['grasp']['held_seconds'],0.)
    def test_batch_initial_geometry_failure_never_advances_physics(self):
        class InvalidStart(MeasuredTrajectory):
            def __init__(self,**kwargs):super().__init__(**kwargs);self.penetration=.003
        output=self.root/'invalid-start';output.mkdir();actor=Actor()
        manifest=dict(task=self.task,physics_contract=physics_contract(),observation_profile=self.task['observation_profile'],environment_contract=self.task['environment_contract'])
        with patch('simulation.Simulation',InvalidStart):rollout(dict(output=str(output),seed=42,episodes=1),None,actor,lambda x:x,lambda x:x,manifest)
        report=json.loads((output/'evaluation.json').read_text())['results'][0]
        self.assertFalse(report['success']);self.assertEqual(report['sim_seconds'],0.)
        self.assertEqual(actor.calls,0);self.assertEqual(MeasuredTrajectory.instances[-1].steps,[])


if __name__=='__main__':unittest.main()
