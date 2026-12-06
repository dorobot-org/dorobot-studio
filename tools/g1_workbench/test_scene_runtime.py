"""Scene acceptance is not completion; failures preserve the active world."""
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from assets import ROOT
from dataset import Store
from environment_catalog import load_environment,environment_contract
from scene_runtime import Scenes


class SceneTransactions(unittest.TestCase):
    def test_same_environment_profile_switch_prepares_candidate_before_committing(self):
        old=self.runtime.sim;old.scene_description=SimpleNamespace(observation_profile='nexus-balanced-v1')
        self.scenes.command('scene/load',dict(id='flat',observation_profile='nexus-balanced-rgbd-v2'))
        self.assertIs(self.runtime.sim,old)
        candidate=self.simulation(load_environment('flat'));candidate.scene_description=SimpleNamespace(observation_profile='nexus-balanced-rgbd-v2')
        with patch('simulation.Simulation',return_value=candidate) as constructor:self.scenes.poll()
        self.assertEqual(constructor.call_args.kwargs['observation_profile'],'nexus-balanced-rgbd-v2')
        self.assertEqual(self.scenes.operation['phase'],'completed');self.assertTrue(old.closed)
        self.assertEqual(self.runtime.store.task(self.runtime.task_id)['observation_profile']['id'],'nexus-balanced-rgbd-v2')

    def test_wrong_candidate_profile_rolls_back_before_creating_or_relabelling_tasks(self):
        old=self.runtime.sim;old.scene_description=SimpleNamespace(observation_profile='nexus-balanced-v1')
        self.scenes.command('scene/load',dict(id='flat',observation_profile='nexus-balanced-rgbd-v2'))
        candidate=self.simulation(load_environment('flat'));candidate.scene_description=SimpleNamespace(observation_profile='nexus-balanced-v1')
        with patch('simulation.Simulation',return_value=candidate):self.scenes.poll()
        self.assertEqual(self.scenes.operation['phase'],'failed');self.assertIs(self.runtime.sim,old)
        self.assertTrue(candidate.closed);self.assertFalse(old.closed);self.assertEqual(self.runtime.store.tasks(),[])

    def test_auto_task_profile_collision_creates_an_independent_task_and_preserves_v1(self):
        environment=load_environment('flat')
        old_id=self.scenes.task(environment,'nexus-balanced-v1')
        path=self.runtime.store.root/'tasks'/f'{old_id}.json';before=path.read_bytes()
        new_id=self.scenes.task(environment,'nexus-balanced-rgbd-v2')
        self.assertNotEqual(old_id,new_id);self.assertIn('-obs-',new_id)
        self.assertEqual(self.runtime.store.task(new_id)['observation_profile']['id'],'nexus-balanced-rgbd-v2')
        self.assertEqual(path.read_bytes(),before)
        self.assertEqual(self.scenes.task(environment,'nexus-balanced-v1'),old_id)
        self.assertEqual(self.scenes.task(environment,'nexus-balanced-rgbd-v2'),new_id)

    def setUp(self):
        scratch=ROOT/'tmp/g1-workbench/environment-tests';scratch.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.temporary.cleanup)
        self.runtime=SimpleNamespace(root=Path(self.temporary.name),store=Store(self.temporary.name),
            running=False,collection=False,agent=None,replay=None,observer=None,policy=None,native_motion=None,
            modules=SimpleNamespace(active=None,future=None),lease=None,jobs=SimpleNamespace(list=lambda:[]),
            sim=self.simulation(load_environment('flat')),error=None,overview_owner=None)
        self.runtime.invalidate_preview=lambda:None
        self.published=[];self.runtime.publish=lambda:self.published.append((self.scenes.operation['phase'],self.runtime.sim.environment_contract['id']))
        self.scenes=Scenes(self.runtime)

    def simulation(self,environment):
        value=SimpleNamespace(environment=environment,environment_contract=environment_contract(environment),closed=False)
        value.prepare=lambda:{'restored_home':True}
        value.close=lambda:setattr(value,'closed',True)
        return value

    def test_acceptance_preserves_old_scene_until_preparation_commits(self):
        old=self.runtime.sim
        response=self.scenes.command('scene/load',{'id':'workshop-four-stations'})
        self.assertEqual(response['operation']['phase'],'queued');self.assertIs(self.runtime.sim,old)
        with patch('simulation.Simulation',side_effect=lambda **kwargs:self.simulation(kwargs['environment'])):
            self.assertTrue(self.scenes.poll())
        self.assertEqual(self.published[:2],[('loading','flat'),('preparing','flat')])
        self.assertEqual(self.scenes.operation['phase'],'completed');self.assertTrue(old.closed)
        self.assertEqual(self.runtime.sim.environment_contract['id'],'workshop-four-stations')
        self.assertTrue(self.scenes.preference.is_file())

    def test_failed_preparation_rolls_back_without_relabeling_old_tasks(self):
        old=self.runtime.sim;self.scenes.task(load_environment('flat'))
        original=self.runtime.store.task('g1-nexus-reach-left')
        candidate=self.simulation(load_environment())
        def fail():raise RuntimeError('native preparation failed')
        candidate.prepare=fail
        self.scenes.command('scene/load',{'id':'workshop-four-stations'})
        with patch('simulation.Simulation',return_value=candidate):self.scenes.poll()
        self.assertEqual(self.scenes.operation['phase'],'failed');self.assertIs(self.runtime.sim,old)
        self.assertTrue(candidate.closed);self.assertFalse(old.closed)
        self.assertEqual(self.runtime.store.task('g1-nexus-reach-left'),original)
        self.assertFalse(self.scenes.preference.exists())

    def test_recording_capture_models_and_background_jobs_prevent_loading(self):
        for field,value in [('running',True),('collection',True),('agent',{'id':'agent'}),('policy',object())]:
            with self.subTest(field=field):
                original=getattr(self.runtime,field);setattr(self.runtime,field,value)
                with self.assertRaises(ValueError):self.scenes.command('scene/load',{'id':'workshop-four-stations'})
                setattr(self.runtime,field,original)
                self.assertIsNone(self.scenes.pending)
        self.runtime.store.active={'id':'recording'}
        with self.assertRaises(ValueError):self.scenes.command('scene/load',{'id':'workshop-four-stations'})
        self.runtime.store.active=None;self.runtime.jobs.list=lambda:[{'status':'running'}]
        with self.assertRaises(ValueError):self.scenes.command('scene/load',{'id':'workshop-four-stations'})

    def test_duplicate_load_and_unknown_scene_never_reset_the_robot(self):
        original=self.runtime.sim
        result=self.scenes.command('scene/load',{'id':'flat'})
        self.assertIn('already loaded',result['message']);self.assertIsNone(self.scenes.pending)
        with self.assertRaises(ValueError):self.scenes.command('scene/load',{'id':'../scene'})
        self.assertIs(self.runtime.sim,original)


if __name__=='__main__':unittest.main()
