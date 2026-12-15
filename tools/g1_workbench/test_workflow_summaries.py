"""Large real-shaped reports remain on disk, with bounded public UI summaries."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
from assets import ROOT
from batch_jobs import BatchQueue
from dataset import atomic_json
from physics_contract import physics_contract
import test_batch_jobs as queue_fixtures
from workflow_resources import compact_evaluation,checkpoint_models


def large_report():
    return dict(contract='dorobot.g1-flat-locomotion.v2',success_rate=1.,survival_rate=1.,
        success_definition='Historical planar gate; excludes yaw and gait quality',
        successes=6,scored_episodes=6,success_rate_95_wilson=[.6096657,1.],
        quality_summary=dict(motion_tracking_pass_rate=0.,qualified_episodes=0,total_episodes=6,
            gait_certified=False,scope='Strict tracking gate',contact_diagnostic_episodes=6),
        evaluation_protocol=dict(cases=[{'command':[0.,0.,0.]},{'command':[.3,0.,0.]},{'command':[0.,0.,.4]}],seeds=[11,22]),
        source=dict(kind='legacy_actor_import',legacy_profile='gosim-arm18-v2',path='source/actor.safetensors',sha256='a'*64,
            provenance=dict(source_build_provenance_verified=False,scope='Source training executable was not verified',files=[dict(file='build-source-'+str(i)+'x'*200,sha256='b'*64) for i in range(2000)])),
        results=[dict(success=True,survived=True,steps=[dict(observation=[.12345]*32) for _ in range(256)]) for _ in range(6)])


class WorkflowSummaries(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/workflow-redesign/vla-research/summary-tests';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup);self.root=Path(temporary.name)

    def test_large_evaluation_keeps_quality_definition_ci_and_counts_without_source_mutation(self):
        report=large_report();before=copy.deepcopy(report)
        self.assertGreater(len(json.dumps(report)),500000)
        public=compact_evaluation(report)
        self.assertLess(len(json.dumps(public)),8192)
        self.assertEqual(public['success_rate'],1.);self.assertEqual(public['survival_rate'],1.)
        self.assertEqual(public['quality_summary'],report['quality_summary'])
        self.assertEqual(public['success_definition'],report['success_definition'])
        self.assertEqual(public['success_rate_95_wilson'],[.6096657,1.])
        self.assertEqual(public['scored_episodes'],6);self.assertEqual(public['episode_count'],6)
        self.assertNotIn('results',public);self.assertNotIn('source',public)
        public['quality_summary']['motion_tracking_pass_rate']=.5
        self.assertEqual(report,before)

    def test_batch_snapshot_drops_duplicate_attempt_reports_but_never_changes_disk_or_frozen_config(self):
        jobs=queue_fixtures.FakeJobs();queue=BatchQueue(self.root/'batches',jobs,self.root/'data')
        config=dict(task_id='task',release_id='release',seed=11,checkpoint='source/policy')
        created=queue.add('Report size',[dict(kind='vla_test',config=config,source={'model_id':'model'})])
        queue.command(created['id'],'start');queue.poll();jobs.finish()
        report=large_report();queue.poll(job_summary=dict(id='job-1',evaluation=report))
        path=self.root/'batches'/created['id']/'batch.json';before_bytes=path.read_bytes()
        frozen=copy.deepcopy(queue.batches[created['id']])
        public=queue.snapshot();entry=public['batches'][0]['entries'][0]
        self.assertLess(len(json.dumps(public)),16384)
        self.assertNotIn('summary',entry['attempts'][0])
        self.assertEqual(entry['summary']['evaluation']['quality_summary']['motion_tracking_pass_rate'],0.)
        self.assertEqual(entry['summary']['evaluation']['success_rate'],1.)
        self.assertEqual(entry['source']['model_id'],'model')
        self.assertEqual(queue.batches[created['id']],frozen);self.assertEqual(path.read_bytes(),before_bytes)
        self.assertEqual(queue.batches[created['id']]['entries'][0]['config'],config)
        self.assertIn('results',json.loads(before_bytes)['entries'][0]['attempts'][0]['summary']['evaluation'])

    def test_model_cards_keep_small_provenance_and_compact_each_evaluation(self):
        directory=self.root/'jobs/train';directory.mkdir(parents=True);checkpoint=directory/'policy.zip';checkpoint.write_bytes(b'finite metadata fixture')
        report=large_report()
        atomic_json(directory/'policy.json',dict(contract='dorobot.g1-flat-locomotion.v2',physics_contract=physics_contract('floating'),
            environment_contract=None,training_step=200,source=report['source']))
        train=dict(id='train',kind='locomotion_train',status='completed',config={},checkpoint={'final':True})
        evaluations=[dict(id='test-'+str(i),kind='locomotion_test',status='completed',config={'checkpoint':str(checkpoint)},evaluation=report) for i in range(3)]
        jobs=[train,*evaluations];before=copy.deepcopy(jobs);contract_bytes=(directory/'policy.json').read_bytes()
        models=checkpoint_models(self.root,jobs)
        self.assertEqual(len(models),1);self.assertEqual(models[0]['status'],'available')
        self.assertEqual(models[0]['source']['sha256'],'a'*64);self.assertNotIn('provenance',models[0]['source'])
        self.assertEqual(models[0]['source']['legacy_profile'],'gosim-arm18-v2')
        self.assertFalse(models[0]['source']['provenance_summary']['source_build_provenance_verified'])
        self.assertEqual(len(models[0]['evaluations']),3)
        self.assertEqual(models[0]['evaluations'][0]['report']['quality_summary']['motion_tracking_pass_rate'],0.)
        self.assertLess(len(json.dumps(models)),16384)
        self.assertEqual(jobs,before);self.assertEqual((directory/'policy.json').read_bytes(),contract_bytes)

    def test_vla_resume_capabilities_follow_actual_checkpoint_files(self):
        directory=self.root/'jobs/vla-train';checkpoint=directory/'policy';checkpoint.mkdir(parents=True)
        recipe=dict(chunk_size=10,n_action_steps=2)
        atomic_json(checkpoint/'g1-contract.json',dict(physics_contract=physics_contract(),
            task={'id':'reach'},action_label_source='requested_target',training_recipe=recipe))
        job=dict(id='vla-train',kind='vla_train',status='completed',config={},checkpoint={'final':True})
        model=checkpoint_models(self.root,[job])[0]
        self.assertEqual(model['resume_modes'],['weights'])
        self.assertEqual(model['action_label_source'],'requested_target')
        self.assertEqual(model['training_recipe'],recipe)
        (checkpoint/'trainer.pt').write_bytes(b'presence-only metadata fixture')
        self.assertEqual(checkpoint_models(self.root,[job])[0]['resume_modes'],['weights','full'])


if __name__=='__main__':unittest.main()
