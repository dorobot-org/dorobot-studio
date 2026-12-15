"""Task scoring and manual inference smoke use explicit, separate evidence."""
import copy
import json
from pathlib import Path
from types import SimpleNamespace
import tempfile
import unittest
from unittest.mock import patch
import numpy as np
from assets import ROOT
from environment_catalog import normalize_environment_contract
from physics_contract import physics_contract
from scene_profiles import observation_contract
from task_workflows import default_workflow
from vla import rollout,rollout_spec,success_interval,validate_job_parameters


class FakeSimulation:
    instances=[]
    reaches=True
    robot_model=None
    def __init__(self,**kwargs):self.time=0.;self.target=None;self.markers=[];self.closed=False;self.instances.append(self)
    def reset(self):self.time=0.;self.target={'side':'left','position':[9.,9.,9.]}
    def pose(self,side):return dict(position=self.target['position'] if self.reaches and self.target and self.target['position']!=[9.,9.,9.] else [0.,0.,0.])
    def observation(self):return [0.]*16
    def render(self,camera=None):self.markers.append(copy.deepcopy(self.target));return np.zeros((8,8,3),np.uint8)
    def apply_action(self,action):
        if action.shape!=(16,) or not np.isfinite(action).all():raise ValueError('Invalid finite 16D action')
    def step(self,dt):self.time+=dt
    def state(self):return dict(sim_time=self.time,sequence=round(self.time*10),target=self.target)
    def close(self):self.closed=True


class FakePolicy:
    def __init__(self,bad=False):
        self.calls=0;self.bad=bad;self.input_keys=[]
        self.config=SimpleNamespace(chunk_size=10,n_action_steps=2)
    def reset(self):pass
    def select_action(self,value):
        import torch
        self.calls+=1
        self.input_keys.append(set(value))
        return torch.full((16,),float('nan')) if self.bad else torch.zeros(16)


class VLAWorkflows(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/workflow-redesign/vla-research/test-runs';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup);self.root=Path(temporary.name)
        FakeSimulation.instances=[];FakeSimulation.reaches=True

    def manifest(self,template):
        instruction='Move the left gripper' if template=='reach-left' else 'Fold the cloth using both grippers'
        task=dict(id='task',instruction=instruction,workflow=default_workflow(template),environment_contract=normalize_environment_contract(None))
        return dict(task=task,physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'),environment_contract=task['environment_contract'])

    def evaluate(self,manifest,bad=False,**kwargs):
        config=dict(output=str(self.root),episodes=1,seed=12,**kwargs);policy=FakePolicy(bad)
        with patch('simulation.Simulation',FakeSimulation):rollout(config,None,policy,lambda x:x,lambda x:x,manifest)
        self.assertTrue(FakeSimulation.instances[-1].closed)
        return json.loads((self.root/'evaluation.json').read_text()),policy

    def test_manual_bimanual_has_no_marker_or_fabricated_success(self):
        report,policy=self.evaluate(self.manifest('bimanual'),smoke_steps=3)
        self.assertEqual(policy.calls,3);self.assertEqual(report['evaluation_kind'],'inference-smoke')
        self.assertIsNone(report['success_rate']);self.assertIsNone(report['results'][0]['success'])
        self.assertTrue(report['requires_manual_review']);self.assertEqual(report['results'][0]['valid_actions'],3)
        self.assertTrue(all(marker is None for marker in FakeSimulation.instances[-1].markers))

    def test_pick_place_delegates_physical_outcome_and_keeps_privileged_state_out_of_policy(self):
        from environment_catalog import load_environment,environment_contract
        environment=environment_contract(load_environment('g1-nearbench-blocks'))
        calls=[]
        def setup(sim,task,*,seed,index):
            sim.reset();return dict(seed=seed,index=index,private_object_pose=[.3,.2,.74])
        class Evaluator:
            def __init__(self,task,context):self.context=context
            def update(self,sim,*,valid_action,force_score=False):
                calls.append((sim.time,valid_action))
                done=sim.time>=.2-1e-8
                return dict(done=done,success=bool(valid_action) if done else None,
                            distance_m=.002,held_seconds=.3 if done and valid_action else 0.)
        for bad in (False,True):
            calls.clear();manifest=self.manifest('pick-place-left')
            manifest['task'].update(instruction='Pick and place using the left gripper.',environment_contract=environment)
            manifest['environment_contract']=environment
            with patch('grasp_task.setup_episode',setup),patch('grasp_task.GraspEvaluator',Evaluator):
                report,policy=self.evaluate(manifest,bad=bad)
            self.assertEqual(report['evaluation_kind'],'closed-loop-pick-place')
            self.assertEqual(report['successes'],0 if bad else 1)
            self.assertFalse(report['requires_manual_review'])
            self.assertEqual(report['results'][0]['control_source'],'smolvla-policy')
            self.assertEqual(report['results'][0]['rejected_actions'],2 if bad else 0)
            self.assertEqual(len(calls),12)
            for i,(timestamp,valid) in enumerate(calls):
                self.assertAlmostEqual(timestamp,min(i,10)*.02)
                self.assertEqual(valid,i==0 or not bad)
            self.assertTrue(all(keys=={'task','observation.state',*[f'observation.images.camera{i}' for i in (1,2,3)]} for keys in policy.input_keys))

    def test_reach_uses_continuous_hold_and_reports_denominator(self):
        report,policy=self.evaluate(self.manifest('reach-left'))
        self.assertEqual(policy.calls,2);self.assertEqual(report['successes'],1);self.assertEqual(report['scored_episodes'],1)
        self.assertEqual(report['results'][0]['held_seconds'],.2)
        self.assertEqual(report['results'][0]['tolerance_m'],.015)
        self.assertLess(report['success_rate_95_wilson'][0],.21)

    def test_pick_place_collision_terminates_inside_action_interval(self):
        manifest=self.manifest('pick-place-left')
        class Evaluator:
            def __init__(self,*args):pass
            def update(self,sim,**kwargs):
                return dict(done=sim.time>=.04-1e-8,success=False,reason='Penetration',held_seconds=0.,distance_m=.1)
        policy=FakePolicy()
        with patch('simulation.Simulation',FakeSimulation),patch('grasp_task.setup_episode',return_value={}),patch('grasp_task.GraspEvaluator',Evaluator):
            rollout(dict(output=str(self.root),episodes=1,seed=12),None,policy,lambda x:x,lambda x:x,manifest)
        result=json.loads((self.root/'evaluation.json').read_text())['results'][0]
        self.assertFalse(result['success'])
        self.assertAlmostEqual(result['sim_seconds'],.04)
        self.assertEqual(result['steps'],1)
        self.assertEqual(policy.calls,1)

    def test_reach_timeout_cannot_be_counted_as_success(self):
        FakeSimulation.reaches=False;manifest=self.manifest('reach-left');manifest['task']['workflow']['success']['timeout_seconds']=.25
        report,policy=self.evaluate(manifest)
        self.assertEqual(policy.calls,3);self.assertFalse(report['results'][0]['success'])
        self.assertAlmostEqual(report['results'][0]['sim_seconds'],.25)
        self.assertEqual(report['success_rate'],0.)

    def test_nonfinite_actions_are_rejected_and_serialized_without_nan(self):
        report,_=self.evaluate(self.manifest('freeform'),bad=True,smoke_steps=2)
        self.assertEqual(report['results'][0]['rejected_actions'],2);self.assertEqual(report['results'][0]['valid_actions'],0)
        trajectory=json.loads((self.root/'rollout-000.json').read_text())
        self.assertIsNone(trajectory[0]['policy_action']);self.assertFalse(trajectory[0]['valid_policy_action'])
        self.assertIsNone(report['results'][0]['success'])

    def test_legacy_reach_threshold_and_ambiguous_instruction_gate_stay_explicit(self):
        self.assertEqual(rollout_spec(dict(instruction='Move the right hand'))['success']['tolerance_m'],.03)
        with self.assertRaises(ValueError):rollout_spec(dict(instruction='Do a general task'))
        for n in (True,0,1001):
            with self.assertRaises(ValueError):validate_job_parameters(dict(kind='vla_test',smoke_steps=n))
        self.assertIsNone(success_interval(0,0))
        self.assertAlmostEqual(success_interval(0,10)[1],.2775328,places=6)


if __name__=='__main__':unittest.main()
