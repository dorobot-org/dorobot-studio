"""Command boundary checks, without starting a service or loading a policy."""
import time
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch,MagicMock
from runtime import Runtime
from robot_contracts import freeze_robot_contract,legacy_model_identity


class Commands(unittest.TestCase):
    def test_owner_loop_drains_scene_time_cancellation_before_starting_model_files(self):
        from concurrent.futures import Future
        from pathlib import Path
        import queue
        from module_runtime import TaskModules
        from workflow_runtime import Workflows
        from environment_catalog import normalize_environment_contract
        from scene_profiles import observation_contract
        runtime=self.runtime();runtime.collection=False;events=[]
        runtime.root=Path.cwd()/'tmp/owner-loop-readonly-fixture'
        runtime.sim.environment_contract=normalize_environment_contract(None);runtime.sim.environment={}
        runtime.sim.scene_description=SimpleNamespace(observation_profile='nexus-balanced-rgbd-v2')
        runtime.sim.prepare=lambda:{'seconds':0.};runtime.sim.close=MagicMock()
        runtime.create_scene=lambda _,**kwargs:runtime.sim
        runtime.sim.digest=legacy_model_identity()[1]
        runtime.lock=threading.Lock();runtime.identity={};runtime.images={}
        runtime.queue=queue.Queue(maxsize=128);runtime.stop=threading.Event();runtime.ready=threading.Event()
        runtime._deferred_replies=[];runtime.poll_sampling=lambda:None;runtime.publish=lambda:None;runtime.refresh_images=lambda _:None
        runtime.operator_control=SimpleNamespace(poll=lambda:None)
        runtime.operators=SimpleNamespace(poll=lambda:None,state=lambda:{},close=lambda:None)
        runtime.jobs=SimpleNamespace(poll=lambda:None,close=lambda:None)
        modules=TaskModules.__new__(TaskModules);modules.runtime=runtime;modules.future=None;modules.operation=None;modules.active=None
        modules.view=object();modules.executor=SimpleNamespace(submit=lambda fn:Future())
        modules.poll=lambda:None;modules.close=lambda:None
        runtime.modules=modules
        workflow=Workflows.__new__(Workflows);workflow.runtime=runtime;workflow.root=runtime.root
        workflow.pending_model=None;workflow.pending_setup=None;workflow.operation=None;workflow.selected_model=None
        workflow.batches=SimpleNamespace(poll=lambda **kwargs:None);workflow.browser=SimpleNamespace(poll=lambda:None)
        workflow._batch_summary_jobs=None;workflow.close=lambda:None
        workflow.model=lambda _:dict(id='frozen-model',family='vla',runner='smolvla',environment_contract=runtime.sim.environment_contract,
            robot_contract=freeze_robot_contract(),
            observation_profile=observation_contract('nexus-balanced-v1'))
        runtime.workflows=workflow
        cancel=Future();abandoned=Future();abandoned.cancel();probes=[]
        def finish_scene():
            events.append('scene-return')
            runtime.scenes.busy=False;runtime.sim.scene_description.observation_profile='nexus-balanced-v1'
            runtime.queue.put(('workflow/model/unload',{},abandoned))
            # A cancellation beyond the normal per-tick limit must still precede
            # the continuation. Unrelated requests retain their FIFO order.
            for index in range(25):
                future=Future();probes.append(future);runtime.queue.put(('view',{'probe':index},future))
            runtime.queue.put(('workflow/model/unload',{},cancel))
            return True
        runtime.scenes=SimpleNamespace(initial={},initial_robot_profile_id='g1u1-fixed-dex1-3cam',busy=True,command=lambda *args:{'operation':{'id':'scene','phase':'queued'}},
            task=lambda *args:None,poll=finish_scene)
        workflow.load_model({'id':'frozen-model'})
        self.assertIsNotNone(workflow.pending_model)
        def command(op,p):
            if op=='view':events.append(p['probe']);return {'probe':p['probe']}
            events.append('cancel');return Runtime.command(runtime,op,p)
        runtime.command=command
        def poll_workflow():
            events.append('workflow-poll');Workflows.poll(workflow);runtime.stop.set()
        workflow.poll=poll_workflow
        with patch('runtime.wait_tick',lambda *args:None):runtime.run()
        self.assertIsNone(runtime.error)
        self.assertTrue(abandoned.cancelled())
        self.assertIn('cancelled',cancel.result(timeout=0)['message'])
        self.assertEqual([future.result(timeout=0)['probe'] for future in probes],list(range(25)))
        self.assertEqual(events,['scene-return',*range(25),'cancel','workflow-poll'])
        self.assertIsNone(workflow.pending_model);self.assertIsNone(modules.future)
        self.assertFalse(runtime.scenes.busy)

    def runtime(self, policy=None):
        runtime=Runtime.__new__(Runtime)
        runtime.sim=SimpleNamespace(held=False)
        runtime.sim.hold=lambda:setattr(runtime.sim,'held',True)
        runtime.observer=None; runtime.policy=policy; runtime.agent=None; runtime.replay=None
        runtime.modules=SimpleNamespace(active=None,future=None,view=None)
        runtime.store=SimpleNamespace(active=None)
        runtime.lease=None; runtime.running=False; runtime.error=None; runtime.sequences={}
        runtime.native_motion=None;runtime.native_result=None
        runtime.overview_owner=None;runtime.overview_revision=0
        return runtime

    def test_run_rejects_a_loading_or_failed_model(self):
        for status in ('loading','failed'):
            runtime=self.runtime(SimpleNamespace(status=status,error=None))
            with self.assertRaises(ValueError):runtime.command('run',{})
            self.assertFalse(runtime.running)

    def test_pause_invalidates_predictions_and_old_external_targets(self):
        policy=SimpleNamespace(suspended=False)
        policy.suspend=lambda:setattr(policy,'suspended',True)
        runtime=self.runtime(policy); runtime.running=True
        runtime.lease={'source':'controller','until':time.monotonic()+10}
        runtime.command('pause',{})
        self.assertFalse(runtime.running); self.assertTrue(policy.suspended)
        self.assertTrue(runtime.sim.held); self.assertIsNone(runtime.lease)

    def test_observation_cannot_accidentally_be_controlled_or_recorded(self):
        runtime=self.runtime(); runtime.observer=object()
        for operation in ('control','collection/start','episode/begin','agent/start','policy/load'):
            with self.subTest(operation=operation),self.assertRaisesRegex(ValueError,'Recorded observation'):
                runtime.command(operation,{})

    def test_boolean_is_not_a_control_sequence(self):
        runtime=self.runtime()
        with self.assertRaises(ValueError):runtime.command('control',{'sequence':True})
        self.assertIsNone(runtime.lease); self.assertEqual(runtime.sequences,{})

    def test_agent_accepts_unambiguous_chinese_and_english_selected_arm(self):
        for instruction,side in (('将左夹爪移动到红色目标','left'),('将右夹爪移动到蓝色目标','right'),
                                 ('Move the LEFT gripper to the target.','left'),('Move the right-arm gripper.','right')):
            with self.subTest(instruction=instruction,side=side):
                runtime=self.runtime();runtime.collection=True;runtime.task_id='verification-agent-language'
                task={'id':runtime.task_id,'instruction':instruction};original=task.copy()
                runtime.store.task=lambda task_id:task
                runtime.capture_results=SimpleNamespace(start=lambda *args:'language-fixture-operation')
                runtime.command('agent/start',{'side':side,'episodes':1})
                self.assertEqual(runtime.agent['side'],side);self.assertTrue(runtime.running)
                self.assertEqual(task,original)

    def test_agent_rejects_dual_arm_missing_mismatched_and_substring_directions(self):
        for instruction,side in (('Move the left and right grippers.','left'),('移动左右两个夹爪','right'),
                                 ('Move the left gripper and 右夹爪.','left'),('将左夹爪移动到红色目标','right'),
                                 ('Move the right gripper.','left'),('Move to the target.','left'),
                                 ('Use the leftover object.','left'),('Reach the bright target.','right')):
            with self.subTest(instruction=instruction,side=side):
                runtime=self.runtime();runtime.collection=True;runtime.task_id='verification-agent-language'
                task={'id':runtime.task_id,'instruction':instruction};original=task.copy()
                runtime.store.task=lambda task_id:task
                with self.assertRaisesRegex(ValueError,'exactly the selected'):
                    runtime.command('agent/start',{'side':side,'episodes':1})
                self.assertIsNone(runtime.agent);self.assertFalse(runtime.running);self.assertEqual(task,original)

    def test_observation_resume_resets_wall_clock_without_skipping_paused_time(self):
        runtime=self.runtime()
        runtime.observer=SimpleNamespace(index=1,frames=[{}, {}, {}],times=[0.,.1,.2],play_time=.1)
        runtime.observer_tick=1.
        with patch('runtime.time.monotonic',return_value=100.):runtime.command('run',{})
        self.assertEqual(runtime.observer.play_time,.1)
        self.assertEqual(runtime.observer_tick,100.)
        runtime.observer.index=2
        runtime.command('run',{})
        self.assertEqual(runtime.observer.index,0)
        self.assertEqual(runtime.observer.play_time,0.)

    def test_native_motion_retains_target_across_pause_and_excludes_other_controllers(self):
        runtime=self.runtime();motion=SimpleNamespace(update=lambda dt:dict(phase='running'))
        runtime.native_motion=motion;runtime.native_result=dict(id='motion',phase='running');runtime.running=True
        runtime.command('pause',{})
        self.assertFalse(runtime.running);self.assertEqual(runtime.native_result['phase'],'paused')
        for operation in ('module/load','control','collection/start','policy/load','replay'):
            with self.subTest(operation=operation),self.assertRaisesRegex(ValueError,'native motion'):
                runtime.command(operation,{})
        runtime.command('run',{})
        self.assertTrue(runtime.running);self.assertIs(runtime.native_motion,motion)
        self.assertEqual(runtime.native_result['phase'],'running')

    def test_measured_native_completion_stops_physics_and_retains_result(self):
        runtime=self.runtime();runtime.running=True
        runtime.native_motion=SimpleNamespace(update=lambda dt:dict(phase='completed',position_error_m=.001,orientation_error_rad=.01))
        runtime.native_result=dict(id='motion',phase='running')
        runtime.native_step()
        self.assertFalse(runtime.running);self.assertIsNone(runtime.native_motion)
        self.assertEqual(runtime.native_result['id'],'motion');self.assertEqual(runtime.native_result['phase'],'completed')

    def test_native_failure_holds_and_releases_control(self):
        runtime=self.runtime();runtime.running=True
        def fail(dt):raise ValueError('Controller failed')
        runtime.native_motion=SimpleNamespace(update=fail);runtime.native_result=dict(id='motion',phase='running')
        runtime.native_step()
        self.assertTrue(runtime.sim.held);self.assertFalse(runtime.running);self.assertIsNone(runtime.native_motion)
        self.assertEqual(runtime.error,'Controller failed');self.assertEqual(runtime.native_result['phase'],'failed')

    def test_overview_camera_is_independent_and_updates_are_atomic(self):
        from rendering import OrbitView
        runtime=self.runtime();runtime.sim.camera=OrbitView()
        initial=runtime.overview_state()
        with self.assertRaises(ValueError):runtime.command('view',dict(azimuth=20,distance=-1))
        self.assertEqual(runtime.overview_state(),initial)
        # Viewing remains available while a native controller owns the robot.
        runtime.native_motion=object()
        result=runtime.command('view',dict(azimuth=20,distance=8,lookat=[10,0,1]))['overview_view']
        self.assertEqual(result['distance'],8);self.assertGreater(result['revision'],initial['revision'])
        runtime.observer=SimpleNamespace(camera=OrbitView())
        observed=runtime.overview_state()
        self.assertGreater(observed['revision'],result['revision'])
        runtime.command('view',dict(distance=3))
        self.assertEqual(runtime.sim.camera.distance,8)
        self.assertEqual(runtime.observer.camera.distance,3)

    def test_overview_bounds_exclude_world_and_include_far_robot(self):
        runtime=self.runtime()
        def transform(position):
            return [[1,0,0,position[0]],[0,1,0,position[1]],[0,0,1,position[2]],[0,0,0,1]]
        bounds=runtime.overview_bounds(dict(world_from_links=dict(world=transform([0,0,0]),pelvis=transform([20,0,.8]),head=transform([20,0,1.4]))))
        self.assertEqual(bounds['center'],[20.,0.,1.1])
        self.assertAlmostEqual(bounds['radius'],.45)

    def test_overview_appearance_is_atomic_and_follows_new_view_owners(self):
        from rendering import OrbitView
        runtime=self.runtime();runtime.sim.camera=OrbitView()
        original=runtime.overview_state()
        for value in ('twilight',True,None,{},['day']):
            with self.subTest(value=value),self.assertRaises(ValueError):
                runtime.command('view',dict(azimuth=25,appearance=value))
            self.assertEqual(runtime.overview_state(),original)
        result=runtime.command('view',dict(appearance='night'))['overview_view']
        self.assertEqual(result['appearance'],'night')
        self.assertEqual(result['azimuth'],original['azimuth'])
        runtime.observer=SimpleNamespace(camera=OrbitView())
        self.assertEqual(runtime.overview_state()['appearance'],'night')
        runtime.command('view',dict(appearance='day'))
        self.assertEqual(runtime.observer.camera.appearance,'day')

    def test_rendered_view_defaults_to_no_grid_and_grid_is_only_presentation_state(self):
        from rendering import OrbitView
        runtime=self.runtime();runtime.sim.camera=OrbitView()
        original=runtime.overview_state()
        self.assertFalse(original['show_grid'])
        for value in (1,0,'true',None,[],{}):
            with self.subTest(value=value),self.assertRaisesRegex(ValueError,'boolean'):
                runtime.command('view',dict(azimuth=10,show_grid=value))
            self.assertEqual(runtime.overview_state(),original)
        runtime.command('view',{'show_grid':True})
        runtime.observer=SimpleNamespace(camera=OrbitView())
        self.assertTrue(runtime.overview_state()['show_grid'])
        runtime.command('view',{'show_grid':False})
        self.assertFalse(runtime.observer.camera.show_grid)
        self.assertFalse(runtime.running)

    def test_orbit_refresh_does_not_rerender_stationary_acquisition_cameras(self):
        from rendering import OrbitView,SceneDescription,SceneSnapshot
        runtime=self.runtime();runtime.sim.camera=OrbitView();runtime.sim.sequence=0
        runtime.sim.visual_revision=lambda:runtime.sim.sequence
        runtime.sim.scene_description=SceneDescription('test',{},dict.fromkeys(('head','left_wrist','right_wrist'),{}));runtime.sim.renderer=object()
        runtime.sim.render_snapshot=lambda:SceneSnapshot('test',runtime.sim.sequence,float(runtime.sim.sequence),{},{},{},None)
        submitted=[];completed=[]
        runtime.preview=SimpleNamespace(epoch=0,navigation_revision=0,
            invalidate=lambda:None,navigate=lambda n:None,submit=submitted.append,
            poll=lambda:[completed.pop(0) for _ in range(len(completed))],status=lambda:{})
        runtime.lock=threading.Lock();runtime.images={};runtime.preview_frames={}
        runtime._preview_context=None;runtime._preview_tick=None
        runtime.refresh_images(0.)
        self.assertEqual(submitted[-1].cameras,('overview','head','left_wrist','right_wrist'))
        self.assertEqual(runtime.images,{}) # submission is not a completed render
        completed.append(dict(epoch=0,navigation_revision=runtime.overview_revision,
            images={'head':b'persisted'},frames={'head':{'submitted_monotonic':time.monotonic()}},error=None))
        runtime.refresh_images(.2)
        self.assertEqual(len(submitted),1);self.assertEqual(runtime.images['head'],b'persisted')
        runtime.command('view',{'azimuth':30});runtime.refresh_images(.21)
        self.assertEqual(submitted[-1].cameras,('overview',))
        runtime.sim.sequence=1;runtime.refresh_images(.32)
        self.assertEqual(submitted[-1].cameras,('overview','head','left_wrist','right_wrist'))
        runtime.sampling_token='episode';runtime.sim.sequence=2;runtime.refresh_images(.44)
        self.assertEqual(submitted[-1].cameras,('overview',))

    def test_overview_resize_is_atomic_normalized_and_follows_owners(self):
        from rendering import OrbitView
        runtime=self.runtime();runtime.sim.camera=OrbitView()
        original=runtime.overview_state()
        for size in ([0,900],[1600,True],[4097,900],None,[1600,900,3]):
            with self.subTest(size=size),self.assertRaises(ValueError):
                runtime.command('view',dict(appearance='night',azimuth=12,viewport_size=size))
            self.assertEqual(runtime.overview_state(),original)
        result=runtime.command('view',dict(viewport_size=[2560,1440]))['overview_view']
        self.assertEqual(result['viewport_size'],[1920,1080])
        self.assertEqual(result['requested_viewport_size'],[2560,1440])
        runtime.observer=SimpleNamespace(camera=OrbitView())
        self.assertEqual(runtime.overview_state()['viewport_size'],[1920,1080])


if __name__=='__main__':unittest.main()
