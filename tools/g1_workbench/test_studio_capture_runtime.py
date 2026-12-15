"""Studio capture admission and durable completion; no simulated GPU outcomes."""
import copy
import json
from pathlib import Path
import tempfile
import threading
import unittest
from types import SimpleNamespace
from unittest.mock import Mock,patch

from runtime import Runtime
from studio_runtime import Owner,StudioRuntime,document_sha
from studio_capture import prepare_capture_plan
from task_workflows import default_workflow


def source_task():
    return dict(id='native-source',instruction='Pick and place with the left gripper',
        studio_source_ref=dict(id='core-task',version=1),workflow=default_workflow('pick-place-left'))


class CaptureAdmission(unittest.TestCase):
    def runtime(self,source):
        runtime=StudioRuntime.__new__(StudioRuntime)
        runtime.collection=False;runtime.collection_stopping=False;runtime.agent=None;runtime.lease=None
        runtime.store=SimpleNamespace(active=None,task=lambda _:copy.deepcopy(source),episodes=lambda _:[])
        runtime.studio_capture_admission=None
        return runtime

    def test_qualification_uses_only_detached_job_quota_and_original_guard(self):
        source=source_task();before=copy.deepcopy(source);runtime=self.runtime(source)
        prepared=prepare_capture_plan(source,dict(episodes=1),capture_id='capture-a')
        runtime._command('studio/capture/plan',dict(plan=prepared['plan']))
        with patch('robot_profiles.require_capture_scope') as qualify:
            runtime._require_capture_scope(source,dict(id='qualified-scene'),automatic=False)
        actual=qualify.call_args.args[0]
        self.assertEqual(actual['workflow'],prepared['execution_workflow'])
        self.assertEqual(actual['workflow']['success'],source['workflow']['success'])
        self.assertEqual(actual['workflow']['collection']['variation'],source['workflow']['collection']['variation'])
        self.assertEqual(source,before);self.assertEqual(runtime.store.task(source['id']),before)

    def test_only_exact_two_start_commands_consume_admission(self):
        source=source_task();runtime=self.runtime(source)
        prepared=prepare_capture_plan(source,dict(episodes=1),capture_id='capture-a')
        runtime._command('studio/capture/plan',dict(plan=prepared['plan']))
        with patch.object(Runtime,'_command',return_value=dict(message='accepted')) as original:
            for route,payload in prepared['start_commands']:runtime._command(route,payload)
        self.assertEqual(original.call_count,2);self.assertIsNone(runtime.studio_capture_admission)
        runtime._command('studio/capture/plan',dict(plan=prepared['plan']))
        with self.assertRaisesRegex(ValueError,'single-use'):runtime._command('agent/start',dict(episodes=7))
        self.assertIsNone(runtime.studio_capture_admission)

    def test_goal_seed_variation_and_source_hash_cannot_be_requalified_by_self_hashing(self):
        source=source_task()
        for change in ('goal','seed','variation','source'):
            with self.subTest(change=change):
                runtime=self.runtime(source);plan=prepare_capture_plan(source,dict(episodes=1),capture_id='capture-a')['plan']
                if change=='goal':plan['workflow']['success']['side']='right'
                elif change=='seed':plan['workflow']['collection']['seed']+=1
                elif change=='variation':plan['workflow']['collection']['variation']['position_jitter_m']=.2
                else:plan['source_task_sha256']='0'*64
                plan.pop('sha256');plan['sha256']=document_sha(plan)
                with self.assertRaisesRegex(ValueError,'frozen task/current episode baseline'):
                    runtime._command('studio/capture/plan',dict(plan=plan))
                self.assertIsNone(runtime.studio_capture_admission)

    def test_unconnected_manual_or_ui_claimed_external_controller_is_rejected(self):
        source=source_task()
        for method in ('manual','external'):
            runtime=self.runtime(source)
            plan=prepare_capture_plan(source,dict(method=method,episodes=1),capture_id='capture-a',external_controller='ui-claim')['plan']
            with self.assertRaisesRegex(ValueError,'controller'):runtime._command('studio/capture/plan',dict(plan=plan))
            self.assertIsNone(runtime.studio_capture_admission)


class CaptureCompletion(unittest.TestCase):
    def test_requested_one_ignores_history_and_stops_after_new_durable_success(self):
        project=Path(__file__).resolve().parents[2];scratch=project/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            owner=Owner.__new__(Owner);owner.root=Path(directory)/'owner';owner.role='manipulation'
            owner.stop=threading.Event();owner.cancel=threading.Event();owner.execution_budget=None;owner.active=None
            owner._ensure_scene=Mock();owner.model_ref=None;owner.emit=Mock()
            native=source_task();before=copy.deepcopy(native);owner.bind_task=Mock(return_value=native)
            old=[dict(id=f'old-{index}',task=dict(id=native['id']),status='saved',success=True,finished=1.,frames=2,collection_context=dict(position_index=index)) for index in range(5)]
            new=dict(id='new-one',task=dict(id=native['id']),status='saved',success=True,finished=2.,frames=3,collection_context=dict(position_index=0))
            status=dict(collection=False,collection_stopping=False,episode=None,agent=None,sampling=dict(phase='idle'),error=None)
            polls=0
            runtime=SimpleNamespace(root=Path(directory)/'raw',stop=threading.Event(),
                store=SimpleNamespace(episodes=lambda _:copy.deepcopy(old),task=lambda _:copy.deepcopy(native)))
            def snapshot():
                # Cached control flags are deliberately stale. The typed status
                # must prevent a false completion before collection starts.
                return dict(collection=False,controller=None,episodes=copy.deepcopy(old+([new] if polls>=2 else [])))
            owner.snapshot=snapshot;owner.runtime=runtime
            def request(route,payload):
                nonlocal polls
                if route=='studio/capture/plan':return dict(plan=payload['plan'])
                if route=='collection/start':status['collection']=True;return {}
                if route=='agent/start':
                    self.assertEqual(payload['episodes'],1);status['agent']=dict(phase='new');return dict(operation_id='producer-op')
                if route=='studio/capture/status':
                    polls+=1
                    if polls>=2:status['agent']=None
                    return copy.deepcopy(status)
                if route=='agent/result':return dict(task_id=native['id'],phase='completed' if polls>=2 else 'capturing')
                if route=='collection/stop':status['collection']=False;return dict(message='durably stopped')
                raise AssertionError(route)
            runtime.request=Mock(side_effect=request)
            reference=dict(id='core-task',version=1)
            task=dict(meta=dict(reference=reference,name='Task'),contract={})
            context=dict(job_id='capture-one',request=dict(operation='collect',task=reference,parameters=dict(method='agent',episodes=1)),resources=dict(tasks={'core-task@1':task}))
            _,evidence,_=owner.execute(context)
            receipt=evidence['capture_receipt']
            self.assertEqual(receipt['new_successful_episode_ids'],['new-one'])
            self.assertEqual(receipt['plan']['episodes'],1);self.assertTrue(receipt['automatic_stop'])
            self.assertEqual(receipt['plan']['workflow']['collection']['target_episodes'],10)
            self.assertEqual(native,before);self.assertTrue(receipt['source_task_unchanged'])
            routes=[call.args[0] for call in runtime.request.call_args_list]
            self.assertNotIn('workflow/collect/start',routes);self.assertEqual(routes.count('collection/stop'),1)
            self.assertGreaterEqual(polls,3)
            self.assertEqual(next(call.kwargs['dataset']['episodes'] for call in owner.emit.call_args_list if call.args[1]=='dataset'),6)


if __name__=='__main__':unittest.main()
