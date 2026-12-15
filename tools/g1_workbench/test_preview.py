"""Event-driven preview scheduling tests; no GPU, services or timing sleeps."""
import threading
import time
import unittest
from types import SimpleNamespace
import numpy as np
from preview import PreviewPump,PreviewRequest,next_display_deadline
from rendering import SceneDescription,SceneSnapshot,OrbitView,RenderedFrame


class BlockingRenderer:
    def __init__(self,scene):
        self.scene=scene;self.started=threading.Event();self.release=threading.Event()
        self.calls=[];self.aborted=False;self.fail=False
    def render(self,snapshot,camera,view,*,depth):
        self.calls.append((snapshot.sequence,camera,view.azimuth,threading.get_ident()))
        self.started.set()
        if not self.release.wait(3):raise RuntimeError('Test fixture not released')
        if self.fail:raise RuntimeError('readback failed')
        width,height=self.scene.frame_size(camera)
        return RenderedFrame(snapshot.model_sha256,snapshot.sequence,snapshot.sim_time,camera,
                             np.full((height,width,3),snapshot.sequence%255,np.uint8))
    def abort_pending(self):self.aborted=True;self.release.set()


class PreviewTests(unittest.TestCase):
    def setUp(self):
        self.scene=SceneDescription('test',{}, {},width=4,height=3,overview_width=4,overview_height=3)
        self.renderer=BlockingRenderer(self.scene);self.pump=PreviewPump()
    def tearDown(self):
        self.renderer.release.set();self.pump.close()
    def request(self,sequence,*,names=('overview',),nav=0):
        snapshot=SceneSnapshot('test',sequence,float(sequence),{}, {},{},None)
        return PreviewRequest(self.renderer,self.scene,snapshot,OrbitView(),names,self.pump.epoch,nav,time.monotonic(),time.time())
    def ready(self,count=1):
        with self.pump.condition:
            self.assertTrue(self.pump.condition.wait_for(lambda:self.pump.finished>=count,2))

    def test_producer_never_waits_for_render_and_pending_latest_retains_sensor_work(self):
        self.pump.submit(self.request(1));self.assertTrue(self.renderer.started.wait(1))
        began=time.monotonic()
        self.pump.submit(self.request(2,names=('head',)))
        for sequence in range(3,51):self.pump.submit(self.request(sequence))
        self.assertLess(time.monotonic()-began,.1)
        self.assertEqual(len(self.renderer.calls),1)
        with self.pump.condition:
            self.assertEqual(self.pump.pending.snapshot.sequence,50)
            self.assertEqual(set(self.pump.pending.cameras),{'overview','head'})
        self.renderer.release.set();self.ready(2)
        self.assertEqual(set(x[0] for x in self.renderer.calls),{1,50})
        self.assertGreater(self.pump.status()['coalesced'],40)

    def test_scene_reset_invalidates_same_sequence_and_does_not_publish_old_frame(self):
        self.pump.submit(self.request(0));self.assertTrue(self.renderer.started.wait(1))
        self.pump.invalidate();self.pump.submit(self.request(0,names=('head',)))
        self.renderer.release.set();self.ready()
        results=self.pump.poll();self.assertEqual(len(results),1)
        self.assertEqual(set(results[0]['images']),{'head'})
        self.assertEqual(results[0]['epoch'],1)

    def test_overview_publishes_before_blocked_sensor_and_without_owner_poll(self):
        self.pump.close();published=threading.Event();head_started=threading.Event();head_release=threading.Event();images=[]
        def publish(image,serial):images.append(image);published.set()
        self.pump=PreviewPump(on_overview=publish)
        original=self.renderer.render
        def render(snapshot,camera,view,*,depth):
            if camera=='head':
                head_started.set()
                if not head_release.wait(2):raise TimeoutError('Sensor fixture not released')
            return original(snapshot,camera,view,depth=depth)
        self.renderer.render=render;self.renderer.release.set()
        try:
            self.pump.submit(self.request(1,names=('overview','head')))
            self.assertTrue(head_started.wait(1));self.assertTrue(published.wait(.1))
            self.assertEqual(len(images),1);self.assertEqual(self.pump.finished,0)
            self.assertTrue(images[0].raw.startswith(b'G1R2'));self.assertEqual(self.pump.poll(),[])
        finally:head_release.set()
        self.ready()

    def test_invalidated_epoch_cannot_invoke_immediate_image_callback(self):
        self.pump.close();images=[];self.pump=PreviewPump(on_overview=lambda image,serial:images.append(image))
        self.pump.submit(self.request(1));self.assertTrue(self.renderer.started.wait(1))
        self.pump.invalidate();self.renderer.release.set()
        # A fresh job completes after the invalidated one, providing a finite
        # completion barrier without a timing-dependent sleep.
        self.pump.submit(self.request(2));self.ready()
        self.assertEqual(len(images),1)
        self.assertEqual(images[0].raw[12:],bytes([2])*4*3*3)

    def test_display_phase_stays_at_sixty_hz_under_owner_tick_jitter(self):
        deadline=0.;frames=[]
        for tick in range(1200):
            now=tick/120.+(.0007 if tick%3==0 else -.0004 if tick%3==1 else .0002)
            if now>=deadline:
                frames.append(now);deadline=next_display_deadline(deadline,now,1/60)
        self.assertGreaterEqual(len(frames),598)
        self.assertLessEqual(len(frames),601)
        # Long stalls skip missed slots; no backlog or rapid catch-up burst.
        deadline=next_display_deadline(deadline,50.,1/60)
        self.assertGreater(deadline,50.);self.assertLessEqual(deadline,50.+1/60)

    def test_old_failed_result_cannot_clear_newer_immediate_overview(self):
        from runtime import Runtime
        from display_frame import OverviewFrame
        for failed in ('head','overview'):
            owner=SimpleNamespace(renderer=self.renderer,scene_description=self.scene,camera=OrbitView(),
                visual_revision=lambda:1,render_snapshot=lambda:SceneSnapshot('test',1,.02,{}, {},{},None))
            runtime=Runtime.__new__(Runtime);runtime.modules=SimpleNamespace(view=None);runtime.observer=None
            runtime.sim=owner;runtime.lock=threading.Lock();runtime.images={};runtime.preview_frames={}
            runtime.preview_status={};runtime._preview_context=(id(owner),id(self.renderer),'test',self.scene.observation_profile)
            runtime._preview_tick=None;runtime.overview_owner=None;runtime.overview_revision=0
            runtime.overview_stamp=None;runtime.sensor_stamp=None;runtime.next_overview_frame=0.;runtime.next_sensor_frame=0.
            old=dict(epoch=0,navigation_revision=0,serial=1,error='Old renderer failure',failed_camera=failed,images={},frames={})
            runtime.preview=SimpleNamespace(epoch=0,publishes_overview=True,navigate=lambda revision:None,
                poll=lambda:[old],submit=lambda request:None,status=lambda:dict(epoch=0))
            image=OverviewFrame(np.zeros((3,4,3),np.uint8))
            runtime._publish_overview_image(image,2)
            now=time.monotonic();runtime.refresh_images(now)
            self.assertIs(runtime.images['overview'],image)
            self.assertLess(runtime.next_overview_frame,now+.1,'Old failure must not freeze a newer view for half a second')

    def test_continuous_navigation_presents_completed_frames_without_waiting_for_input_to_stop(self):
        self.pump.submit(self.request(1,names=('overview','head')))
        self.assertTrue(self.renderer.started.wait(1));self.pump.navigate(1)
        self.renderer.release.set();self.ready()
        result=self.pump.poll()[0]
        self.assertIn('overview',result['images']);self.assertIn('head',result['images'])
        self.assertEqual(result['navigation_revision'],0)
        self.assertEqual(result['frames']['head']['sequence'],1)

    def test_close_aborts_only_inflight_renderer_and_joins_within_deadline(self):
        self.pump.submit(self.request(1));self.assertTrue(self.renderer.started.wait(1))
        started=time.monotonic();self.pump.close(timeout=1.)
        self.assertLess(time.monotonic()-started,1.)
        self.assertTrue(self.renderer.aborted);self.assertFalse(self.pump.thread.is_alive())
        self.assertEqual(self.pump.poll(),[])

    def test_readback_failure_is_observable_instead_of_a_silent_old_frame(self):
        self.renderer.fail=True;self.renderer.release.set();self.pump.submit(self.request(1));self.ready()
        result=self.pump.poll()[0]
        self.assertEqual(result['images'],{});self.assertIn('readback failed',result['error'])
        self.assertIn('readback failed',self.pump.status()['error'])

    def test_runtime_detaches_owner_state_and_publishes_lagging_frames(self):
        from runtime import Runtime
        owner_thread=threading.get_ident();renderer=self.renderer;scene=self.scene
        class Owner:
            def __init__(self):
                self.renderer=renderer;self.scene_description=scene;self.camera=OrbitView();self.sequence=1
            def render_snapshot(self):
                if threading.get_ident()!=owner_thread:raise AssertionError('Physics read from preview worker')
                return SceneSnapshot('test',self.sequence,self.sequence*.02,{}, {},{},None)
            def visual_revision(self):return self.sequence
        runtime=Runtime.__new__(Runtime);runtime.modules=SimpleNamespace(view=None);runtime.observer=None
        runtime.sim=Owner();runtime.lock=threading.Lock();runtime.images={};runtime.preview=self.pump
        runtime.preview_frames={};runtime.preview_status={};runtime._preview_context=None;runtime._preview_tick=None
        runtime.overview_owner=None;runtime.overview_revision=0
        runtime.refresh_images(time.monotonic());self.assertTrue(renderer.started.wait(1))
        runtime.sim.sequence=20;runtime.sim.camera.azimuth=-50
        renderer.release.set();self.ready()
        runtime.refresh_images(time.monotonic())
        self.assertIn('overview',runtime.images)
        self.assertEqual(runtime.preview_status['frames']['overview']['sequence'],1)
        self.assertGreaterEqual(runtime.preview_status['frames']['overview']['age_seconds'],0.)
        self.assertEqual(renderer.calls[0][2],135.)
        self.assertNotEqual(renderer.calls[0][3],owner_thread)
        # A different render owner must clear old images immediately, including
        # a paused scene that also happens to report sequence 0 / time 0.
        runtime.observer=Owner();runtime.observer.sequence=0
        runtime.refresh_images(time.monotonic())
        self.assertEqual(runtime.images,{})


if __name__=='__main__':unittest.main()
