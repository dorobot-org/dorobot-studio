"""Finite CPU capture compilation and durable terminal decisions."""
import copy
import json
import unittest
from unittest.mock import Mock

from studio_capture import prepare_capture_plan, is_auto_capture_done
from task_workflows import default_workflow, normalize_workflow


class StudioCapture(unittest.TestCase):
    def task(self):
        return dict(id='source-task', instruction='Pick and place with the left gripper',
                    studio_source_ref=dict(id='immutable-core-task', version=4),
                    workflow=default_workflow('pick-place-left'))

    def test_one_requested_episode_starts_one_without_changing_scope_or_source(self):
        source = self.task()
        before = json.dumps(source, sort_keys=True)
        result = prepare_capture_plan(source, dict(method='agent', episodes=1), capture_id='job-a')
        effective, plan = result['effective_task'], result['plan']
        actual = Mock()
        for route, payload in result['start_commands']:
            actual(route, payload)
        self.assertEqual(actual.call_args_list[-1].args[0], 'agent/start')
        self.assertEqual(actual.call_args_list[-1].args[1]['episodes'], 1)
        self.assertEqual(result['execution_workflow']['collection']['target_episodes'], 5)
        self.assertEqual(effective['workflow']['success'], source['workflow']['success'])
        self.assertEqual(effective['workflow']['collection']['variation'], source['workflow']['collection']['variation'])
        self.assertEqual(normalize_workflow(result['execution_workflow']), result['execution_workflow'])
        self.assertEqual(plan['source_task_ref'], source['studio_source_ref'])
        self.assertEqual(json.dumps(source, sort_keys=True), before)
        self.assertEqual(effective, source)
        second = prepare_capture_plan(source, dict(method='agent', episodes=1), capture_id='job-b')
        self.assertEqual(effective, second['effective_task'])
        self.assertNotEqual(plan['sha256'], second['plan']['sha256'])

    def test_manual_and_configured_external_never_start_agent(self):
        for method in ('manual', 'external'):
            with self.subTest(method=method):
                result = prepare_capture_plan(self.task(), dict(method=method, episodes=1),
                                              external_controller='connected-controller')
                self.assertEqual(len(result['start_commands']), 1)
                self.assertEqual(result['plan']['method'], method)
                actual = Mock()
                for route, payload in result['start_commands']:
                    actual(route, payload)
                actual.assert_called_once_with('collection/start', dict(task_id=result['plan']['task_id']))
                self.assertEqual(result['effective_task'], self.task())
                self.assertFalse(is_auto_capture_done({}, [], result['plan']))

    def test_default_method_is_preserved_and_external_requires_real_controller(self):
        source = self.task()
        source['workflow']['collection']['method'] = 'manual'
        self.assertEqual(prepare_capture_plan(source, {})['plan']['method'], 'manual')
        with self.assertRaisesRegex(ValueError, 'connected external controller'):
            prepare_capture_plan(source, dict(method='external'))

    def test_invalid_intent_and_timeout_override_are_rejected(self):
        for parameters in (dict(method='program_teacher'), dict(method='unknown'),
                           dict(episodes=True), dict(episodes=0), dict(episodes=100001),
                           dict(episodes=1.0), dict(timeout_sim_s=True), dict(timeout_sim_s=2)):
            with self.subTest(parameters=parameters), self.assertRaises(ValueError):
                prepare_capture_plan(self.task(), parameters)
        source = self.task()
        timeout = source['workflow']['success']['timeout_seconds']
        result = prepare_capture_plan(source, dict(timeout_sim_s=timeout))
        self.assertEqual(result['effective_task']['workflow']['success']['timeout_seconds'], timeout)

    def state(self, plan):
        return dict(agent=None, episode=None, sampling=dict(phase='idle'), episodes=[
            dict(id='new-success', task=dict(id=plan['task_id']), status='saved', success=True, frames=4, finished=1.)])

    def test_auto_done_requires_new_correct_task_success_and_idle_writer(self):
        plan = prepare_capture_plan(self.task(), dict(episodes=1))['plan']
        state = self.state(plan)
        self.assertTrue(is_auto_capture_done(state, [], plan))
        self.assertFalse(is_auto_capture_done(state, ['new-success'], plan))
        for patch_state in (dict(agent=dict(phase='finishing')), dict(episode=dict(id='active')),
                            dict(sampling=dict(phase='draining')), dict(episodes=[])):
            self.assertFalse(is_auto_capture_done(dict(state, **patch_state), [], plan))
        for patch_episode in (dict(success=False), dict(status='discarded'), dict(finished=None),
                              dict(task=dict(id='historical-source-task')), dict(frames=0)):
            altered = copy.deepcopy(state)
            altered['episodes'][0].update(patch_episode)
            self.assertFalse(is_auto_capture_done(altered, [], plan))
        # A stale result from another task cannot fail the current capture.
        self.assertTrue(is_auto_capture_done(dict(state, capture_result=dict(task_id='old', phase='failed')), [], plan))

    def test_runtime_writer_and_correlated_capture_failure_are_not_success(self):
        plan = prepare_capture_plan(self.task(), dict(episodes=1))['plan']
        state = self.state(plan)
        for failure in (dict(error='Attempt budget reached'), dict(sampling=dict(phase='failed', error='Disk full')),
                        dict(capture_result=dict(task_id=plan['task_id'], phase='stopped'))):
            with self.subTest(failure=failure), self.assertRaises(RuntimeError):
                is_auto_capture_done(dict(state, **failure), [], plan)

    def test_history_quota_cannot_consume_new_pick_place_requests(self):
        task = self.task()
        history = [dict(id=f'old-{position}-{index}', task=dict(id=task['id']),
                        status='saved', success=True, collection_context=dict(position_index=position))
                   for position in range(5) for index in range(10)]
        first = prepare_capture_plan(task, dict(episodes=1), capture_id='first', existing_episodes=history)
        self.assertEqual(first['execution_workflow']['collection']['target_episodes'], 55)
        self.assertEqual(first['start_commands'][-1][1]['episodes'], 1)
        quota = first['execution_workflow']['collection']['target_episodes'] // 5
        self.assertGreaterEqual(sum(quota-count for count in first['plan']['baseline_position_successes']), 1)
        added = dict(id='new-first', task=dict(id=task['id']), status='saved', success=True,
                     frames=4, finished=1., collection_context=dict(position_index=0))
        state = dict(agent=None, episode=None, sampling=dict(phase='idle'), episodes=history+[added])
        self.assertTrue(is_auto_capture_done(state, [], first['plan']))
        second = prepare_capture_plan(task, dict(episodes=1), capture_id='second', existing_episodes=history+[added])
        self.assertEqual(second['effective_task'], first['effective_task'])
        self.assertEqual(second['execution_workflow']['collection']['target_episodes'], 60)
        self.assertFalse(is_auto_capture_done(state, [], second['plan']))
        state['episodes'].append(dict(added, id='new-second'))
        self.assertTrue(is_auto_capture_done(state, [], second['plan']))
        self.assertEqual(second['start_commands'][-1][1]['episodes'], 1)

    def test_two_one_episode_jobs_publish_together_under_original_task(self):
        import test_data_releases as fixtures
        fixture = fixtures.DatasetReleases(methodName='runTest')
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        task = fixture.store.task('reach')
        added = []
        for index in range(2):
            plan = prepare_capture_plan(task, dict(episodes=1), capture_id=f'job-{index}',
                                        existing_episodes=fixture.store.episodes('reach'))
            before = dict(agent=None, episode=None, sampling=dict(phase='idle'),
                          episodes=fixture.store.episodes('reach'))
            self.assertFalse(is_auto_capture_done(before, [], plan['plan']))
            episode = fixture.record(index+3)
            added.append(episode['id'])
            fixture.workspace.review_episode(episode['id'], dict(decision='accepted', outcome='success', frame_range=[1,3]))
            after = dict(before, episodes=fixture.store.episodes('reach'))
            self.assertTrue(is_auto_capture_done(after, [], plan['plan']))
            self.assertEqual(plan['effective_task'], task)
            self.assertEqual(plan['start_commands'][-1][1]['episodes'], 1)
        fixture.build()
        release = fixture.workspace.release('first')
        self.assertEqual(release['task_id'], task['id'])
        self.assertTrue(set(added) <= set(release['episodes']))
        self.assertEqual(fixture.store.task('reach'), task)


if __name__ == '__main__':
    unittest.main()
