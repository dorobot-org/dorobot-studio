"""Actual Store persistence with event-controlled render fixtures; no GPU or service."""
import copy
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from concurrent.futures import Future
from types import SimpleNamespace
import numpy as np
from assets import ROOT
from robot_contracts import legacy_model_identity
MODEL_DIGEST=legacy_model_identity()[1]
from dataset import Store
from physics_contract import physics_contract
from scene_profiles import observation_contract
from simulation import ACTION_NAMES
from rendering import SceneDescription,SceneSnapshot,OrbitView,RenderedFrame,renderer_provenance
from sampling import Sample,SamplingWriter,CAMERAS,freeze_sample

class Renderer:
    def __init__(self):
        self.entered=threading.Event();self.release=threading.Event();self.release.set()
        self.fail=False;self.aborted=False;self.threads=[]
    def render(self,snapshot,camera,view,*,depth):
        self.threads.append(threading.get_ident());self.entered.set()
        if not self.release.wait(5):raise RuntimeError('fixture timeout')
        if self.fail or self.aborted:raise RuntimeError('readback failed')
        return RenderedFrame((MODEL_DIGEST),snapshot.sequence,snapshot.sim_time,camera,
            np.full((480,640,3),snapshot.sequence,np.uint8),np.full((480,640),.5,np.float32))
    def abort_pending(self):self.aborted=True;self.release.set()

class SamplingTests(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/g1-workbench/tests';base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.root=Path(self.temp.name)
        # This writer fixture records frozen v1 frames; the current new-task
        # default must not change the provenance of its historical samples.
        self.store=Store(self.root);self.store.save_task('task','Reach','Move the left gripper.',
            observation_profile=observation_contract('nexus-balanced-v1'))
        self.renderer=Renderer();self.writer=SamplingWriter(self.root)
        self.scene=SceneDescription((MODEL_DIGEST),{}, {n:dict(near=.01,far=4.) for n in CAMERAS},observation_profile='nexus-balanced-v1')
    def tearDown(self):self.renderer.release.set();self.writer.close();self.temp.cleanup()
    def sample(self,index=0,token='a'):
        stamp=index*.1;poses={n:np.eye(4).tolist() for n in CAMERAS}
        state=dict(model_sha256=(MODEL_DIGEST),sequence=index,sim_time=stamp,action_names=ACTION_NAMES,
            observation=[0.]*16,action=[0.]*16,observation_profile=observation_contract('nexus-balanced-v1'),
            physics_contract=physics_contract(),world_from_optical=poses,
            end_effectors={side:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for side in ('left','right')},renderer=dict(backend='test',contract='test'))
        return Sample(token,state,SceneSnapshot((MODEL_DIGEST),index,stamp,{}, {},poses,None),self.renderer,self.scene,OrbitView(),0,time.monotonic(),time.time())
    def begin(self):return self.writer.begin(self.sample(),'task','test')
    def test_end_waits_for_persisted_frames_and_preview_reuses_exact_png(self):
        self.renderer.release.clear();begin=self.begin();self.assertTrue(self.renderer.entered.wait(2))
        self.writer.submit(self.sample(1));end=self.writer.finish('a')
        self.assertFalse(begin.done());self.assertFalse(end.done())
        with self.assertRaises(ValueError):self.writer.begin(self.sample(token='b'),'task','test')
        self.renderer.release.set();meta=end.result(5)
        self.assertEqual(meta['frames'],2);self.assertEqual(meta['status'],'saved')
        directory=self.root/'episodes'/meta['id'];events=self.writer.poll()
        self.assertEqual(events[1]['images']['head'],(directory/'000001-head.png').read_bytes())
        self.assertNotEqual(self.renderer.threads[0],threading.get_ident())
        self.assertEqual(json.loads((directory/'000001.json').read_text())['sim_time'],.1)
        self.assertTrue(self.store.validate('task')['valid'])
        self.writer.begin(self.sample(token='b'),'task','test').result(5)
        with self.assertRaises(ValueError):self.writer.submit(self.sample(2,token='a'))
        self.writer.finish('b',False).result(5)
    def test_backpressure_is_explicit_and_cannot_save_incomplete_episode(self):
        self.renderer.release.clear();self.begin();self.assertTrue(self.renderer.entered.wait(2))
        for i in range(1,4):self.writer.submit(self.sample(i))
        with self.assertRaisesRegex(ValueError,'queue exceeded'):self.writer.submit(self.sample(4))
        self.assertEqual(self.writer.status()['pending'],4)
        end=self.writer.finish('a');self.renderer.release.set()
        with self.assertRaisesRegex(ValueError,'queue exceeded'):end.result(5)
        meta=self.writer.finish('a',False).result(5);self.assertEqual(meta['frames'],4)
        self.assertEqual(meta['status'],'discarded')
    def test_failed_render_must_not_be_saved_and_discard_is_durable(self):
        self.renderer.fail=True
        with self.assertRaisesRegex(ValueError,'readback'):self.begin().result(5)
        with self.assertRaises(ValueError):self.writer.finish('a').result(5)
        meta=self.writer.finish('a',False).result(5)
        self.assertEqual(meta['status'],'discarded');self.assertEqual(meta['frames'],0)
    def test_cancel_drains_accepted_frames_before_ack(self):
        self.renderer.release.clear();self.begin();self.assertTrue(self.renderer.entered.wait(2))
        self.writer.submit(self.sample(1));cancel=self.writer.finish('a',False)
        self.assertFalse(cancel.done());self.renderer.release.set()
        self.assertEqual(cancel.result(5)['frames'],2)
        self.assertEqual(self.store.episodes()[0]['status'],'discarded')
    def test_shutdown_keeps_interrupted_episode_unpromotable(self):
        self.begin().result(5);self.writer.close()
        meta=self.store.episodes()[0];self.assertEqual(meta['status'],'recording')
        with self.assertRaisesRegex(ValueError,'interrupted'):self.store.update_episode(meta['id'],'saved')
    def test_disk_write_failure_is_reported_without_advertising_unflushed_frames(self):
        from unittest.mock import patch
        with patch.object(self.writer.store,'append',side_effect=OSError('disk full')):
            with self.assertRaisesRegex(ValueError,'disk full'):self.begin().result(5)
        self.assertEqual(self.writer.status()['durable_frames'],0)
        self.assertEqual(self.writer.poll()[-1]['active']['frames'],0)
        with self.assertRaisesRegex(ValueError,'disk full'):self.writer.finish('a').result(5)
        self.assertEqual(self.writer.finish('a',False).result(5)['status'],'discarded')
    def test_conflicting_finish_cannot_change_an_accepted_save_into_discard(self):
        self.renderer.release.clear();self.begin();self.assertTrue(self.renderer.entered.wait(2))
        self.writer.submit(self.sample(1));end=self.writer.finish('a',True)
        with self.assertRaisesRegex(ValueError,'different'):self.writer.finish('a',False)
        self.renderer.release.set();self.assertEqual(end.result(5)['status'],'saved')
    def test_agent_does_not_reset_or_start_next_episode_until_finish_is_durable(self):
        from runtime import Runtime
        runtime=Runtime.__new__(Runtime);runtime.sim=SimpleNamespace()
        runtime.agent=dict(phase='finishing',remaining=2,index=0);runtime.running=False
        runtime.sampling_token='old-episode'
        runtime._agent_future=Future();runtime.agent_step()
        self.assertEqual(runtime.agent['phase'],'finishing');self.assertFalse(runtime.running)
        runtime._agent_future.set_result({'status':'saved'});runtime.agent_step()
        self.assertEqual(runtime.agent['phase'],'finishing');self.assertFalse(runtime.running)
        runtime.sampling_token=None;runtime.agent_step()
        self.assertEqual(runtime.agent['phase'],'new');self.assertEqual(runtime.agent['remaining'],1)
        self.assertTrue(runtime.running)

    def stopping_runtime(self,begin):
        from runtime import Runtime
        from workflow_runtime import Workflows
        runtime=Runtime.__new__(Runtime)
        runtime.sampling=self.writer;runtime.sampling_token='a';runtime.sampling_future=begin
        runtime.store=self.store;runtime.store.active={'id':'starting','task':{'id':'task'}}
        runtime.running=True;runtime.collection=True;runtime.collection_stopping=False;runtime.agent={'phase':'reach','remaining':2,'index':0}
        runtime.error=None;runtime.lease=None;runtime.policy=None;runtime.replay=None;runtime.observer=None;runtime.native_motion=None
        runtime.modules=SimpleNamespace(active=None,future=None)
        runtime.sim=SimpleNamespace(time=.1,hold=lambda:None)
        runtime.sim.reset=lambda:self.fail('Stopping must never reset or begin the next episode')
        runtime.preview=SimpleNamespace(epoch=0);runtime.preview_frames={};runtime.lock=threading.Lock();runtime.images={}
        runtime._deferred_replies=[];runtime._sampling_wait_since=None;runtime._sampling_wait_total=0.
        runtime.workflows=Workflows.__new__(Workflows);runtime.workflows.runtime=runtime
        return runtime

    def test_collection_stop_during_capture_is_idempotent_and_waits_for_durable_owner_ack(self):
        from unittest.mock import patch
        self.renderer.release.clear();begin=self.begin();self.assertTrue(self.renderer.entered.wait(2));self.writer.submit(self.sample(1))
        runtime=self.stopping_runtime(begin)
        with patch.object(self.writer,'finish',wraps=self.writer.finish) as finish:
            stopped=runtime._command('workflow/collect/stop',{})
            outer=Future();outer.set_running_or_notify_cancel();outer.abandoned=threading.Event()
            runtime._deferred_replies.append((outer,stopped,'workflow/collect/stop','a'))
            self.assertIs(runtime._command('workflow/collect/stop',{}),stopped)
            self.assertFalse(stopped.done());self.assertTrue(runtime.collection);self.assertTrue(runtime.collection_stopping)
            self.assertIsNone(runtime.agent);self.assertFalse(runtime.running)
            with self.assertRaisesRegex(ValueError,'stopping'):runtime._command('collection/start',{'task_id':'task'})
            with self.assertRaisesRegex(ValueError,'stopping'):runtime._command('agent/start',{'side':'left'})
            self.renderer.release.set();runtime.sampling_future.result(5)
            self.assertFalse(stopped.done(),'Writer completion alone does not clear owner-side episode state')
            self.assertFalse(outer.done())
            runtime.agent_step();runtime.poll_sampling()
            self.assertTrue(stopped.done());self.assertFalse(runtime.collection);self.assertFalse(runtime.collection_stopping)
            self.assertIs(runtime._command('workflow/collect/stop',{}),stopped)
            self.assertIn('durable',outer.result(1)['message'])
            self.assertEqual(finish.call_count,1)
        episode=self.store.episodes()[0];self.assertEqual(episode['frames'],2);self.assertEqual(episode['status'],'discarded')

    def test_collection_and_agent_stop_preserve_an_accepted_save_during_draining(self):
        self.renderer.release.clear();begin=self.begin();self.assertTrue(self.renderer.entered.wait(2));self.writer.submit(self.sample(1))
        runtime=self.stopping_runtime(begin);saved=runtime.finish_sampling(True,True);runtime.agent={'phase':'finishing','remaining':2,'index':0}
        stopped=runtime._command('workflow/collect/stop',{})
        self.assertIs(runtime._command('agent/stop',{}),saved)
        self.assertIs(runtime._command('workflow/collect/stop',{}),stopped)
        self.renderer.release.set();result=saved.result(5)
        self.assertEqual(result['status'],'saved');self.assertTrue(result['success'])
        self.assertFalse(stopped.done());runtime.poll_sampling();runtime.agent_step()
        self.assertFalse(runtime.collection);self.assertIsNone(runtime.agent);self.assertTrue(stopped.done())
        self.assertEqual(self.store.episodes()[0]['status'],'saved')

    def test_stop_after_writer_finish_before_event_consumption_keeps_save_and_does_not_restart(self):
        begin=self.begin();begin.result(5);self.writer.submit(self.sample(1))
        runtime=self.stopping_runtime(begin);saved=runtime.finish_sampling(True,True);saved.result(5)
        runtime.agent={'phase':'finishing','remaining':2,'index':0}
        self.assertIsNone(self.writer.status()['token'])
        stopped=runtime._command('workflow/collect/stop',{})
        self.assertFalse(stopped.done());self.assertTrue(runtime.collection)
        runtime.poll_sampling();runtime.agent_step()
        self.assertTrue(stopped.done());self.assertFalse(runtime.collection);self.assertIsNone(runtime.sampling_token)
        self.assertEqual(self.store.episodes()[0]['status'],'saved')

    def test_failed_save_during_stop_is_visible_and_cannot_close_collection_as_durable(self):
        from unittest.mock import patch
        self.renderer.release.clear();begin=self.begin();self.assertTrue(self.renderer.entered.wait(2));self.writer.submit(self.sample(1))
        runtime=self.stopping_runtime(begin)
        with patch.object(self.writer.store,'finish',side_effect=OSError('finalization disk failure')):
            runtime.finish_sampling(True,True);runtime.agent={'phase':'finishing','remaining':2,'index':0}
            stopped=runtime._command('workflow/collect/stop',{});self.renderer.release.set()
            with self.assertRaisesRegex(ValueError,'disk failure'):runtime.sampling_future.result(5)
            runtime.poll_sampling()
            with self.assertRaisesRegex(ValueError,'disk failure'):stopped.result(1)
            self.assertTrue(runtime.collection);self.assertIsNone(runtime.agent);self.assertIn('disk failure',runtime.error)
        self.writer.finish('a',False).result(5)
    def test_shutdown_aborts_only_owned_renderer_with_bound(self):
        self.renderer.release.clear();future=self.begin();self.assertTrue(self.renderer.entered.wait(2))
        self.writer.close(timeout=1.)
        self.assertTrue(self.renderer.aborted);self.assertFalse(self.writer.thread.is_alive())
        with self.assertRaises(ValueError):future.result()
    def test_provenance_excludes_all_diagnostics_and_snapshot_is_detached(self):
        sample=self.sample();state=sample.state
        state['renderer']=dict(contract='v1',backend='nexus',worker_pid=1,last_render_timing=1,random_new_diagnostic=5)
        sim=SimpleNamespace(state=lambda:state,render_snapshot=lambda:sample.snapshot,
            renderer=self.renderer,scene_description=self.scene,camera=OrbitView())
        frozen=freeze_sample(sim,'a',0);state['action'][0]=9.;sim.camera.azimuth=8.
        self.assertEqual(frozen.state['action'][0],0.);self.assertNotEqual(frozen.view.azimuth,8.)
        self.assertEqual(frozen.state['renderer'],dict(contract='v1',backend='nexus'))
        state['sequence']=2
        with self.assertRaisesRegex(ValueError,'same physics tick'):freeze_sample(sim,'a',0)
    def test_owner_timeout_discards_after_drain_without_waiting_on_owner(self):
        from runtime import Runtime
        r=Runtime.__new__(Runtime);r.sampling=self.writer;r.sampling_token='a';r.sampling_future=None
        r.store=self.store;r.store.active={'id':'pending'};r.agent=None;r.running=True;r.error=None
        r.sim=SimpleNamespace(time=0.,hold=lambda:None);r.preview=SimpleNamespace(epoch=0);r.preview_frames={}
        r.lock=threading.Lock();r.images={}
        self.renderer.release.clear();inner=self.begin();self.assertTrue(self.renderer.entered.wait(2))
        outer=Future();outer.set_running_or_notify_cancel();outer.abandoned=threading.Event();outer.abandoned.set()
        r._deferred_replies=[(outer,inner,'episode/begin','a')]
        r.poll_sampling();self.assertFalse(r.running);self.assertEqual(self.writer.status()['phase'],'draining')
        self.renderer.release.set();self.writer.finish_future.result(5);r.poll_sampling()
        self.assertIsNone(r.sampling_token);self.assertEqual(self.store.episodes()[0]['status'],'discarded')

    def scheduler(self):
        from runtime import Runtime
        runtime=Runtime.__new__(Runtime);runtime.sampling=self.writer;runtime.sampling_token='a'
        runtime.sim=SimpleNamespace(time=0.,hold=lambda:None);runtime.next_capture=.1
        runtime.running=True;runtime.agent=None;runtime.error=None
        runtime._sampling_started=time.monotonic();runtime._sampling_start_sim=0.
        runtime._sampling_wait_since=None;runtime._sampling_wait_total=0.
        return runtime

    def test_slow_renderer_stalls_simulation_clock_without_dropping_or_skipping_samples(self):
        runtime=self.scheduler();self.renderer.release.clear();self.begin()
        self.assertTrue(self.renderer.entered.wait(2));steps=0;sample_index=1;max_pending=0
        while runtime.can_advance_simulation():
            runtime.sim.time=round(runtime.sim.time+.02,8);steps+=1
            if runtime.sim.time+1e-8>=runtime.next_capture:
                self.writer.submit(self.sample(sample_index));sample_index+=1;runtime.next_capture+=.1
            max_pending=max(max_pending,self.writer.status()['pending'])
        self.assertEqual(runtime.sim.time,.38);self.assertEqual(steps,19)
        self.assertTrue(runtime.sampling_state()['backpressure'])
        for _ in range(100):
            self.assertFalse(runtime.can_advance_simulation())
            self.assertEqual(runtime.sim.time,.38) # callbacks/control clock must not advance
        self.renderer.release.set()
        while runtime.sim.time<.6:
            if not runtime.can_advance_simulation():
                with self.writer.condition:
                    self.assertTrue(self.writer.condition.wait_for(lambda:self.writer.pending<4,timeout=3))
                continue
            runtime.sim.time=round(runtime.sim.time+.02,8);steps+=1
            if runtime.sim.time+1e-8>=runtime.next_capture:
                self.writer.submit(self.sample(sample_index));sample_index+=1;runtime.next_capture+=.1
            max_pending=max(max_pending,self.writer.status()['pending'])
        result=runtime.finish_sampling().result(5)
        self.assertEqual(steps,30);self.assertLessEqual(max_pending,4);self.assertEqual(result['frames'],7)
        directory=self.root/'episodes'/result['id']
        stamps=[json.loads((directory/f'{i:06d}.json').read_text())['sim_time'] for i in range(7)]
        np.testing.assert_allclose(np.diff(stamps),.1,rtol=0,atol=1e-12)
        self.assertTrue(self.store.validate('task')['valid'])

    def test_stop_is_nonblocking_while_renderer_backpressures_and_errors_stay_fatal(self):
        runtime=self.scheduler();self.renderer.release.clear();self.begin();self.assertTrue(self.renderer.entered.wait(2))
        for i in range(1,4):self.writer.submit(self.sample(i))
        runtime.sim.time=.38;runtime.next_capture=.4
        self.assertFalse(runtime.can_advance_simulation())
        # End/stop admission does not wait for rendering; only its ACK is deferred.
        stopped=runtime.finish_sampling(False)
        self.assertFalse(runtime.running);self.assertFalse(stopped.done())
        self.assertFalse(runtime.sampling_state()['backpressure'])
        self.renderer.release.set();self.assertEqual(stopped.result(5)['status'],'discarded')
        self.writer.begin(self.sample(token='b'),'task','test').result(5)
        runtime.sampling_token='b';runtime.running=True;self.writer.fail('disk failure')
        self.assertFalse(runtime.can_advance_simulation());self.assertFalse(runtime.running)
        self.assertIn('disk failure',runtime.error)
        with self.assertRaisesRegex(ValueError,'disk failure'):runtime.finish_sampling(True).result(5)
        runtime.finish_sampling(False).result(5)

if __name__=='__main__':unittest.main()
