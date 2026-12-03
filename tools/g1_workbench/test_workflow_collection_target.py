"""Collection admission at the workflow command boundary; no runtime or services."""
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

from task_workflows import default_workflow
from workflow_runtime import Workflows


class CollectionTarget(unittest.TestCase):
    def owner(self, episodes, *, method='agent'):
        workflow=default_workflow('pick-place-left' if method=='agent' else 'freeform')
        workflow['collection'].update(target_episodes=5,method=method)
        task=dict(id='task',workflow=workflow)
        owner=object.__new__(Workflows)
        owner.runtime=SimpleNamespace(store=SimpleNamespace(
            task=Mock(return_value=task),episodes=Mock(return_value=episodes)),
            sim=SimpleNamespace(environment_contract={'id':'fixture'}),
            _command=Mock(return_value={'message':'started'}))
        return owner,task

    def test_completed_automatic_target_never_opens_session_or_acquires_control(self):
        owner,task=self.owner([dict(status='saved',success=True)]*5)
        with patch('robot_profiles.require_capture_scope') as qualify:
            result=owner.command('workflow/collect/start',{'task_id':'task'})
        self.assertEqual(result,dict(message='Target demonstration count already reached; increase the target to collect more'))
        owner.runtime._command.assert_not_called()
        qualify.assert_called_once_with(task,owner.runtime.sim.environment_contract,
            workflow=task['workflow'],automatic=True)

    def test_partial_target_counts_only_saved_successes_and_preserves_retry_options(self):
        episodes=([dict(status='saved',success=True)]*3+
            [dict(status='saved',success=False),dict(status='saved'),
             dict(status='discarded',success=True),dict(status='recording',success=True)])
        for options,stop in (({},False),({'stop_on_failure':True},True)):
            with self.subTest(stop_on_failure=stop):
                owner,task=self.owner(episodes)
                events=Mock()
                events.attach_mock(owner.runtime._command,'command')
                with patch('robot_profiles.require_capture_scope') as qualify:
                    events.attach_mock(qualify,'qualify')
                    result=owner.command('workflow/collect/start',dict(task_id='task',**options))
                self.assertEqual(result,{'message':'started'})
                self.assertEqual(events.mock_calls,[
                    call.qualify(task,owner.runtime.sim.environment_contract,workflow=task['workflow'],automatic=True),
                    call.command('collection/start',{'task_id':'task'}),
                    call.command('agent/start',dict(episodes=2,side='left',
                        seed=task['workflow']['collection']['seed']+len(episodes),
                        workflow=task['workflow'],stop_on_failure=stop))])

    def test_manual_and_external_collection_open_session_even_when_target_is_complete(self):
        for method in ('manual','external'):
            with self.subTest(method=method):
                owner,_=self.owner([dict(status='saved',success=True)]*5,method=method)
                with patch('robot_profiles.require_capture_scope') as qualify:
                    result=owner.command('workflow/collect/start',{'task_id':'task'})
                self.assertEqual(result,dict(message='Collection session ready; begin an episode and use the configured manual/external controller',method=method))
                owner.runtime._command.assert_called_once_with('collection/start',{'task_id':'task'})
                owner.runtime.store.episodes.assert_not_called()
                qualify.assert_not_called()

    def test_invalid_stop_on_failure_is_rejected_before_start_even_at_completed_target(self):
        for invalid in (None,0,1,'true'):
            with self.subTest(value=invalid):
                owner,_=self.owner([dict(status='saved',success=True)]*5)
                with self.assertRaisesRegex(ValueError,'stop_on_failure must be boolean'):
                    owner.command('workflow/collect/start',dict(task_id='task',stop_on_failure=invalid))
                owner.runtime._command.assert_not_called()
                owner.runtime.store.task.assert_not_called()

    def test_capture_qualification_failure_prevents_real_start(self):
        owner,_=self.owner([])
        with patch('robot_profiles.require_capture_scope',side_effect=ValueError('capture not qualified')):
            with self.assertRaisesRegex(ValueError,'capture not qualified'):
                owner.command('workflow/collect/start',{'task_id':'task'})
        owner.runtime._command.assert_not_called()


if __name__=='__main__':unittest.main()
