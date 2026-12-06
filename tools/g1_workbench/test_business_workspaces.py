import copy
import threading
import tempfile
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch,MagicMock

from assets import ROOT
from business_workspaces import RuntimeSessions,guard_command,guard_runner,route_path,read_workspace_metadata,workspace_info
from environment_catalog import load_environment,UR3_HAND_E_BLOCKS
from scene_runtime import Scenes


class WorkspaceIsolation(unittest.TestCase):
    def test_service_health_and_stop_do_not_construct_or_route_through_primary(self):
        from runtime import http_handler
        from io import BytesIO
        from email.message import Message
        sessions=RuntimeSessions(ROOT/'tmp/workspace-test',4781,factory=MagicMock(),identity={'pid':14})
        handler=http_handler(lambda:sessions)
        headers=Message();request=SimpleNamespace(path='/api/health',headers=headers,send=MagicMock(),reject=MagicMock())
        handler.do_GET(request)
        self.assertEqual(request.send.call_args.args[0]['service_phase'],'accepting')
        headers['Host']='127.0.0.1:4781';headers['Content-Type']='application/json';headers['Content-Length']='2'
        request.path='/api/shutdown';request.rfile=BytesIO(b'{}');request.server=SimpleNamespace(server_address=('127.0.0.1',4781))
        handler.do_POST(request)
        self.assertTrue(sessions.stop.is_set());sessions.factory.assert_not_called();request.reject.assert_not_called()

    def test_shutdown_signals_running_rl_during_another_scope_construction_and_joins_both(self):
        from concurrent.futures import ThreadPoolExecutor
        entered=threading.Event();allow=threading.Event()
        def factory(root,port,workspace,**kw):
            if workspace=='manipulation':
                entered.set()
                if not allow.wait(3):raise AssertionError('test barrier')
            thread=MagicMock();thread.is_alive.return_value=False
            return SimpleNamespace(snapshot={'phase':'paused'},stop=threading.Event(),thread=thread)
        sessions=RuntimeSessions(ROOT/'tmp/workspace-test',4781,factory=factory,identity={'pid':42})
        rl=sessions.resolve('rl')
        with ThreadPoolExecutor(max_workers=2) as pool:
            pending=pool.submit(sessions.resolve,'manipulation')
            self.assertTrue(entered.wait(1));done=pool.submit(sessions.close)
            try:
                self.assertTrue(rl.stop.wait(1));self.assertFalse(done.done())
                self.assertEqual(sessions.health()['service_phase'],'stopping')
            finally:allow.set()
            with self.assertRaisesRegex(ValueError,'shutting down'):pending.result(timeout=1)
            done.result(timeout=1);manipulation=sessions.sessions['manipulation']
        self.assertTrue(manipulation.stop.is_set())
        for owner in (manipulation,rl):owner.thread.join.assert_called_once()

    def test_workspace_profile_ids_match_catalogue_without_claiming_every_profile_ready(self):
        from robot_profiles import G1_ID,G1_23_ID,UR3_ID,UR3_HAND_E_ID
        declared=workspace_info('manipulation')['robot_profiles']
        self.assertEqual(declared,[G1_ID,G1_23_ID,UR3_ID,UR3_HAND_E_ID])
        empty=dict(tasks=[],episodes=[],jobs=[],workflow={'models':[]})
        with patch('metadata_inventory.read_metadata',return_value=empty),patch('robot_profiles._prepared_custom_23',return_value=True),patch('robot_profiles._prepared_ur3',return_value=False), \
             patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Explicit unpublished Hand-E asset fixture')):
            snapshot=read_workspace_metadata('metadata-only','manipulation')
        profiles=snapshot['workflow']['robot_profiles']
        self.assertEqual([item['id'] for item in profiles],declared)
        ur3=next(item for item in profiles if item['id']==UR3_ID)
        self.assertFalse(ur3['available']);self.assertEqual(ur3['status'],'preparing')
        hand_e=next(item for item in profiles if item['id']==UR3_HAND_E_ID)
        self.assertFalse(hand_e['available']);self.assertEqual(hand_e['status'],'preparing')
        self.assertEqual(workspace_info('rl')['robot_profiles'],['zealot-g1-reference25','zealot-g1-walk23','zealot-g1-walk23-straight','zealot-g1-stand23'])
        self.assertEqual(workspace_info('showcase')['robot_profiles'],[])

    def test_setup_does_not_change_active_configuration_before_scene_completion(self):
        from workflow_runtime import Workflows
        from robot_profiles import G1_ID,UR3_ID
        from scene_profiles import DEFAULT_SENSOR_PROFILE,RGBD_V2_SENSOR_PROFILE,observation_contract
        owner=SimpleNamespace(workspace='manipulation',sim=SimpleNamespace(environment_contract={'id':'g1-nearbench-blocks'}),
            scenes=SimpleNamespace(command=MagicMock(return_value={'operation':{'id':'scene-test','phase':'queued'}})))
        flow=Workflows.__new__(Workflows);flow.runtime=owner;flow.pending_setup=None;flow.pending_model=None
        with self.assertRaises(ValueError):flow.command('workflow/setup',dict(robot_profile_id=UR3_ID,workstation_id='blocks'))
        owner.scenes.command.assert_not_called()
        result=flow.command('workflow/setup',dict(robot_profile_id=G1_ID,workstation_id='screw'))
        owner.scenes.command.assert_called_once_with('scene/load',{'id':'workcell-screw-safe-v2','observation_profile':DEFAULT_SENSOR_PROFILE,'robot_profile_id':G1_ID})
        self.assertEqual(owner.sim.environment_contract['id'],'g1-nearbench-blocks')
        self.assertEqual(flow.operation['phase'],'preparing');self.assertEqual(result['operation']['phase'],'queued')
        # Saved v2 tasks still enter the load queue with their frozen profile.
        self.assertEqual(observation_contract(RGBD_V2_SENSOR_PROFILE)['visual_revision'],
            '5bc754dbf5f1c6cb9f24e735d6bc9d361419f1c481eba4be46f902c48021560f')
        scenes=Scenes.__new__(Scenes);scenes.runtime=owner
        scenes.catalog=[dict(id='workcell-screw-safe-v2')];scenes.allowed=lambda:(True,'')
        legacy=scenes.command('scene/load',dict(id='workcell-screw-safe-v2',
            observation_profile=RGBD_V2_SENSOR_PROFILE,robot_profile_id=G1_ID))
        self.assertEqual(legacy['operation']['observation_profile'],RGBD_V2_SENSOR_PROFILE)
        self.assertEqual(scenes.pending_profile,RGBD_V2_SENSOR_PROFILE)
        self.assertEqual(owner.sim.environment_contract['id'],'g1-nearbench-blocks')

    def test_each_root_has_only_its_scenes_and_workbenches_do_not_claim_missing_solvers(self):
        from workcell_catalog import catalogue
        for role,expected in [('rl',{'flat'}),('showcase',{'workshop-four-stations','workshop-four-stations-realistic'}),
            ('manipulation',{'flat','g1-nearbench-blocks',UR3_HAND_E_BLOCKS,'workcell-garment','workcell-screw','workcell-weighing','workcell-garment-safe-v2','workcell-screw-safe-v2','workcell-weighing-safe-v2'})]:
            scenes=Scenes(SimpleNamespace(root=ROOT/'tmp/workspace-test-never-created',workspace=role))
            self.assertEqual({item['id'] for item in scenes.catalog},expected)
            for identifier in expected:load_environment(identifier)
        for cell in catalogue()[1:]:
            document=load_environment(cell['environment_id'])
            self.assertEqual(len(document['stations']),1)
            self.assertNotIn('contact-pick-place',cell['capabilities'])
            self.assertEqual(document['stations'][0]['capabilities']['task-controller']['status'],'not_integrated')

    def test_one_owner_per_scope_even_with_concurrent_requests_and_clean_shutdown(self):
        created=[]
        def factory(root,port,**kwargs):
            value=SimpleNamespace(root=root,stop=threading.Event(),thread=MagicMock(),**kwargs)
            value.thread.is_alive.return_value=False
            created.append(value);return value
        registry=RuntimeSessions(ROOT/'tmp/workspace-test',4781,factory=factory,identity={'pid':14})
        self.assertEqual(registry.health()['workspaces']['rl']['phase'],'not_loaded')
        self.assertEqual(created,[])
        workers=[threading.Thread(target=lambda:registry.resolve('rl')) for _ in range(8)]
        for worker in workers:worker.start()
        for worker in workers:worker.join()
        self.assertEqual(len(created),1)
        rl,path=route_path('/api/workspaces/rl/state',registry)
        self.assertIs(rl,created[0]);self.assertEqual(path,'/api/state')
        primary,_=route_path('/api/state',registry)
        self.assertNotEqual(rl.root,primary.root)
        registry.close()
        for owner in created:self.assertTrue(owner.stop.is_set());owner.thread.join.assert_called_once()
        with self.assertRaises(ValueError):registry.resolve('rl')

    def test_denied_manipulation_does_not_delay_rl_showcase_or_health_and_explicit_setup_recovers(self):
        from concurrent.futures import ThreadPoolExecutor
        from robot_profiles import G1_ID,G1_23_ID
        from business_workspaces import WorkspaceConflict
        entered=threading.Event();release=threading.Event();calls=[]
        def factory(root,port,workspace,**kw):
            selection=kw.get('initial_selection')
            calls.append((workspace,selection))
            if workspace=='manipulation' and not selection:
                entered.set()
                if not release.wait(3):raise TimeoutError('test barrier')
                denied=PermissionError(13,'Access denied','fixture/assembly.json')
                denied.requested_robot_profile_id=G1_23_ID
                denied.requested_environment_id='flat'
                raise denied
            thread=MagicMock();thread.is_alive.return_value=False
            return SimpleNamespace(snapshot={'phase':'paused'},stop=threading.Event(),thread=thread)
        with patch('robot_profiles._get_profile',side_effect=lambda i:{'id':i,'available':True}),patch('workcell_catalog.catalogue',return_value=[]),ThreadPoolExecutor(max_workers=10) as pool:
            sessions=RuntimeSessions(ROOT/'tmp/workspace-test',4781,factory=factory,identity={'pid':14,'schema':'dorobot.g1-runtime.v1'})
            pending=pool.submit(sessions.resolve,'manipulation');self.assertTrue(entered.wait(1))
            try:
                self.assertEqual(sessions.health()['workspaces']['manipulation']['phase'],'loading')
                futures=[pool.submit(sessions.resolve,'rl') for _ in range(8)]
                self.assertEqual(len({id(f.result(timeout=1)) for f in futures}),1)
                self.assertEqual(pool.submit(sessions.resolve,'showcase').result(timeout=1).snapshot['phase'],'paused')
            finally:release.set()
            blocked=pending.result(timeout=1)
            for _ in range(3):self.assertIs(sessions.resolve('manipulation'),blocked)
            s=blocked.snapshot
            self.assertEqual((s['phase'],s['startup']['error']['code'],s['startup']['error']['path']),('unloaded','access_denied','fixture/assembly.json'))
            self.assertIsNone(s['workflow']['selected_robot_profile_id']);self.assertNotIn('world_from_links',s)
            self.assertFalse(next(p for p in s['workflow']['robot_profiles'] if p['id']==G1_23_ID)['available'])
            with self.assertRaises(WorkspaceConflict):blocked.request('run',{})
            with patch('workcell_catalog.resolve',return_value={'available':True,'environment_id':'flat'}):
                op=blocked.request('workflow/setup',{'robot_profile_id':G1_ID,'workstation_id':'blocks'})['operation']
            self.assertEqual(op['phase'],'queued')
            self.assertEqual(calls[-1][1]['robot_profile_id'],G1_ID)
            self.assertEqual(sessions.health()['workspaces']['rl']['phase'],'paused')
            with self.assertRaises(WorkspaceConflict):blocked.request('scene/load',{'id':'flat','robot_profile_id':G1_ID})
            sessions.close();self.assertEqual(sessions.health()['service_phase'],'stopping')

    def test_native_recovery_writes_preference_only_after_validated_publication(self):
        from contextlib import redirect_stderr,redirect_stdout
        from io import StringIO
        from runtime import Runtime
        for failing in (False,True):
            with self.subTest(failing=failing):
                r=Runtime.__new__(Runtime);r.workspace='manipulation';r.identity={'pid':24}
                r.stop=threading.Event();r.ready=MagicMock();r.ready.set.side_effect=r.stop.set;r.images={};r.lock=threading.Lock()
                r.jobs=MagicMock();r.modules=MagicMock();r.scenes=MagicMock();r.scenes.operation={}
                from concurrent.futures import Future
                from queue import Queue
                pending=Future();r.queue=Queue();r.queue.put(('run',{},pending))
                if failing:
                    r.inventory=MagicMock();r.inventory.close.return_value=False
                r.scenes.initial={'id':'flat'};r.scenes.initial_robot_profile_id='requested'
                r.initial_selection={'id':'flat','robot_profile_id':'requested','observation_profile':'camera'}
                candidate=MagicMock();candidate.environment_contract={'id':'flat'};candidate.scene_description.observation_profile='camera'
                candidate.prepare.return_value={'seconds':.01}
                calls=[]
                if failing:candidate.prepare.side_effect=ValueError('native prepare failed')
                r.create_scene=MagicMock(return_value=candidate);r.publish=lambda:calls.append('publish')
                with patch('robot_contracts.simulation_contract',return_value={'profile_id':'requested'}),patch('environment_catalog.environment_contract',return_value={'id':'flat'}),patch('runtime.atomic_json',side_effect=lambda p,v:calls.append(v)),redirect_stdout(StringIO()),redirect_stderr(StringIO()):
                    r.run()
                candidate.close.assert_called_once()
                self.assertTrue(pending.done());self.assertIsInstance(pending.exception(),ValueError)
                r.modules.close.assert_called_once();r.jobs.close.assert_called_once()
                if failing:
                    self.assertEqual(calls,[]);self.assertEqual(r.snapshot['phase'],'failed')
                    self.assertIn('inventory',r.cleanup_errors[0])
                    self.assertEqual(r.snapshot['startup']['requested_robot_profile_id'],'requested')
                else:self.assertEqual(calls,['publish',{'id':'flat','robot_profile_id':'requested'}],getattr(r,'error',''))

    def test_wrong_business_commands_cannot_cross_roots(self):
        for op in ('run','home','collection/start','workflow/batch/create','workflow/model/load','orchestration/dispatch'):
            with self.subTest(op=op),self.assertRaises(ValueError):guard_command('showcase',op,{})
        for op in ('collection/start','agent/start','workflow/task/save','control','orchestration/execute'):
            with self.subTest(op=op),self.assertRaises(ValueError):guard_command('rl',op,{})
        for op in ('job/start','workflow/batch/create'):
            with self.assertRaises(ValueError):guard_command('rl',op,{'kind':'vla_train'})
            with self.assertRaises(ValueError):guard_command('manipulation',op,{'kind':'locomotion_train'})
        payload={'kind':'locomotion_train','config':{'seed':1}}
        actual=guard_command('rl','workflow/batch/create',payload)
        self.assertEqual(actual['config']['backend'],'zealot-nexus');self.assertNotIn('backend',payload['config'])
        for role,runner in (('rl','smolvla'),('manipulation','zealot-g1-reference25'),('showcase','smolvla')):
            with self.assertRaises(ValueError):guard_runner(role,runner)

    def test_historical_rl_models_are_read_only_and_do_not_replace_new_models(self):
        new=dict(tasks=[],episodes=[],jobs=[{'id':'same','kind':'locomotion_train'}],workflow={'models':[{'id':'same-final','family':'rl','runner':'zealot-g1-reference25'}]})
        old=dict(tasks=[{'id':'arm'}],episodes=[{'id':'ep'}],jobs=[{'id':'same','kind':'locomotion_train'},{'id':'old','kind':'locomotion_test'},{'id':'arm','kind':'vla_test'}],
            workflow={'models':[{'id':'old-final','family':'rl','runner':'zealot-g1-reference25'},{'id':'legacy','family':'rl'},{'id':'arm','family':'vla'}]})
        with patch('metadata_inventory.read_metadata',return_value=copy.deepcopy(new)),patch('business_workspaces.read_legacy_rl_metadata',return_value=copy.deepcopy(old)):
            result=read_workspace_metadata('new','rl','old')
        self.assertEqual([m['id'] for m in result['workflow']['models']],['same-final','old-final','legacy'])
        self.assertTrue(result['workflow']['models'][1]['read_only']);self.assertEqual(result['workflow']['models'][2]['status'],'unavailable')
        self.assertEqual([j['id'] for j in result['jobs']],['same','old']);self.assertEqual(result['tasks'],[])

    def test_preview_has_no_physics_and_rl_only_head_without_manipulation_links(self):
        from workspace_preview import WorkspacePreview
        renderer=MagicMock();renderer.info.return_value={}
        # The legacy 25-axis reference is optional. Exercise the preview boundary
        # with an explicit CPU MJCF fixture, without fetching its source checkout.
        scratch=ROOT/'tmp/pr-split/python/preview-fixtures';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as folder:
            root=Path(folder);asset=root/'zealot/assets/robots/unitree_g1_29dof.xml';asset.parent.mkdir(parents=True)
            bodies=''.join(f'<body name="body_{i}"><joint name="joint_{i}"/></body>' for i in range(25))
            asset.write_text('<mujoco><worldbody><body name="pelvis">'+bodies+'</body></worldbody></mujoco>',encoding='utf-8')
            import numpy as np
            camera=dict(parent='pelvis',position=[0.,0.,0.],rotation=np.eye(3).tolist())
            with patch('zealot_stack.STACK',root),patch('zealot_contract.reference_identity',return_value={'fixture':'cpu-reference-preview'}), \
                 patch('zealot_scene.reference_head_binding',return_value=('pelvis',np.eye(4),camera)):
                preview=WorkspacePreview('rl',load_environment('flat'),renderer_factory=lambda _:renderer)
        state=preview.state();self.assertEqual(state['cameras'],['head']);self.assertFalse(state['physics_started'])
        self.assertEqual(state['state_origin'],'asset-preview');self.assertEqual(len(state['joint_names']),25)
        self.assertFalse(any('finger' in name or 'dex1' in name for name in state['world_from_links']))
        self.assertFalse(hasattr(preview,'physics'));self.assertEqual(preview.environment['objects'],[])
        with self.assertRaises(ValueError):preview.step(.02)
        preview.close();renderer.close.assert_called_once()


if __name__=='__main__':unittest.main()
