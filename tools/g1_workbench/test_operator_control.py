"""Actual Nexus native lease checks; no renderer, HTTP service or model download."""
from test_support import requires_gpu_test
import json
from pathlib import Path
from types import SimpleNamespace
import threading
import unittest
from unittest.mock import patch
import numpy as np
from runtime import Runtime
from simulation import Simulation
from operator_control import ControlLease,execute_native_request,execute_observation_request


@requires_gpu_test
class NativeLease(unittest.TestCase):
    def setUp(self):
        r=Runtime.__new__(Runtime);r.sim=Simulation(render=False)
        r.modules=SimpleNamespace(active=None,future=None,view=None)
        r.store=SimpleNamespace(active=None)
        for name in ('collection','agent','replay','observer','policy','native_motion','native_result','lease','error'):
            setattr(r,name,None)
        r.running=False;r.control_revision=0
        self.runtime=r;self.control=ControlLease(r)
        self.entry=dict(id='fixture',native_capabilities=['home','pause','move_end_effector'],timeout_seconds=30)
        self.grant=self.control.grant(self.entry,'run-one')

    def tearDown(self):self.runtime.sim.close()

    def request(self,identifier='move-1',side='left'):
        return dict(id='fixture',run_id='run-one',token=self.grant['token'],request_id=identifier,
                    operation='move_end_effector',arguments=dict(side=side,translation=[.01,0,0],rotation=[0,0,0]))

    def advance(self):
        r=self.runtime
        if r.running:
            r.native_step()
            if r.running:r.sim.step(.02)
        self.control.poll()

    def test_actual_centimeter_move_and_duplicate_request_are_idempotent(self):
        for side in ('left','right'):
            request=self.request(side,side)
            initial=np.asarray(self.runtime.sim.pose(side)['position'])
            ack=self.control.command('operator/native',request)
            self.assertEqual(ack['phase'],'running')
            for _ in range(270):
                self.advance();result=self.control.command('operator/native',request)
                if result['phase']!='running':break
            self.assertEqual(result['phase'],'completed',result)
            self.assertEqual(result['acknowledgement']['operation']['phase'],'running')
            self.assertLess(result['result']['position_error_m'],.003)
            self.assertLess(result['result']['orientation_error_rad'],.03)
            expected=initial+np.array([.01,0,0])
            np.testing.assert_allclose(result['result']['target_position'],expected,atol=1e-9)
            before=self.runtime.sim.goal.copy();revision=self.runtime.control_revision
            for _ in range(3):self.assertEqual(self.control.command('operator/native',request),result)
            np.testing.assert_array_equal(before,self.runtime.sim.goal)
            self.assertEqual(revision,self.runtime.control_revision)
            destination=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/external-operator/native-lease'/f'{side}.json'
            destination.parent.mkdir(parents=True,exist_ok=True)
            destination.write_text(json.dumps(result,indent=2),encoding='utf-8')
        # Old completed IDs remain cached after subsequent moves.
        self.assertEqual(self.control.command('operator/native',self.request('left','left'))['phase'],'completed')

    def test_auth_capabilities_and_duplicate_arguments_reject_without_motion(self):
        original=self.runtime.sim.goal.copy()
        for change in ({'token':'wrong'},{'run_id':'another'},{'operation':'resume'}):
            with self.assertRaises(ValueError):self.control.command('operator/native',dict(self.request(),**change))
        np.testing.assert_array_equal(original,self.runtime.sim.goal)
        self.control.command('operator/native',self.request())
        changed=self.request();changed['arguments']['translation']=[.02,0,0]
        with self.assertRaisesRegex(ValueError,'reused'):self.control.command('operator/native',changed)
        with self.assertRaisesRegex(ValueError,'completion'):self.control.command('operator/native',self.request('other'))

    def test_revoke_and_expiry_hold_and_reject_replay(self):
        self.control.command('operator/native',self.request());self.advance()
        self.control.revoke('run-one')
        self.assertFalse(self.runtime.running);self.assertIsNone(self.runtime.native_motion)
        self.assertEqual(self.runtime.native_result['phase'],'cancelled')
        with self.assertRaises(ValueError):self.control.command('operator/native',self.request())
        self.grant=self.control.grant(self.entry,'run-one')
        self.control.command('operator/native',self.request())
        with patch('operator_control.time.monotonic',return_value=self.control.lease['expires']+1):self.control.poll()
        self.assertIsNone(self.control.lease);self.assertIsNone(self.runtime.native_motion)

    def test_worker_waits_measured_completion_and_never_returns_token(self):
        # Synchronous owner dispatcher advances real physics between status polls.
        def dispatch(op,p):
            for _ in range(12):self.advance()
            return self.control.command(op,p)
        self.runtime.request=dispatch
        request={k:v for k,v in self.request().items() if k not in ('id','run_id')}
        result=execute_native_request(self.runtime,self.entry,'run-one',request,threading.Event())
        self.assertEqual(result['phase'],'completed',result)
        self.assertNotIn(self.grant['token'],json.dumps(result))
        cancelled=threading.Event();cancelled.set()
        result=execute_native_request(self.runtime,self.entry,'run-one',request,cancelled)
        self.assertEqual(result['phase'],'cancelled');self.assertIsNone(self.control.lease)

    def observe(self,identifier):
        return dict(id='fixture',run_id='run-one',token=self.grant['token'],request_id=identifier)

    def test_pull_observations_are_current_same_tick_and_bounded_idempotent(self):
        self.control.revoke('run-one');self.entry['input_sources']=[{'kind':'robot_state'}]
        self.grant=self.control.grant(self.entry,'run-one')
        before=self.control.command('operator/observe',self.observe('before'))
        self.assertEqual(before['sequence'],1)
        self.assertEqual(self.control.command('operator/observe',self.observe('before')),before)
        self.assertEqual(self.control.command('operator/observe',self.observe('after'))['phase'],'throttled')
        self.control.command('operator/native',self.request())
        for _ in range(270):
            self.advance()
            if self.runtime.native_motion is None:break
        with patch('operator_control.time.monotonic',return_value=self.control.lease['next_observation']+.01):
            after=self.control.command('operator/observe',self.observe('after'))
        self.assertEqual(after['sequence'],2);self.assertGreater(after['scene_sequence'],before['scene_sequence'])
        self.assertGreater(after['sim_time'],before['sim_time'])
        self.assertNotEqual(after['inputs'][0]['payload']['end_effectors'],before['inputs'][0]['payload']['end_effectors'])
        self.assertEqual(after['inputs'][0]['sequence'],after['scene_sequence'])
        self.assertEqual(after['inputs'][0]['sim_time'],after['sim_time'])
        with self.assertRaisesRegex(ValueError,'Historical'):self.control.command('operator/observe',self.observe('before'))
        with self.assertRaises(ValueError):self.control.command('operator/observe',dict(self.observe('new'),token='wrong'))
        self.control.revoke('run-one')
        with self.assertRaises(ValueError):self.control.command('operator/observe',self.observe('after'))

    def test_observation_only_lease_cannot_move_and_wait_is_cancellable(self):
        self.control.revoke('run-one');self.entry.update(native_capabilities=[],input_sources=[{'kind':'robot_state'}])
        self.grant=self.control.grant(self.entry,'run-one')
        self.assertEqual(self.grant['capabilities'],[])
        with self.assertRaisesRegex(ValueError,'capabilities'):self.control.command('operator/native',self.request())
        self.runtime.request=lambda op,p:self.control.command(op,p)
        self.control.command('operator/observe',self.observe('before'))
        event=threading.Event();event.set()
        result=execute_observation_request(self.runtime,self.entry,'run-one',{'request_id':'after','token':self.grant['token']},event)
        self.assertEqual(result['phase'],'cancelled');self.assertEqual(len(self.control.lease['observation_ids']),1)


if __name__=='__main__':unittest.main()
