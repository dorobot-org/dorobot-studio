"""Finite real pipe timing and measured-plant scheduling; no model/GPU/service."""
import copy
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np
from assets import ROOT
from environment_catalog import normalize_environment_contract
from module_runtime import TaskModules
from physics_contract import physics_contract
from policy_session import PolicySession
from runtime import Runtime
from scene_profiles import observation_contract
from task_workflows import default_workflow


def chunk_worker(pipe,checkpoint,digest,device,expected_task):
    """Actual asynchronous protocol with two cached actions per prediction."""
    cache=[];next_action=1
    try:
        pipe.send(dict(kind='ready',policy_kind='vla',execution=dict(device='cpu')))
        while True:
            message=pipe.recv()
            if message['kind']=='reset':
                cache=[];next_action=10*message['generation']+1
                continue
            if not cache:
                pipe.send(dict(kind='progress',phase='predicting'))
                time.sleep(.04)
                cache=[next_action,next_action+1];next_action+=2
            action=cache.pop(0)
            pipe.send(dict(kind='action',action=[float(action)]*16,generation=message['generation'],sequence=message['value']['sequence']))
    except (EOFError,BrokenPipeError):pass
    finally:pipe.close()


class Plant:
    """Integrator with an analytic oracle: x(t+dt)=x(t)+action[0]*dt."""
    from robot_contracts import legacy_model_identity
    digest=legacy_model_identity()[1]
    environment_contract=normalize_environment_contract(None)
    def __init__(self):self.applied=[];self.steps=[];self.reset()
    def reset(self):self.time=0.;self.sequence=0;self.x=0.;self.velocity=0.;self.target=None;self.sensor_reads=[]
    def hold(self):self.velocity=0.
    def observation(self):return np.full(16,self.x,np.float32)
    def pose(self,side):return dict(position=[self.x,0.,0.])
    def state(self):return dict(physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'),environment_contract=self.environment_contract)
    def render(self,name):self.sensor_reads.append((self.time,self.sequence));return np.zeros((3,4,3),np.uint8)
    def apply_action(self,action):self.velocity=float(action[0]);self.applied.append(self.velocity)
    def step(self,dt=.02):self.x+=self.velocity*dt;self.time+=dt;self.sequence+=1;self.steps.append(dt)


class Session:
    status='ready';error=None;execution={'device':'cpu'}
    def __init__(self):self.pending=False;self.actions=0;self.requests=[];self.response=None;self.generation=0;self.closed=False
    def submit(self,value):
        if self.pending:return False
        self.requests.append(copy.deepcopy(value));self.pending=True;return True
    def poll(self):
        response=self.response;self.response=None
        if response is not None:self.pending=False;self.actions+=1
        return response
    def deliver(self,value):self.response=[value]*16
    def suspend(self):self.pending=False;self.response=None;self.generation+=1
    def close(self):self.closed=True;self.status='stopped';self.pending=False


class SmolVLALiveControl(unittest.TestCase):
    def setUp(self):
        # Timing fixtures intentionally use symbolic velocities (1, 2, 11),
        # independent of the G1 joint domain. Hardware projection has its own
        # contract tests and the explicit integration case below.
        self.projection_patch=patch('module_runtime.project_policy_action',side_effect=lambda action,**kwargs:dict(action=list(action),projection=dict(
            raw_action=list(action),bounded_action=list(action),clipped=False,clipped_indices=[],max_abs_delta=0.,max_range_fraction=0.)))
        self.projection_patch.start();self.addCleanup(self.projection_patch.stop)
        base=ROOT/'tmp/vla-improvement/module-tests';base.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=base);self.addCleanup(temporary.cleanup)
        self.runtime=Runtime.__new__(Runtime);r=self.runtime
        r.root=Path(temporary.name);r.sim=Plant();r.store=SimpleNamespace(active=None)
        r.agent=r.replay=r.observer=r.policy=r.lease=r.native_motion=None
        r.running=False;r.collection=False;r.sampling_token=None;r.error=None
        r.invalidate_preview=lambda:None
        self.modules=TaskModules(r);r.modules=self.modules
        self.addCleanup(self.modules.close)

    def prepare(self,timeout=.4,hold=.2,manual=False,session=None):
        workflow=default_workflow('freeform' if manual else 'reach-left')
        workflow['success']['timeout_seconds']=timeout
        if not manual:workflow['success'].update(tolerance_m=.001,hold_seconds=hold)
        task=dict(id='timing',instruction='Move the left gripper to the target.',workflow=workflow)
        module=self.modules
        module.active=dict(id='timing',runner='smolvla',config=dict(device='cpu',side='left',timeout_seconds=30.),manifest=dict(task=task))
        module.workflow=workflow;module.session=session or Session();module.started=time.monotonic()
        module.phase='ready';module.simulation_start=0.;module.target_selection=dict(method='frozen-variation-center')
        self.runtime.sim.target=dict(side='left',position=[.2,0.,0.])
        return module

    def tick(self):
        module=self.modules;r=self.runtime
        module.poll()
        if r.running and r.can_advance_simulation():r.sim.step(module.step_seconds())

    def wait_for(self,predicate,seconds=5):
        deadline=time.monotonic()+seconds
        while time.monotonic()<deadline:
            self.tick()
            if predicate():return
            time.sleep(.001)
        self.fail(str(self.modules.state()))

    def test_pending_prediction_freezes_physics_without_blocking_owner_polling(self):
        module=self.prepare();module.command('module/run',dict(id='timing'))
        for _ in range(100):self.tick()
        self.assertTrue(module.session.pending);self.assertEqual(len(module.session.requests),1)
        self.assertEqual(self.runtime.sim.time,0.);self.assertEqual(self.runtime.sim.sequence,0)
        self.assertEqual(self.runtime.sim.applied,[])
        metadata=module.state();self.assertEqual(metadata['simulation_seconds'],0.)
        self.assertTrue(metadata['inference_pending']);self.assertEqual(metadata['control_period_seconds'],.1)
        self.assertNotIn('target',module.session.requests[0])

    def test_real_async_cached_chunk_actions_match_fixed_10hz_analytic_oracle(self):
        session=PolicySession('fixture','scene','cpu',_worker_target=chunk_worker)
        module=self.prepare(session=session);module.phase='loading'
        self.wait_for(lambda:module.phase=='ready')
        module.command('module/run',dict(id='timing'))
        self.wait_for(lambda:module.phase=='completed')
        sim=self.runtime.sim;oracle=Plant()
        for action in (1.,2.,3.,4.):oracle.apply_action([action]*16);oracle.step(.1)
        self.assertEqual(sim.applied,[1.,2.,3.,4.])
        self.assertEqual(len(sim.steps),20)
        np.testing.assert_allclose(sim.steps,.02,rtol=0,atol=1e-14)
        self.assertAlmostEqual(sim.x,oracle.x,places=12)
        self.assertAlmostEqual(sim.time,.4,places=12)
        np.testing.assert_allclose([row[0] for row in sim.sensor_reads[::3]],[0.,.1,.2,.3],rtol=0,atol=1e-12)
        self.assertEqual([row[1] for row in sim.sensor_reads[::3]],[0,5,10,15])
        self.assertFalse(module.result['success']);self.assertFalse(self.runtime.running)
        self.assertIn('simulation budget',module.result['reason'])

    def test_next_observation_waits_for_all_five_physics_steps(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        module.session.deliver(1.)
        for _ in range(5):self.tick()
        self.assertEqual(len(module.session.requests),1)
        self.assertAlmostEqual(self.runtime.sim.time,.1)
        self.tick()
        self.assertEqual([r['sequence'] for r in module.session.requests],[0,5])
        self.assertAlmostEqual(module.session.requests[1]['state'][0],.1,places=6)
        for _ in range(10):self.tick()
        self.assertAlmostEqual(self.runtime.sim.time,.1)

    def test_pause_with_real_pending_reply_discards_old_generation_and_cached_chunk(self):
        session=PolicySession('fixture','scene','cpu',_worker_target=chunk_worker)
        module=self.prepare(session=session);module.phase='loading'
        self.wait_for(lambda:module.phase=='ready')
        module.command('module/run',dict(id='timing'))
        self.wait_for(lambda:session.phase=='predicting')
        module.pause()
        deadline=time.monotonic()+.08
        while time.monotonic()<deadline:self.tick();time.sleep(.001)
        self.assertEqual(self.runtime.sim.applied,[]);self.assertEqual(self.runtime.sim.time,0.)
        self.assertIsNone(module.control_end);self.assertIsNone(module.request_state)
        module.command('module/run',dict(id='timing'))
        self.wait_for(lambda:bool(self.runtime.sim.applied))
        self.assertEqual(self.runtime.sim.applied,[11.])

    def test_pause_mid_interval_requires_new_observation_before_any_further_step(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        module.session.deliver(1.)
        self.tick();self.tick()
        self.assertAlmostEqual(self.runtime.sim.time,.04)
        module.pause()
        for _ in range(10):self.tick()
        self.assertAlmostEqual(self.runtime.sim.time,.04)
        module.command('module/run',dict(id='timing'));self.tick()
        self.assertAlmostEqual(self.runtime.sim.time,.04)
        self.assertEqual(module.session.requests[-1]['sequence'],2)
        module.session.deliver(2.)
        for _ in range(5):self.tick()
        self.assertAlmostEqual(self.runtime.sim.time,.14)
        self.assertEqual(self.runtime.sim.applied,[1.,2.])

    def test_home_unloads_clock_and_pending_policy_before_reset(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        session=module.session
        self.runtime._command('home',{})
        self.assertTrue(session.closed);self.assertFalse(self.runtime.running)
        self.assertIsNone(module.active);self.assertIsNone(module.control_end)
        self.assertEqual(self.runtime.sim.time,0.)
        for _ in range(10):self.tick()
        self.assertEqual(self.runtime.sim.applied,[])

    def test_reach_requires_hold_and_resets_hold_when_outside_tolerance(self):
        module=self.prepare(timeout=1.,hold=.2);module.command('module/run',dict(id='timing'))
        self.runtime.sim.target['position']=[0.,0.,0.]
        self.tick()
        for index,x in enumerate((0.,.01,0.,0.)):
            module.session.deliver(0.)
            for _ in range(5):self.tick()
            self.runtime.sim.x=x
            self.tick()
            if index<3:self.assertEqual(module.phase,'running')
        self.assertEqual(module.phase,'completed');self.assertTrue(module.result['success'])
        self.assertAlmostEqual(module.result['held_seconds'],.2)
        self.assertIn('condition satisfied',module.result['reason'])

    def test_partial_final_interval_stops_exactly_at_frozen_simulation_timeout(self):
        module=self.prepare(timeout=.25,hold=0.);module.command('module/run',dict(id='timing'));self.tick()
        for _ in range(3):
            module.session.deliver(0.)
            while self.runtime.running and (module.session.response is not None or module.can_advance_simulation()):self.tick()
            self.tick()
        self.assertEqual(module.phase,'completed');self.assertFalse(module.result['success'])
        self.assertAlmostEqual(self.runtime.sim.time,.25,places=12)
        self.assertAlmostEqual(self.runtime.sim.steps[-1],.01,places=12)

    def test_wall_watchdog_terminates_pending_inference_as_failure_at_zero_sim_time(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        module.run_started-=31.;self.tick()
        self.assertEqual(module.phase,'completed');self.assertFalse(module.result['success'])
        self.assertEqual(module.result['simulation_seconds'],0.)
        self.assertIn('wall budget',module.result['reason']);self.assertFalse(self.runtime.running)

    def test_unexpected_physics_advance_rejects_prediction_before_applying_it(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        self.runtime.sim.step(.02);module.session.deliver(1.);self.tick()
        self.assertEqual(module.phase,'failed');self.assertEqual(self.runtime.sim.applied,[])
        self.assertIn('frozen observation',module.error)

    def test_pick_place_stops_on_geometry_failure_before_action_boundary(self):
        module=self.prepare();module.workflow['success']['kind']='pick-place'
        calls=[]
        def score(sim,*,valid_action,force_score=False):
            calls.append((sim.time,valid_action))
            return dict(done=sim.time>=.02,success=False,reason='Object dropped',held_seconds=0.,distance_m=.2)
        module.grasp_evaluator=SimpleNamespace(update=score,observe_geometry=lambda sim:copy.deepcopy(module.last_grasp_result))
        module.command('module/run',dict(id='timing'));self.tick()
        module.session.response=[0.]*16
        # Session is synchronous only in this fixture; use a direct accepted
        # answer after the real request was submitted by the production loop.
        module._poll_smolvla([0.]*16)
        self.assertEqual(calls,[(0.,True)])
        self.runtime.sim.step(module.step_seconds())
        module._poll_smolvla(None)
        self.assertEqual(calls,[(0.,True),(.02,True),(.02,True)])
        self.assertEqual(module.phase,'completed')
        self.assertFalse(module.result['success'])
        self.assertFalse(module.result['requires_manual_review'])
        self.assertEqual(module.result['grasp']['reason'],'Object dropped')

    def test_actual_joint_projection_is_executed_and_reported_without_rewriting_raw_action(self):
        from policy_actions import project_policy_action
        from nexus_model import joint_limits
        raw=[3.1]+[0.]*15
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        with patch('module_runtime.project_policy_action',side_effect=project_policy_action):
            module._poll_smolvla(raw)
        upper=joint_limits()['left_shoulder_pitch_joint'][1]
        self.assertEqual(self.runtime.sim.applied,[upper])
        self.assertEqual(module.result['raw_action'],raw)
        self.assertEqual(module.result['action'][0],upper)
        self.assertEqual(module.projected_actions,1)
        module._finish_smolvla('Test stop',False)
        self.assertEqual(module.result['action_projection_summary']['projected_fraction'],1.)

    def test_manual_task_completion_has_no_automatic_success(self):
        module=self.prepare(timeout=.2,manual=True);module.command('module/run',dict(id='timing'));self.tick()
        for _ in range(2):
            module.session.deliver(0.)
            for _ in range(5):self.tick()
            self.tick()
        self.assertEqual(module.phase,'completed');self.assertIsNone(module.result['success'])
        self.assertTrue(module.result['requires_manual_review'])

    def test_loading_uses_frozen_variation_center_instead_of_old_hardcoded_goal(self):
        module=self.modules;workflow=default_workflow('reach-right')
        workflow['collection']['variation']=dict(target_offset_min_m=[.03,-.02,.07],target_offset_max_m=[.07,.04,.09])
        profile=observation_contract('nexus-balanced-v1')
        task=dict(id='right',instruction='Move the right gripper to the target.',workflow=workflow,
            environment_contract=self.runtime.sim.environment_contract,physics_contract=physics_contract(),observation_profile=profile)
        entry=dict(id='right',runner='smolvla',checkpoint='fixture',manifest=dict(task=task),config=dict(device='cpu',side='right',timeout_seconds=30.))
        contract=dict(physics_contract=physics_contract(),observation_profile=profile)
        with patch('policy_session.validate_contract',return_value=('vla',contract)),patch('module_runtime.PolicySession',return_value=Session()):
            module.load(entry)
        np.testing.assert_allclose(self.runtime.sim.target['position'],[.05,.01,.08],rtol=0,atol=1e-12)
        self.assertEqual(self.runtime.sim.target['side'],'right')
        self.assertEqual(module.state()['target_selection']['method'],'frozen-variation-center')

    def test_non_vla_and_old_runtime_test_stubs_keep_normal_admission(self):
        module=self.modules;module.active=dict(runner='g1-locomotion')
        self.assertTrue(module.can_advance_simulation());self.assertEqual(module.step_seconds(),.02)
        module.active=None
        self.runtime.modules=SimpleNamespace(active=None)
        self.assertTrue(self.runtime.can_advance_simulation())

    def test_invalid_workflow_timeout_allocates_no_policy_and_does_not_reset_simulation(self):
        workflow=default_workflow('reach-left');workflow['success']['timeout_seconds']=.251
        profile=observation_contract('nexus-balanced-v1')
        task=dict(id='invalid',instruction='Move the left gripper to the target.',workflow=workflow,
            environment_contract=self.runtime.sim.environment_contract)
        entry=dict(id='invalid',runner='smolvla',checkpoint='fixture',manifest=dict(task=task),
            config=dict(device='cpu',side='left',timeout_seconds=30.))
        contract=dict(physics_contract=physics_contract(),observation_profile=profile)
        self.runtime.sim.step(.02)
        with patch('policy_session.validate_contract',return_value=('vla',contract)),patch('module_runtime.PolicySession') as allocation:
            with self.assertRaisesRegex(ValueError,'physics timestep'):self.modules.load(entry)
        allocation.assert_not_called();self.assertEqual(self.runtime.sim.time,.02)
        self.assertIsNone(self.modules.active)

    def test_status_is_metadata_only_even_while_inference_is_pending(self):
        module=self.prepare();module.command('module/run',dict(id='timing'));self.tick()
        def forbidden(*args,**kwargs):raise AssertionError('State publication must not render or read back the GPU')
        with patch.object(self.runtime.sim,'render',forbidden),patch.object(self.runtime.sim,'state',forbidden),patch.object(self.runtime.sim,'pose',forbidden):
            value=module.state()
        self.assertEqual(value['simulation_seconds'],0.)
        self.assertTrue(value['inference_pending'])


if __name__=='__main__':unittest.main()
