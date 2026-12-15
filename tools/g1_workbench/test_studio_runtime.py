"""State-preservation and scope guards at Studio's actual engine facade."""
import copy
import json
from pathlib import Path
import tempfile
import threading
import queue
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

from studio_runtime import StudioRuntime,Owner,ResidentStopUnconfirmed,replace_display_file
from studio_models import contract,diagnostic_request,clocked_session_type


class DisplayPublicationRetry(unittest.TestCase):
    def sharing_error(self,code=5):
        error=PermissionError('isolated display sharing fixture');error.winerror=code
        return error

    def test_windows_replace_retries_only_display_sharing_failures_and_is_bounded(self):
        stopped=threading.Event()
        for code in (5,32,33):
            with self.subTest(code=code),patch('studio_runtime.os.name','nt'),patch('studio_runtime.os.replace',side_effect=[self.sharing_error(code),None]) as replace:
                replace_display_file('fixture.pending','fixture.png',stopped)
                self.assertEqual(replace.call_count,2)
        with patch('studio_runtime.os.name','nt'),patch('studio_runtime.os.replace',side_effect=self.sharing_error()) as replace:
            with self.assertRaises(PermissionError):replace_display_file('fixture.pending','fixture.png',stopped)
            self.assertLessEqual(replace.call_count,5)
        for code in (2,112):
            with self.subTest(code=code),patch('studio_runtime.os.name','nt'),patch('studio_runtime.os.replace',side_effect=self.sharing_error(code)) as replace:
                with self.assertRaises(PermissionError):replace_display_file('fixture.pending','fixture.png',stopped)
                self.assertEqual(replace.call_count,1)
        stopped.set()
        with patch('studio_runtime.os.name','nt'),patch('studio_runtime.os.replace',side_effect=self.sharing_error()) as replace:
            with self.assertRaises(PermissionError):replace_display_file('fixture.pending','fixture.png',stopped)
            self.assertEqual(replace.call_count,1)

    def test_failed_publication_retries_same_stationary_stamp_before_advancing_last(self):
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests/frame-publication';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            owner=Owner.__new__(Owner);owner.root=Path(directory);owner.stop=threading.Event();owner.role='rl'
            owner.context=dict(job_id='frame-job',generation=1)
            ready=threading.Event();ready.set()
            publication=SimpleNamespace(condition=threading.Condition(),identity=None,recipe=None,pose=None)
            owner.runtime=SimpleNamespace(ready=ready,lock=threading.Lock(),images={'head':b'\x89PNGfixture'},
                identity=dict(pid=1),snapshot_revision=1,display_publication=publication)
            owner.snapshot=lambda:dict(sequence=7,sim_time=.14,phase='paused')
            owner.emit=Mock(side_effect=lambda *a,**k:owner.stop.set())
            from studio_runtime import replace_display_file as actual_replace
            attempts=[]
            def publish(pending,path,stop):
                attempts.append(path)
                if len(attempts)==1:raise self.sharing_error()
                return actual_replace(pending,path,stop)
            with patch('studio_runtime.replace_display_file',side_effect=publish),patch('builtins.print'):
                owner._frame_loop()
            self.assertEqual(len(attempts),2)
            self.assertEqual(attempts[0],attempts[1])
            owner.emit.assert_called_once()
            frame=owner.emit.call_args.kwargs['frame']
            self.assertEqual(frame['frame_index'],7)
            self.assertEqual(Path(frame['cameras']['head']).read_bytes(),b'\x89PNGfixture')


class ResidentModelCancellation(unittest.TestCase):
    def owner(self,operation='run_model'):
        owner=Owner.__new__(Owner)
        owner.stop=threading.Event();owner.cancel=threading.Event();owner.cancel_receipt=None
        owner.context_lock=threading.Lock();owner.execution_budget=None
        owner.context=dict(request_id='request',job_id='run',generation=7,request=dict(operation=operation))
        owner.active=owner.context;owner.emit=Mock()
        owner.runtime=SimpleNamespace(jobs=SimpleNamespace(process=None),collection=False,running=True,
            stop=threading.Event(),request=Mock(return_value=dict(stopped=True,sim_time=8.74)))
        return owner

    def command(self,generation=7):return dict(protocol_version=1,job_id='run',generation=generation,control='cancel')

    def test_model_cancel_waits_for_stop_and_attaches_same_generation_terminal_receipt(self):
        owner=self.owner();runtime=owner.runtime
        def stopped(route,payload):
            self.assertEqual(route,'studio/stop');self.assertFalse(owner.cancel.is_set())
            runtime.running=False
            return dict(stopped=True,sim_time=8.74)
        runtime.request.side_effect=stopped
        owner.control(self.command())
        with self.assertRaises(InterruptedError) as raised:owner.check()
        self.assertEqual(raised.exception.evidence,dict(cancellation_requested=True,stop_confirmed=True,stop_receipt=dict(stopped=True,sim_time=8.74)))
        self.assertFalse(runtime.running)
        owner.active=dict(owner.active,generation=8)
        with self.assertRaises(InterruptedError) as stale:owner.check()
        self.assertFalse(hasattr(stale.exception,'evidence'))

    def test_stop_rejection_and_exception_emit_failed_terminal_without_false_confirmation(self):
        for response in (dict(stopped=False),RuntimeError('stop channel broke')):
            with self.subTest(response=response):
                owner=self.owner();context=owner.context
                owner.work=queue.Queue();owner.work.put(context)
                def run(active):
                    if isinstance(response,Exception):owner.runtime.request.side_effect=response
                    else:owner.runtime.request.return_value=response
                    with self.assertRaises(ResidentStopUnconfirmed):owner.control(self.command())
                    owner.check()
                owner.execute=run
                def emitted(active,event,**fields):
                    if event in ('failed','cancelled','completed'):owner.stop.set()
                owner.emit.side_effect=emitted
                with patch('studio_runtime.traceback.print_exc'):owner._execute_loop()
                terminal=next(call for call in owner.emit.call_args_list if call.args[1]=='failed')
                self.assertIs(terminal.kwargs['evidence']['stop_confirmed'],False)
                self.assertIn('stop_error',terminal.kwargs['evidence'])
                self.assertFalse(any(call.args[1]=='cancelled' for call in owner.emit.call_args_list))

    def test_successful_stop_terminal_uses_original_run_identity(self):
        owner=self.owner();context=owner.context
        owner.work=queue.Queue();owner.work.put(context)
        def run(active):owner.control(self.command());owner.check()
        owner.execute=run
        owner.emit.side_effect=lambda active,event,**fields:owner.stop.set() if event=='cancelled' else None
        owner._execute_loop()
        terminal=next(call for call in owner.emit.call_args_list if call.args[1]=='cancelled')
        self.assertIs(terminal.args[0],context)
        self.assertTrue(terminal.kwargs['evidence']['stop_confirmed'])
        self.assertEqual(terminal.kwargs['evidence']['stop_receipt']['sim_time'],8.74)

    def test_policy_wait_retains_stop_uncertainty_without_reclassifying_it_as_prediction_failure(self):
        owner=self.owner();owner.runtime.request.return_value=dict(stopped=False)
        owner.snapshot=Mock(return_value=dict(policy=dict(status='ready')))
        owner._stop_failed_policy=Mock()
        with self.assertRaises(ResidentStopUnconfirmed):owner.control(self.command())
        with self.assertRaises(ResidentStopUnconfirmed) as caught:owner._wait_policy_outcome(owner.context,owner.runtime)
        self.assertIs(caught.exception.evidence['stop_confirmed'],False)
        owner._stop_failed_policy.assert_not_called()
        owner.runtime.request.assert_called_once_with('studio/stop',{})

    def test_training_cancellation_keeps_job_protocol_and_stale_control_cannot_stop_new_generation(self):
        owner=self.owner('train_rl');owner.runtime.jobs.process=object();owner.runtime.running=False
        owner.control(self.command())
        owner.runtime.request.assert_called_once_with('job/cancel',{})
        self.assertIsNone(owner.cancel_receipt)
        owner=self.owner()
        with self.assertRaisesRegex(ValueError,'retired'):owner.control(self.command(6))
        owner.runtime.request.assert_not_called();self.assertFalse(owner.cancel.is_set())


class NativeModelUnloading(unittest.TestCase):
    def fixture(self,role='rl'):
        ref=dict(id='native-model',version=2)
        owner=Owner.__new__(Owner);owner.role=role;owner.model_ref=ref;owner.model=dict(meta=dict(reference=ref))
        owner.emit=Mock();owner.snapshot=Mock(return_value=dict(module_operation=dict(phase='completed')))
        owner.runtime=SimpleNamespace(running=True,modules=SimpleNamespace(active=object(),session=object(),future=None),request=Mock(return_value=dict(ok=True)))
        context=dict(request=dict(operation='unload_model',model=ref,parameters={}),resources={})
        return owner,context,ref

    def test_native_routes_wait_for_actual_resource_release_before_emitting_unloaded(self):
        owner,context,ref=self.fixture();runtime=owner.runtime
        def wait(predicate,**options):
            self.assertEqual(options['timeout'],30)
            self.assertFalse(predicate())
            self.assertEqual(owner.model_ref,ref);owner.emit.assert_not_called()
            runtime.running=False;runtime.modules.active=None;runtime.modules.session=None;runtime.modules.future=object()
            self.assertFalse(predicate())
            runtime.modules.future=None;self.assertTrue(predicate())
        owner.wait=Mock(side_effect=wait)
        owner.execute(context)
        self.assertEqual([call.args[0] for call in runtime.request.call_args_list],['module/pause','module/unload'])
        owner.wait.assert_called_once();self.assertIsNone(owner.model_ref);self.assertIsNone(owner.model)
        owner.emit.assert_called_once_with(context,'unloaded',scene=False,model=ref)

    def test_rejected_ack_exception_failed_operation_and_wait_timeout_keep_model_reference(self):
        for failure in ('ack','pause_exception','unload_exception','operation_failed','timeout'):
            with self.subTest(failure=failure):
                owner,context,ref=self.fixture();model=owner.model
                if failure=='ack':owner.runtime.request.side_effect=[dict(ok=True),dict(ok=False,error='release refused')]
                elif failure=='pause_exception':owner.runtime.request.side_effect=RuntimeError('pause refused')
                elif failure=='unload_exception':owner.runtime.request.side_effect=[dict(ok=True),RuntimeError('unload refused')]
                elif failure=='operation_failed':owner.snapshot.return_value=dict(module_operation=dict(phase='failed',error='release failed'))
                def wait(predicate,**_):
                    if failure=='timeout':raise TimeoutError('release not confirmed')
                    return predicate()
                owner.wait=Mock(side_effect=wait)
                with self.assertRaises((RuntimeError,TimeoutError)):owner.execute(context)
                self.assertEqual(owner.model_ref,ref);self.assertIs(owner.model,model);owner.emit.assert_not_called()

    def test_manipulation_keeps_original_unload_routes(self):
        owner,context,ref=self.fixture('manipulation');owner.wait=Mock()
        owner.execute(context)
        self.assertEqual([call.args[0] for call in owner.runtime.request.call_args_list],['policy/stop','workflow/model/unload'])
        owner.wait.assert_not_called();owner.emit.assert_called_once_with(context,'unloaded',scene=False,model=ref)


class ImportedNativeModelDescriptions(unittest.TestCase):
    def load_fixture(self,root,runner,description,*,present=True):
        """Exercise Owner's load adapter; native execution stays mocked."""
        checkpoint=root/runner/'policy.safetensors';checkpoint.parent.mkdir(parents=True)
        checkpoint.write_bytes(b'CPU fixture; never execute these bytes')
        checkpoint.with_suffix('.json').write_text(json.dumps(dict(runner=runner)),encoding='utf-8')
        reference=dict(id=runner,version=1)
        meta=dict(reference=reference,name='Imported '+runner)
        if present:meta['description']=description
        model=dict(meta=meta,path=str(checkpoint))
        owner=Owner.__new__(Owner);owner.role='rl';owner.model_ref=None;owner.model=None
        owner._ensure_scene=Mock();owner.emit=Mock()
        state={}
        def request(operation,arguments):
            if operation in ('module/import','module/load'):
                kind=operation.split('/')[1]
                state['module_operation']=dict(id=kind,kind=kind,phase='completed')
                if kind=='load':state['module_session']=dict(id=arguments['id'],phase='ready')
                return dict(operation_id=kind)
        registry=SimpleNamespace(list=lambda:[])
        owner.runtime=SimpleNamespace(root=root/'runtime',modules=SimpleNamespace(future=None,registry=registry),request=Mock(side_effect=request))
        owner.snapshot=lambda:copy.deepcopy(state)
        owner.wait=lambda predicate,**_:predicate()
        context=dict(request=dict(operation='load_model',model=reference,parameters={}),
            resources=dict(models={runner+'@1':model}))
        return owner,model,context

    def strict_export(self,config):
        # Keep the actual package text contract at this adapter boundary. No
        # inference engine, weight conversion or package contract is relaxed.
        from task_packages import _text
        _text(config['title'],'title',200)
        _text(config['description'],'description',2000)
        return dict(package=str(Path(config['output'])/'task-package.zip'))

    def test_imported_stand_and_walk_descriptions_load_with_only_optional_text_falling_back(self):
        from native_ppo_profiles import STAND23,WALK23
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests/model-description';scratch.mkdir(parents=True,exist_ok=True)
        for runner in (STAND23,WALK23):
            for present,description in ((True,''),(True,' \t\n'),(False,None),(True,None),(True,'Measured scope stays unchanged.')):
                with self.subTest(runner=runner,present=present,description=description),tempfile.TemporaryDirectory(dir=scratch) as directory:
                    owner,model,context=self.load_fixture(Path(directory),runner,description,present=present)
                    original=copy.deepcopy(model)
                    with patch('task_packages.export_task_package',side_effect=self.strict_export) as export:
                        success,evidence,message=owner.execute(context)
                    passed=export.call_args.args[0]
                    expected=description if isinstance(description,str) and description.strip() else model['meta']['name']
                    self.assertEqual(passed['description'],expected)
                    self.assertEqual(passed['checkpoint'],model['path'])
                    self.assertEqual(model,original)
                    self.assertEqual(Path(model['path']).read_bytes(),b'CPU fixture; never execute these bytes')
                    self.assertEqual([call.args[0] for call in owner.runtime.request.call_args_list],['module/import','module/enable','module/load'])
                    self.assertEqual(owner.model_ref,model['meta']['reference'])
                    self.assertEqual(owner.emit.call_args.args[1],'model_loaded')
                    self.assertIsNone(success)
                    self.assertEqual(evidence['provider'],'native')
                    self.assertIn('no execution started',message)

    def test_nonempty_invalid_description_still_fails_before_module_import(self):
        from native_ppo_profiles import STAND23,WALK23
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests/model-description';scratch.mkdir(parents=True,exist_ok=True)
        for runner in (STAND23,WALK23):
            for description in (False,17,'invalid\x00text','x'*2001):
                with self.subTest(runner=runner,description=repr(description)[:40]),tempfile.TemporaryDirectory(dir=scratch) as directory:
                    owner,_,context=self.load_fixture(Path(directory),runner,description)
                    with patch('task_packages.export_task_package',side_effect=self.strict_export):
                        with self.assertRaisesRegex(ValueError,'Invalid description'):owner.execute(context)
                    owner.runtime.request.assert_not_called();owner.emit.assert_not_called()
                    self.assertIsNone(owner.model_ref)


class FailureEvidence(unittest.TestCase):
    def test_terminal_exception_preserves_evidence_without_starting_runtime(self):
        for error_type,event in ((RuntimeError,'failed'),(InterruptedError,'cancelled')):
            for supplied in (False,True):
                with self.subTest(error_type=error_type,supplied=supplied):
                    owner=Owner.__new__(Owner)
                    owner.stop=threading.Event();owner.cancel=threading.Event()
                    owner.work=queue.Queue();owner.context_lock=threading.Lock()
                    context=dict(request_id='job',job_id='job',generation=1)
                    owner.work.put(context);owner.emit=Mock()
                    error=error_type('CPU fixture error')
                    evidence=dict(stop_confirmed=False,trace=[dict(result=dict(success=False))],
                        transport_evidence_dir='fixture/trace',session_path='fixture/session.json')
                    if supplied:error.evidence=evidence
                    def fail(_):
                        owner.stop.set()
                        raise error
                    owner.execute=fail
                    with patch('studio_runtime.traceback.print_exc'):
                        owner._execute_loop()
                    terminal=owner.emit.call_args
                    self.assertEqual(terminal.args,(context,event))
                    self.assertEqual(terminal.kwargs['evidence'],evidence if supplied else {})
                    self.assertIsNone(owner.active)


class AdvancementGuards(unittest.TestCase):
    def test_one_prediction_per_control_tick_and_resume_generation(self):
        session=clocked_session_type().__new__(clocked_session_type())
        session._generation=0
        with patch('policy_session.PolicySession.submit',return_value=True) as submit:
            self.assertTrue(session.submit(dict(sequence=0)))
            self.assertFalse(session.submit(dict(sequence=0)))
            self.assertTrue(session.submit(dict(sequence=5)))
            session._generation=1
            self.assertTrue(session.submit(dict(sequence=5)))
            self.assertEqual(submit.call_count,3)

    def owner(self,running,pending):
        owner=StudioRuntime.__new__(StudioRuntime)
        owner.running=running;owner.policy=SimpleNamespace(status='loading' if pending else 'ready',pending=pending)
        return owner

    def test_loading_does_not_freeze_independent_world(self):
        owner=self.owner(False,True)
        with patch('runtime.Runtime.can_advance_simulation',return_value=True) as normal:
            self.assertTrue(owner.can_advance_simulation());normal.assert_called_once()

    def test_active_inference_freezes_clock(self):
        owner=self.owner(True,True)
        with patch('runtime.Runtime.can_advance_simulation',return_value=True) as normal:
            self.assertFalse(owner.can_advance_simulation());normal.assert_not_called()

    def test_ready_active_policy_uses_engine_admission(self):
        owner=self.owner(True,False)
        with patch('runtime.Runtime.can_advance_simulation',return_value=True) as normal:
            self.assertTrue(owner.can_advance_simulation());normal.assert_called_once()


class ProviderScope(unittest.TestCase):
    def test_diagnostic_scope_cannot_be_silently_promoted(self):
        manifest=dict(diagnostic_only=True,sampling_scope=dict(kind='single-training-episode-overfit',episode_ids=['original'],frame_count=123))
        with self.assertRaisesRegex(ValueError,'fixed_example_mode'):diagnostic_request(manifest,{})
        with self.assertRaisesRegex(ValueError,'episode'):diagnostic_request(manifest,dict(fixed_example_mode=True,diagnostic_episode='other'))
        original=copy.deepcopy(manifest)
        self.assertEqual(diagnostic_request(manifest,dict(fixed_example_mode=True,diagnostic_episode='original')),manifest['sampling_scope'])
        self.assertEqual(manifest,original)

    def test_declared_scope_requires_diagnostic_flag(self):
        with self.assertRaisesRegex(ValueError,'diagnostic_only'):
            diagnostic_request(dict(sampling_scope=dict(kind='single-training-episode-overfit')),dict(fixed_example_mode=True))

    def test_provider_accepts_distinct_input_output_dimensions(self):
        # Isolated fixtures only; no user path participates in mutation tests.
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            root=Path(directory)
            manifest=dict(schema='dorobot.studio-act.v1',language_conditioned=False,action_names=['a','b'],robot_contract=dict(action_names=['a','b']),cameras=['head'])
            config=dict(type='act',input_features={'observation.state':dict(shape=[7]),'observation.images.camera1':dict(shape=[3,32,32])},output_features={'action':dict(shape=[2])},chunk_size=10,n_action_steps=2)
            (root/'act-contract.json').write_text(json.dumps(manifest));(root/'config.json').write_text(json.dumps(config))
            actual,_,mapping=contract(root)
            self.assertEqual(actual['action_names'],['a','b']);self.assertEqual(mapping,dict(head='observation.images.camera1'))


class ExecutionGuards(unittest.TestCase):
    def home_runtime(self):
        runtime=StudioRuntime.__new__(StudioRuntime)
        runtime.running=False;runtime.collection=False;runtime.store=SimpleNamespace(active=None)
        runtime.modules=SimpleNamespace(active=None);runtime.native_motion=None;runtime.studio_evaluator=None;runtime.studio_home=None
        runtime.policy=SimpleNamespace(status='ready',pending=True,suspend=Mock())
        runtime.sim=SimpleNamespace(time=9.5,robot_model=SimpleNamespace(controller=[dict(name='joint',home=.2)]),command=Mock(),reset=Mock(),hold=Mock())
        runtime.sim.names=['joint']
        runtime.sim.physics=SimpleNamespace(_closed=False,set_home_gravity_compensation=Mock(return_value=False),
            joint_types={'joint':'revolute'},positions=[.2])
        return runtime

    def test_home_keeps_idle_weights_world_and_clock_and_owns_prediction_admission(self):
        runtime=self.home_runtime();policy=runtime.policy
        runtime._command('studio/home',{})
        self.assertIs(runtime.policy,policy);policy.suspend.assert_called_once()
        self.assertEqual(runtime.sim.time,9.5);runtime.sim.reset.assert_not_called()
        runtime.sim.command.assert_called_once_with(dict(joint=.2))
        self.assertFalse(runtime._policy_controls_simulation())
        with patch('runtime.Runtime.can_advance_simulation',return_value=True):self.assertTrue(runtime.can_advance_simulation())

    def test_active_or_paused_unfinished_policy_must_stop_before_home(self):
        runtime=self.home_runtime();runtime.running=True
        with self.assertRaisesRegex(ValueError,'active controller'):runtime._command('studio/home',{})
        runtime.running=False;runtime.studio_evaluator=object()
        with self.assertRaisesRegex(ValueError,'active controller'):runtime._command('studio/home',{})
        runtime.studio_evaluator=None
        runtime._command('studio/home',{})
        runtime.policy.suspend.assert_called_once()

    def test_home_uses_real_session_generation_to_drop_old_prediction_and_reinfer(self):
        runtime=self.home_runtime()
        session=clocked_session_type().__new__(clocked_session_type())
        session._closed=False;session._generation=0;session.status='ready';session.pending=True;session._pending_sequence=7
        session._studio_submitted=(0,7);session._requests=queue.Queue();session._events=queue.Queue()
        session._requests.put(dict(kind='predict',generation=0,value=dict(sequence=7)))
        session._events.put(dict(kind='action',generation=0,sequence=7,action=[999.]))
        session.process=SimpleNamespace(is_alive=lambda:True);session.inference_timeout=60;session.requested_at=time.monotonic()
        runtime.policy=session
        runtime._command('studio/home',{})
        self.assertEqual(session._generation,1);self.assertFalse(session.pending);self.assertTrue(session._requests.empty())
        self.assertIsNone(session.poll())
        runtime.studio_home=None;runtime.running=False
        self.assertTrue(session.submit(dict(sequence=7)))
        request=session._requests.get_nowait()
        self.assertEqual(request['generation'],1);self.assertEqual(request['value']['sequence'],7)
        self.assertEqual(runtime.sim.time,9.5);runtime.sim.reset.assert_not_called()

    def test_home_completion_and_timeout_restore_gravity_scope_and_keep_units(self):
        for completed in (True,False):
            runtime=self.home_runtime();physics=runtime.sim.physics
            runtime.sim.robot_model.controller.append(dict(name='slide',home=.03))
            runtime.sim.names.append('slide');physics.joint_types['slide']='prismatic'
            physics.positions=[.2,.031] if completed else [.23,.031]
            runtime._command('studio/home',{})
            if not completed:runtime.sim.time+=30.
            if completed:
                runtime.native_step();runtime.sim.time+=.31
            runtime.native_step()
            self.assertEqual(runtime.native_result['phase'],'completed' if completed else 'failed')
            self.assertAlmostEqual(runtime.native_result['maximum_prismatic_error_m'],.001)
            self.assertAlmostEqual(runtime.native_result['maximum_angular_error_rad'],0. if completed else .03)
            self.assertNotIn('maximum_joint_error_rad',runtime.native_result)
            self.assertIsNone(runtime.studio_home);self.assertFalse(runtime.running)
            self.assertEqual(physics.set_home_gravity_compensation.call_args_list[-1].args,(False,))
            self.assertIsNotNone(runtime.policy)

    def test_home_stop_scene_and_owner_exception_restore_scope(self):
        for route in ('studio/stop','scene','run_exception'):
            runtime=self.home_runtime();physics=runtime.sim.physics
            runtime._command('studio/home',{})
            if route=='studio/stop':runtime._command(route,{})
            elif route=='scene':
                runtime.workspace='manipulation'
                with patch('runtime.Runtime.create_scene',return_value=object()):runtime.create_scene({})
            else:
                with patch('runtime.Runtime.run',side_effect=RuntimeError('physics failed')):
                    with self.assertRaisesRegex(RuntimeError,'physics failed'):runtime.run()
            self.assertIsNone(runtime.studio_home)
            self.assertEqual(physics.set_home_gravity_compensation.call_args.args,(False,))

    def test_home_rejects_pause_resume_and_cancel_stops_without_resuming_model(self):
        runtime=self.home_runtime();runtime._command('studio/home',{})
        for route in ('pause','run'):
            with patch('runtime.Runtime._command') as inherited:
                with self.assertRaisesRegex(ValueError,'does not support Pause/Resume'):runtime._command(route,{})
                inherited.assert_not_called()
            self.assertIsNotNone(runtime.studio_home);self.assertTrue(runtime.running)
        owner=Owner.__new__(Owner);owner.context=dict(job_id='home-job',generation=1)
        owner.active=owner.context;owner.cancel=threading.Event();owner.emit=Mock()
        runtime.jobs=SimpleNamespace(process=None)
        runtime.request=Mock(side_effect=runtime._command);owner.runtime=runtime
        owner.control(dict(protocol_version=1,job_id='home-job',generation=1,control='cancel'))
        runtime.request.assert_called_once_with('studio/stop',{})
        self.assertIsNone(runtime.studio_home);self.assertTrue(owner.cancel.is_set())
        self.assertFalse(runtime.running);self.assertEqual(runtime.native_result['phase'],'cancelled')

    def test_home_stable_time_uses_actual_clock_and_restarts_after_instability(self):
        runtime=self.home_runtime();runtime.sim.time=0.;runtime._command('studio/home',{})
        runtime.native_step()
        self.assertEqual(runtime.studio_home['stable_seconds'],0.)
        runtime.sim.time=.28;runtime.native_step()
        self.assertEqual(runtime.studio_home['stable_seconds'],.28)
        self.assertEqual(runtime.native_result['phase'],'running')
        runtime.sim.time=.3;runtime.native_step()
        self.assertEqual(runtime.native_result['phase'],'completed')
        self.assertEqual(runtime.native_result['stable_seconds'],.3)
        runtime.sim.time=1.;runtime._command('studio/home',{});runtime.native_step()
        runtime.sim.time=1.2;runtime.native_step()
        runtime.sim.physics.positions=[.23];runtime.sim.time=1.21;runtime.native_step()
        self.assertIsNone(runtime.studio_home['stable_since'])
        self.assertEqual(runtime.studio_home['stable_seconds'],0.)
        runtime.sim.physics.positions=[.2];runtime.sim.time=2.;runtime.native_step()
        runtime.sim.time=2.28;runtime.native_step()
        self.assertEqual(runtime.native_result['phase'],'running')
        runtime.sim.time=2.31;runtime.native_step()
        self.assertEqual(runtime.native_result['phase'],'completed')
        self.assertGreaterEqual(runtime.native_result['stable_seconds'],.3)

    def test_home_command_or_measurement_exception_restores_scope(self):
        runtime=self.home_runtime();physics=runtime.sim.physics
        runtime.sim.command.side_effect=ValueError('bad target')
        with self.assertRaisesRegex(ValueError,'bad target'):runtime._command('studio/home',{})
        self.assertIsNone(runtime.studio_home)
        self.assertEqual(physics.set_home_gravity_compensation.call_args.args,(False,))
        runtime.sim.command.side_effect=None;runtime._command('studio/home',{})
        physics.joint_types={}
        with self.assertRaises(KeyError):runtime.native_step()
        self.assertIsNone(runtime.studio_home);self.assertFalse(runtime.running)

    def test_published_raw_dataset_training_uses_verified_bundle_and_retains_input_receipt(self):
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            root=Path(directory);raw=root/'raw';(raw/'tasks').mkdir(parents=True);(raw/'datasets').mkdir()
            (raw/'tasks/frozen.json').write_text('{}',encoding='utf-8');(raw/'datasets/release-one.json').write_text('{}',encoding='utf-8')
            owner=Owner.__new__(Owner);owner.root=root/'owner';owner.cancel=threading.Event();owner.emit=Mock();owner.publish_model=Mock()
            reference=dict(id='release-one',version=1)
            dataset=dict(meta=dict(reference=reference),task=dict(id='task',version=1),contract={},path=str(raw),validation='validated')
            context=dict(job_id='train-job',request=dict(operation='train_act',dataset=reference,parameters=dict(provider='act',device='auto')),
                resources=dict(datasets={'release-one@1':dataset}))
            receipt=dict(bundle_path=str(root/'immutable-input'),release_id='release-one',dataset_release_sha256='frozen-release')
            with patch('studio_dataset_pipeline.prepare_training_bundle',return_value=receipt) as prepare,patch('studio_training.run_training',return_value=dict(checkpoint=str(root/'checkpoint'),training_step=1)) as train:
                _,result,_=owner.dataset_operation(context)
            self.assertEqual(prepare.call_args.args,(dataset,owner.root/'training-inputs/train-job'))
            self.assertEqual(train.call_args.args[0],receipt['bundle_path'])
            self.assertEqual(train.call_args.args[2]['release_id'],'release-one')
            self.assertEqual(result['input_receipt'],receipt)
            self.assertEqual(owner.publish_model.call_args.kwargs['provenance']['input_receipt'],receipt)
            interrupted=InterruptedError('Optimizer boundary saved');interrupted.evidence=dict(checkpoint_saved=True,training_step=2)
            with patch('studio_dataset_pipeline.prepare_training_bundle',return_value=receipt),patch('studio_training.run_training',side_effect=interrupted):
                with self.assertRaises(InterruptedError) as caught:owner.dataset_operation(context)
            self.assertTrue(caught.exception.evidence['checkpoint_saved'])
            self.assertEqual(caught.exception.evidence['input_receipt'],receipt)

    def failed_prediction_owner(self,operation):
        owner=Owner.__new__(Owner)
        owner.stop=threading.Event();owner.cancel=threading.Event();owner.execution_budget=None;owner.active=None
        owner.role='manipulation';owner.scene_ref=dict(id='scene',version=1);owner.model_ref=dict(id='model',version=1)
        owner.model=dict(path='unused-provider-path');owner.task=dict(id='bound-task')
        owner._ensure_scene=Mock();owner.bind_task=Mock();owner.emit=Mock()
        runtime=SimpleNamespace(policy=SimpleNamespace(status='ready',execution={}),stop=threading.Event(),error=None,studio_outcome=None)
        state=dict(policy=dict(status='ready',error=None))
        owner.snapshot=lambda:copy.deepcopy(state)
        def request(route,payload):
            if route=='studio/policy/run':
                # Load already succeeded. Only prediction at execution fails,
                # with the base Runtime's top-level error deliberately empty.
                runtime.policy.status='failed';state['policy']=dict(status='failed',error='predict dimension mismatch')
                return dict(message='started')
            if route=='studio/stop':return dict(stopped=True)
            raise AssertionError(route)
        runtime.request=Mock(side_effect=request);owner.runtime=runtime
        skill=dict(meta=dict(reference=dict(id='skill',version=1)),enabled=True,definition=dict(id='definition',version=1),model=owner.model_ref)
        task=dict(meta=dict(reference=dict(id='task',version=1)),scene=owner.scene_ref,configuration={})
        resources=dict(skill_instances={'skill@1':skill},skill_definitions={'definition@1':dict(meta=dict(reference=skill['definition']),task=task['meta']['reference'])},tasks={'task@1':task})
        owner.loaded_skills={'skill@1':skill}
        context=dict(request=dict(operation=operation,parameters={},model=owner.model_ref,task=None,skill=skill['meta']['reference']),resources=resources)
        return owner,runtime,context

    def test_prediction_failure_after_load_fails_all_policy_execution_routes_and_stops_control(self):
        for operation in ('run_model','test_model','invoke_skill'):
            with self.subTest(operation=operation):
                owner,runtime,context=self.failed_prediction_owner(operation)
                with patch('studio_models.identify',return_value=('act',{})):
                    with self.assertRaisesRegex(RuntimeError,'predict dimension mismatch'):owner.execute(context)
                self.assertEqual([call.args[0] for call in runtime.request.call_args_list],['studio/policy/run','studio/stop'])
                self.assertIsNone(runtime.studio_outcome)

    def test_prediction_failure_fences_worker_when_controller_shutdown_is_unconfirmed(self):
        owner,runtime,context=self.failed_prediction_owner('run_model')
        original=runtime.request.side_effect
        runtime.request.side_effect=lambda route,payload:dict(stopped=False) if route=='studio/stop' else original(route,payload)
        owner._close_runtime=Mock(side_effect=RuntimeError('engine thread still alive'))
        with self.assertRaisesRegex(RuntimeError,'predict dimension mismatch; control stop unconfirmed'):owner.execute(context)
        self.assertTrue(owner.stop.is_set())
        with self.assertRaisesRegex(ValueError,'restart'):owner.submit({})

    def test_stopped_engine_preserves_prediction_detail_and_clears_actual_resident_refs(self):
        owner,runtime,context=self.failed_prediction_owner('run_model')
        runtime.thread=SimpleNamespace(join=Mock(),is_alive=lambda:False)
        original=runtime.request.side_effect
        def request(route,payload):
            result=original(route,payload)
            if route=='studio/policy/run':runtime.stop.set()
            return result
        runtime.request.side_effect=request
        with self.assertRaisesRegex(RuntimeError,'predict dimension mismatch'):owner.execute(context)
        runtime.thread.join.assert_called_once_with(timeout=20)
        self.assertIsNone(owner.runtime);self.assertIsNone(owner.scene_ref);self.assertIsNone(owner.model_ref)
        self.assertEqual(owner.emit.call_args.args[1],'unloaded')
        self.assertEqual(owner.emit.call_args.kwargs,dict(scene=True,model=dict(id='model',version=1)))

    def test_model_batch_executes_each_episode_and_preserves_each_measured_outcome(self):
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            owner,runtime,context=self.failed_prediction_owner('test_model')
            owner.root=Path(directory);context['job_id']='batch-job'
            context['request']['parameters']=dict(episodes=7,seed=100,reset_before_test=True)
            def request(route,payload):
                self.assertEqual(route,'studio/policy/run')
                runtime.studio_outcome=dict(success=payload['index']%2==0,measured_index=payload['index'])
                return dict(message='started')
            runtime.request=Mock(side_effect=request)
            success,evidence,_=owner.execute(context)
            self.assertFalse(success);self.assertEqual(evidence['completed_episodes'],7)
            self.assertEqual(evidence['success_rate'],4/7)
            self.assertEqual(evidence['initialization'],'explicit-reset-each-episode')
            payloads=[call.args[1] for call in runtime.request.call_args_list]
            self.assertEqual([value['index'] for value in payloads],list(range(7)))
            self.assertEqual([value['seed'] for value in payloads],list(range(100,107)))
            self.assertTrue(all(value['reset_before_test'] is True for value in payloads))
            for trial in evidence['trials']:
                saved=json.loads(Path(trial['record_path']).read_text(encoding='utf-8'))
                self.assertEqual(saved['assessment'],trial['assessment'])

    def test_batch_and_scope_guards_reject_before_any_policy_command(self):
        cases=[(dict(episodes=7),'explicit reset_before_test'),
            (dict(episodes=True),'integer'),(dict(episodes=2,reset_before_test=True,seed=2**32-1),'uint32'),
            (dict(timeout_sim_s=30),'Task.conditions')]
        for parameters,message in cases:
            with self.subTest(parameters=parameters):
                owner,runtime,context=self.failed_prediction_owner('test_model');context['request']['parameters']=parameters
                with self.assertRaisesRegex(ValueError,message):owner.execute(context)
                runtime.request.assert_not_called()
        owner,runtime,context=self.failed_prediction_owner('test_model');runtime.policy.execution['diagnostic_only']=True
        context['request']['parameters']=dict(episodes=2,reset_before_test=True)
        with self.assertRaisesRegex(ValueError,'Single-episode'):owner.execute(context)
        runtime.request.assert_not_called()
        owner,runtime,context=self.failed_prediction_owner('invoke_skill')
        context['request']['parameters']=dict(reset_before_test=True)
        with patch('studio_models.identify',return_value=('act',{})):
            with self.assertRaisesRegex(ValueError,'current world'):owner.execute(context)
        runtime.request.assert_not_called()

    def test_current_world_evaluation_keeps_clock_and_passes_derived_gates(self):
        owner=StudioRuntime.__new__(StudioRuntime)
        owner.policy=SimpleNamespace(status='ready',execution={},suspend=Mock())
        owner.running=False;owner.collection=False;owner.store=SimpleNamespace(active=None)
        owner.sim=SimpleNamespace(time=9.5,sequence=475,reset=Mock())
        task=dict(workflow=dict(success=dict(timeout_seconds=30.,tolerance_m=.030,min_lift_m=.035,hold_seconds=.3,max_penetration_m=.002)))
        context=dict(initial_sim_time=9.5,initial_sequence=475)
        with patch('grasp_task.observation_context',return_value=context),patch('grasp_task.GraspEvaluator') as evaluator,patch('grasp_task.setup_episode') as reset:
            owner._command('studio/policy/run',dict(task=task,assembly_skill=True))
            evaluator.assert_called_once_with(task,context)
            reset.assert_not_called();owner.sim.reset.assert_not_called()
            self.assertEqual(owner.sim.time,9.5)
            self.assertEqual(evaluator.call_args.args[0]['workflow']['success']['timeout_seconds'],30.)
            self.assertEqual(evaluator.call_args.args[0]['workflow']['success']['tolerance_m'],.03)

    def test_capture_and_model_bindings_preserve_same_static_task_version(self):
        from physics_contract import physics_contract
        owner=Owner.__new__(Owner);owner.model_ref=None
        bindings={}
        def bind(operation,payload):
            task=payload['task'];key=task['id']
            if key in bindings and bindings[key]!=task:raise ValueError('immutable binding changed')
            bindings[key]=copy.deepcopy(task)
        simulation=SimpleNamespace(environment_contract={},scene_description=SimpleNamespace(observation_profile='nexus-balanced-rgbd-v3'),state=lambda:dict(physics_contract=physics_contract()))
        owner.runtime=SimpleNamespace(sim=simulation,request=bind)
        task=dict(meta=dict(reference=dict(id='task',version=1),name='Task',description='Demonstrate'),configuration=dict(template_id='freeform'),
            conditions=dict(timeout_sim_s=30.,xy_tolerance_mm=30.,minimum_lift_mm=35.,continuous_stable_s=.3,maximum_penetration_mm=2.))
        context=dict(request=dict(model=dict(id='model',version=1)))
        with patch('robot_contracts.simulation_contract',return_value={}):
            captured=owner.bind_task(context,task)
        manifest=dict(task=copy.deepcopy(captured),training_step=100)
        model=owner.bind_task(context,task,model_manifest=manifest)
        self.assertNotEqual(captured['id'],model['id'])
        self.assertEqual(bindings[captured['id']],captured)
        self.assertEqual(model['studio_source_ref'],captured['studio_source_ref'])
        newer=owner.bind_task(dict(request=dict(model=dict(id='model',version=2))),task,model_manifest=manifest)
        self.assertNotEqual(model['id'],newer['id'])

    def test_independent_act_training_cancel_has_no_scene_dependency(self):
        owner=Owner.__new__(Owner)
        owner.context=dict(job_id='act-training',generation=7,request_id='training-request')
        owner.active=owner.context;owner.runtime=None;owner.cancel=threading.Event();owner.emit=Mock()
        command=dict(command='control',protocol_version=1,request_id='cancel-request',job_id='act-training',generation=7,control='cancel')
        owner.control(command)
        self.assertTrue(owner.cancel.is_set())
        self.assertEqual(owner.emit.call_args.args[1],'progress')

    def test_cancel_cannot_target_another_job_generation(self):
        owner=Owner.__new__(Owner)
        owner.context=dict(job_id='act-training',generation=7,request_id='training-request')
        owner.active=owner.context;owner.runtime=None;owner.cancel=threading.Event();owner.emit=Mock()
        command=dict(command='control',protocol_version=1,request_id='cancel-request',job_id='other-job',generation=7,control='cancel')
        with self.assertRaisesRegex(ValueError,'retired'):owner.control(command)
        self.assertFalse(owner.cancel.is_set());owner.emit.assert_not_called()

    def test_assembly_never_calls_reset_setup(self):
        owner=StudioRuntime.__new__(StudioRuntime)
        owner.policy=SimpleNamespace(status='ready',execution={},suspend=Mock())
        owner.running=False;owner.collection=False;owner.store=SimpleNamespace(active=None)
        with patch('grasp_task.setup_episode') as reset:
            with self.assertRaisesRegex(ValueError,'implicitly reset'):
                owner._command('studio/policy/run',dict(task={},reset_before_test=True,assembly_skill=True))
            reset.assert_not_called();owner.policy.suspend.assert_not_called()

    def test_execution_cannot_implicitly_load_scene(self):
        owner=Owner.__new__(Owner);owner.scene_ref={'id':'other','version':1};owner.runtime=object();owner.load_scene=Mock()
        with self.assertRaisesRegex(ValueError,'Explicitly load'):
            owner._ensure_scene(dict(resources={}),dict(operation='invoke_skill',scene={'id':'selected','version':1}))
        owner.load_scene.assert_not_called()


if __name__=='__main__':unittest.main()
