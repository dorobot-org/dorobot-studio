"""Finite transport/contract tests; no real model, accelerator or HTTP service."""
import json
from pathlib import Path
import tempfile
import queue
import threading
import time
import unittest
import numpy as np
from assets import ROOT
from robot_contracts import legacy_model_identity
MODEL_DIGEST=legacy_model_identity()[1]
from policy_session import PolicySession,validate_contract,validate_live_input
from physics_contract import physics_contract
from scene_profiles import observation_contract
from simulation import ACTION_NAMES,CAMERAS


def delayed_worker(pipe,checkpoint,digest,device,expected_task):
    try:
        pipe.send({'kind':'ready','policy_kind':'vla','execution':{'device':'cpu'}})
        while True:
            message=pipe.recv()
            if message['kind']=='reset':
                pipe.send({'kind':'reset','generation':message['generation']});continue
            value=message['value']
            pipe.send({'kind':'progress','phase':'predicting'})
            time.sleep(.25)
            action=[float(value['sequence'])]*16
            if value.get('bad'):action[0]=float('nan')
            pipe.send({'kind':'action','generation':message['generation'],'sequence':value['sequence'],'action':action})
    except (EOFError,BrokenPipeError):pass
    finally:pipe.close()


def until(session,predicate,seconds=12):
    deadline=time.monotonic()+seconds
    while time.monotonic()<deadline:
        result=session.poll()
        if predicate(result):return result
        time.sleep(.01)
    raise AssertionError(session.state())


class PolicyTransport(unittest.TestCase):
    def test_pause_between_reset_and_dequeue_resets_new_request_first(self):
        session=PolicySession.__new__(PolicySession)
        session._generation=0;session._stop=threading.Event();session._events=queue.SimpleQueue()
        sent=[]
        class Pipe:
            first=True
            def poll(self,timeout):
                if self.first:self.first=False;return True
                return False
            def recv(self):return {'kind':'ready'}
            def send(self,message):
                sent.append(message)
                if message['kind']=='predict':session._stop.set()
            def close(self):pass
        class ResumingQueue:
            def get_nowait(self):
                # Deterministic interleaving: the owner pauses/resumes after
                # transport checks its generation but before dequeue returns.
                session._generation=1
                return {'kind':'predict','generation':1,'value':{'sequence':10}}
        session.pipe=Pipe();session._requests=ResumingQueue()
        session._transport()
        self.assertEqual([(message['kind'],message['generation']) for message in sent],
                         [('reset',0),('reset',1),('predict',1)])

    def session(self):
        return PolicySession('test-only',MODEL_DIGEST,'cpu',_worker_target=delayed_worker)

    def test_pause_discards_late_prediction_and_submission_is_nonblocking(self):
        session=self.session()
        try:
            until(session,lambda _:session.status=='ready')
            payload={'sequence':7,'images':[np.zeros((480,640,3),np.uint8)]*3}
            start=time.monotonic();self.assertTrue(session.submit(payload))
            self.assertLess(time.monotonic()-start,.1)
            self.assertFalse(session.submit({'sequence':8}))
            until(session,lambda _:session.phase=='predicting')
            session.suspend()
            self.assertTrue(session.submit({'sequence':8}))
            action=until(session,lambda result:result is not None)
            self.assertEqual(action,[8.]*16)
            self.assertEqual(session.actions,1)
            self.assertFalse(session.pending)
        finally:session.close()
        self.assertEqual(session.status,'stopped')

    def test_invalid_worker_action_fails_without_reaching_control(self):
        session=self.session()
        try:
            until(session,lambda _:session.status=='ready')
            session.submit({'sequence':1,'bad':True})
            until(session,lambda _:session.status=='failed')
            self.assertEqual(session.actions,0)
            self.assertIsNone(session.poll())
            self.assertIn('invalid action',session.error)
        finally:session.close()


class CheckpointContract(unittest.TestCase):
    def test_live_load_and_inputs_keep_original_and_corrected_profiles_separate(self):
        from vla import validate_checkpoint_task
        scratch=ROOT/'tmp/g1-posture-v3/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            path=Path(directory);contract=path/'g1-contract.json'
            for original,changed in (('nexus-balanced-v1','nexus-balanced-rgbd-v2'),('nexus-balanced-rgbd-v2','nexus-balanced-v1')):
                profile=observation_contract(original)
                task=dict(id='grasp',instruction='Pick and place the block.',physics_contract=physics_contract(),observation_profile=profile)
                manifest=dict(schema='dorobot.g1-smolvla.v1',model_sha256=MODEL_DIGEST,task=task,
                    action_names=ACTION_NAMES,cameras=list(CAMERAS),fps=10,physics_contract=physics_contract(),observation_profile=profile)
                contract.write_text(json.dumps(manifest),encoding='utf-8')
                self.assertEqual(validate_contract(path,MODEL_DIGEST,task)[0],'vla')
                with self.assertRaisesRegex(ValueError,'observation profile'):
                    validate_contract(path,MODEL_DIGEST,dict(task,observation_profile=observation_contract(changed)))
                with self.assertRaisesRegex(ValueError,'observation profile'):
                    validate_live_input(dict(manifest,observation_profile=observation_contract(changed)),manifest,'vla')
                with self.assertRaisesRegex(ValueError,'observation profile'):
                    validate_checkpoint_task(manifest,dict(task,observation_profile=observation_contract(changed)),'vla_test')

    def test_live_load_rejects_posture_mismatch_before_loading_weights(self):
        import copy
        from environment_catalog import load_environment,environment_contract
        from task_workflows import default_workflow
        workflow=default_workflow('pick-place-left');legacy=copy.deepcopy(workflow);legacy.pop('posture_profile')
        environment=environment_contract(load_environment('g1-nearbench-blocks'))
        scratch=ROOT/'tmp/g1-posture-v3/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            path=Path(directory);contract=path/'g1-contract.json'
            for saved,selected in ((legacy,workflow),(workflow,legacy)):
                task=dict(id='grasp',instruction='Pick and place the block.',workflow=saved,environment_contract=environment,
                          physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
                manifest=dict(schema='dorobot.g1-smolvla.v1',model_sha256=MODEL_DIGEST,task=task,
                    action_names=ACTION_NAMES,cameras=list(CAMERAS),fps=10,environment_contract=environment,
                    physics_contract=task['physics_contract'],observation_profile=task['observation_profile'])
                contract.write_text(json.dumps(manifest),encoding='utf-8');before=contract.read_bytes()
                self.assertEqual(validate_contract(path,MODEL_DIGEST,task)[0],'vla')
                with self.assertRaisesRegex(ValueError,'posture/goal/success'):
                    validate_contract(path,MODEL_DIGEST,dict(task,workflow=selected))
                self.assertEqual(contract.read_bytes(),before)
            manifest['task']['workflow']['posture_profile']='unknown-posture'
            contract.write_text(json.dumps(manifest),encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'posture_profile'):validate_contract(path,MODEL_DIGEST)

    def test_environment_changes_reject_before_weights_or_prediction(self):
        from environment_catalog import load_environment,environment_contract
        from vla import validate_checkpoint_task
        room=environment_contract(load_environment())
        flat=environment_contract(load_environment('flat'))
        physics=physics_contract();profile=observation_contract('nexus-balanced-v1')
        task=dict(id='room-task',instruction='Move the left gripper.',environment_contract=room,
                  physics_contract=physics,observation_profile=profile)
        manifest=dict(task=task,environment_contract=room,physics_contract=physics,observation_profile=profile)
        validate_live_input(dict(manifest),manifest,'vla')
        with self.assertRaisesRegex(ValueError,'environment'):
            validate_live_input(dict(manifest,environment_contract=flat),manifest,'vla')
        with self.assertRaisesRegex(ValueError,'environment'):
            validate_checkpoint_task(manifest,dict(task,environment_contract=flat),'vla_train')
        validate_checkpoint_task(manifest,dict(task,id='new-task',environment_contract=flat),'vla_train','weights')
        with self.assertRaisesRegex(ValueError,'environment'):
            validate_checkpoint_task(manifest,dict(task,environment_contract=flat),'vla_test','weights')

    def test_task_camera_and_action_order_are_checked_before_loading(self):
        temporary=ROOT/'tmp/g1-workbench/tests';temporary.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=temporary) as directory:
            path=Path(directory)
            task={'id':'left','instruction':'Move the left gripper to the red target.',
                  'physics_contract':physics_contract(),'observation_profile':observation_contract('nexus-balanced-v1')}
            manifest=dict(schema='dorobot.g1-smolvla.v1',model_sha256=MODEL_DIGEST,task=task,
                          action_names=ACTION_NAMES,cameras=list(CAMERAS),fps=10,
                          physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
            contract=path/'g1-contract.json'
            contract.write_text(json.dumps(manifest),encoding='utf-8')
            self.assertEqual(validate_contract(path,MODEL_DIGEST,task)[0],'vla')
            for source in ('slewed_command','requested_target'):
                contract.write_text(json.dumps(dict(manifest,action_label_source=source)),encoding='utf-8')
                self.assertEqual(validate_contract(path,MODEL_DIGEST,task)[1]['action_label_source'],source)
            contract.write_text(json.dumps(dict(manifest,action_label_source='unknown')),encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'action label semantics'):
                validate_contract(path,MODEL_DIGEST,task)
            contract.write_text(json.dumps(manifest),encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'different task'):
                validate_contract(path,MODEL_DIGEST,dict(task,instruction='Changed instruction'))
            for change in ({'action_names':list(reversed(ACTION_NAMES))},
                           {'cameras':list(reversed(CAMERAS))},{'fps':30}):
                contract.write_text(json.dumps(dict(manifest,**change)),encoding='utf-8')
                with self.assertRaisesRegex(ValueError,'contract mismatch'):
                    validate_contract(path,MODEL_DIGEST,task)
            for change in ({'physics_contract':None},{'observation_profile':None}):
                contract.write_text(json.dumps(dict(manifest,**change)),encoding='utf-8')
                with self.assertRaisesRegex(ValueError,'engine/controller mismatch|observation profile'):
                    validate_contract(path,MODEL_DIGEST,task)

    def test_live_input_cannot_change_engine_or_camera_profile_after_loading(self):
        manifest=dict(physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
        validate_live_input(dict(manifest),manifest,'vla')
        for field in manifest:
            wrong=dict(manifest);wrong.pop(field)
            with self.subTest(field=field),self.assertRaisesRegex(ValueError,'mismatch|observation profile'):
                validate_live_input(wrong,manifest,'vla')


if __name__=='__main__':unittest.main()
