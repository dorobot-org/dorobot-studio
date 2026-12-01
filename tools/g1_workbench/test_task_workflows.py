"""Finite task semantics and capture-context checks, without GPU or services."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
from assets import ROOT
from robot_contracts import legacy_model_identity
MODEL_DIGEST=legacy_model_identity()[1]
from dataset import Store, atomic_json
from task_workflows import catalogue, default_workflow, normalize_workflow, resolve_workflow, task_semantics


class TaskWorkflows(unittest.TestCase):
    def test_posture_opt_in_preserves_legacy_serialization_revision_and_semantics(self):
        from dataset import task_revision
        from task_workflows import DEFAULT_GRASP_POSTURE,LEGACY_GRASP_POSTURE
        modern=default_workflow('pick-place-left')
        self.assertEqual(modern['posture_profile'],DEFAULT_GRASP_POSTURE)
        legacy=copy.deepcopy(modern);legacy.pop('posture_profile')
        before=json.dumps(legacy,sort_keys=True,separators=(',',':'))
        normalized=normalize_workflow(legacy)
        self.assertEqual(json.dumps(normalized,sort_keys=True,separators=(',',':')),before)
        old_task=dict(id='old-grasp',instruction='Pick and place the block.',workflow=legacy)
        self.assertEqual(task_revision(dict(old_task,workflow=normalized)),task_revision(old_task))
        old_semantics=dict(template_id=legacy['template_id'],goal=legacy['goal'],success=legacy['success'],variation=legacy['collection']['variation'])
        self.assertEqual(task_semantics(old_task),old_semantics)
        self.assertNotIn('posture_profile',resolve_workflow(old_task))
        new_task=dict(old_task,workflow=modern)
        self.assertNotEqual(task_semantics(new_task),old_semantics)
        self.assertNotEqual(task_revision(new_task),task_revision(old_task))
        self.assertEqual(normalize_workflow(dict(legacy,posture_profile=LEGACY_GRASP_POSTURE))['posture_profile'],LEGACY_GRASP_POSTURE)
        for profile in (None,{},[],True,'unknown'):
            with self.subTest(profile=profile),self.assertRaisesRegex(ValueError,'posture_profile'):
                normalize_workflow(dict(legacy,posture_profile=profile))
        with self.assertRaisesRegex(ValueError,'posture_profile'):
            normalize_workflow(dict(default_workflow('reach-left'),posture_profile=DEFAULT_GRASP_POSTURE))

    def test_dataset_rejects_posture_relabelling_and_preserves_raw_episodes(self):
        import numpy as np
        from environment_catalog import load_environment,environment_contract
        from simulation import ACTION_NAMES,CAMERAS
        from physics_contract import physics_contract
        from scene_profiles import observation_contract
        modern=default_workflow('pick-place-left');legacy=copy.deepcopy(modern);legacy.pop('posture_profile')
        environment=load_environment('g1-nearbench-blocks');contract=environment_contract(environment)
        scratch=ROOT/'tmp/g1-posture-v3/tests';scratch.mkdir(parents=True,exist_ok=True)
        for original,changed in ((legacy,modern),(modern,legacy)):
            with tempfile.TemporaryDirectory(dir=scratch) as directory:
                store=Store(directory);store.save_task('grasp','Grasp','Pick and place the block.',environment_contract=contract,workflow=original)
                store.begin('grasp','format-fixture',MODEL_DIGEST,environment_contract=contract)
                images={camera:np.zeros((480,640,3),np.uint8) for camera in CAMERAS}
                depths={camera:np.ones((480,640),np.float32) for camera in CAMERAS}
                for tick in range(2):
                    state=dict(model_sha256=MODEL_DIGEST,sim_time=tick*.1,sequence=tick,action_names=ACTION_NAMES,
                        observation=[0.]*16,action=[0.]*16,physics_contract=physics_contract(),observation_profile=store.task('grasp')['observation_profile'],
                        environment_contract=contract,world_from_objects={o['id']:np.eye(4).tolist() for o in environment['objects']},
                        end_effectors={side:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for side in ('left','right')})
                    store.append(state,images,depths)
                episode=store.finish(True)
                # These are ungraded format fixtures; their missing physical
                # quality evidence remains an independent validation failure.
                baseline=store.validate('grasp');self.assertNotIn('goal/success conditions differ',' '.join(baseline['errors']))
                folder=store.root/'episodes'/episode['id'];before={p.name:p.read_bytes() for p in folder.iterdir() if p.is_file()}
                store.save_task('grasp','Grasp','Pick and place the block.',workflow=changed)
                report=store.validate('grasp')
                self.assertFalse(report['valid']);self.assertIn('goal/success conditions differ',' '.join(report['errors']))
                self.assertEqual({p.name:p.read_bytes() for p in folder.iterdir() if p.is_file()},before)

    def test_task_timeout_requires_an_integral_physics_tick_without_rounding(self):
        from physics_contract import physics_contract
        for template in ('reach-left','freeform'):
            for timeout in (.25,5.,.1+.2,.25+1e-10):
                source=default_workflow(template);source['success']['timeout_seconds']=timeout
                before=copy.deepcopy(source)
                result=normalize_workflow(source)
                self.assertEqual(result['success']['timeout_seconds'],timeout)
                self.assertEqual(source,before)
                task=dict(instruction='Move the left gripper',workflow=source,physics_contract=physics_contract())
                self.assertEqual(resolve_workflow(task)['success']['timeout_seconds'],timeout)
            source=default_workflow(template);source['success']['timeout_seconds']=.251
            with self.subTest(template=template),self.assertRaisesRegex(ValueError,r'physics timestep.*5.0.*0.25'):
                normalize_workflow(source)
            with self.assertRaisesRegex(ValueError,'physics timestep'):
                resolve_workflow(dict(instruction='Move the left gripper',workflow=source))

    def test_invalid_timeout_is_rejected_before_saving_task_or_building_rollout(self):
        from vla import rollout_spec
        scratch=ROOT/'tmp/vla-improvement/workflow-tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            store=Store(directory);spec=default_workflow('reach-left');spec['success']['timeout_seconds']=.251
            with self.assertRaisesRegex(ValueError,'physics timestep'):
                store.save_task('invalid','Invalid time','Move the left gripper',workflow=spec)
            self.assertFalse((Path(directory)/'tasks/invalid.json').exists())
            with self.assertRaisesRegex(ValueError,'physics timestep'):
                rollout_spec(dict(instruction='Move the left gripper',workflow=spec))

    def test_templates_state_actual_capabilities_and_legacy_thresholds(self):
        templates={t['id']:t for t in catalogue()}
        self.assertEqual(set(templates),{'reach-left','reach-right','pick-place-left','bimanual','freeform','ur3-hande-block-left'})
        self.assertFalse(templates['ur3-hande-block-left']['automatic_collection'])
        self.assertEqual(templates['ur3-hande-block-left']['robot_profile_id'],'dual-ur3-hande-3cam-candidate-v1')
        self.assertTrue(templates['reach-left']['automatic_collection'])
        self.assertFalse(templates['bimanual']['automatic_evaluation'])
        self.assertEqual(default_workflow('reach-left')['success']['tolerance_m'],.015)
        self.assertEqual(normalize_workflow(dict(template_id='reach-left',success={'kind':'reach'}))['success'],default_workflow('reach-left')['success'])
        legacy={'instruction':'Move the left gripper to the red target.'}
        before=copy.deepcopy(legacy)
        self.assertEqual(resolve_workflow(legacy)['success'],dict(kind='reach',side='left',tolerance_m=.03,hold_seconds=0.,timeout_seconds=4.))
        self.assertEqual(legacy,before)

    def test_typed_goals_reject_unsupported_agent_or_side_and_preserve_caller(self):
        source=default_workflow('reach-right');before=copy.deepcopy(source)
        normalized=normalize_workflow(source,instruction='右手移到目标')
        normalized['collection']['variation']['target_offset_min_m'][0]=-.2
        self.assertEqual(source,before)
        with self.assertRaisesRegex(ValueError,'exactly'):normalize_workflow(source,instruction='Move both arms')
        with self.assertRaisesRegex(ValueError,'exactly'):normalize_workflow(source,instruction='Move the left arm')
        manual=default_workflow('bimanual');manual['collection']['method']='agent'
        with self.assertRaisesRegex(ValueError,'only'):normalize_workflow(manual)

    def test_nonfinite_bool_bad_ranges_and_unknown_fields_fail(self):
        for field,value in [('tolerance_m',float('nan')),('timeout_seconds',True),('hold_seconds',float('inf'))]:
            spec=default_workflow('reach-left');spec['success'][field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):normalize_workflow(spec)
        spec=default_workflow('reach-left');spec['collection']['variation']['target_offset_min_m']=[.2,.2,.2]
        with self.assertRaises(ValueError):normalize_workflow(spec)
        spec=default_workflow('freeform');spec['success']['kind']='llm'
        with self.assertRaises(ValueError):normalize_workflow(spec)
        spec=default_workflow('freeform');spec['collection']['seed']=True
        with self.assertRaises(ValueError):normalize_workflow(spec)
        spec=default_workflow('reach-left');spec['success'].update(hold_seconds=1.,timeout_seconds=.5)
        with self.assertRaises(ValueError):normalize_workflow(spec)

    def test_collection_plan_changes_do_not_relabel_task_semantics(self):
        a=dict(instruction='Move the left gripper',workflow=default_workflow('reach-left'));b=copy.deepcopy(a)
        b['workflow']['collection']['target_episodes']=100
        b['workflow']['collection']['seed']=1024
        self.assertEqual(task_semantics(a),task_semantics(b))
        b['workflow']['collection']['variation']['target_offset_min_m'][0]=.19
        self.assertNotEqual(task_semantics(a),task_semantics(b))
        b=copy.deepcopy(a)
        b['workflow']['success']['tolerance_m']=.02
        self.assertNotEqual(task_semantics(a),task_semantics(b))

    def test_revision_changes_only_when_task_content_changes(self):
        scratch=ROOT/'tmp/workflow-redesign/vla-research/test-runs';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            store=Store(Path(directory));a=store.save_task('task','Title','Move the left hand')
            b=store.save_task('task','Title','Move the left hand')
            self.assertEqual(a['revision'],b['revision'])
            b['archived']=True;b['custom_metadata']='retained';atomic_json(store.root/'tasks/task.json',b)
            c=store.save_task('task','Other title','Move the left hand')
            self.assertNotEqual(b['revision'],c['revision']);self.assertTrue(c['archived']);self.assertEqual(c['custom_metadata'],'retained')

    def test_store_keeps_service_fields_and_snapshots_finite_context(self):
        scratch=ROOT/'tmp/workflow-redesign/vla-research/test-runs';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            store=Store(Path(directory)/'data')
            task=store.save_task('left','Left','Move the left gripper',workflow=default_workflow('reach-left'))
            task.update(archived=False,revision=7);atomic_json(store.root/'tasks/left.json',task)
            renamed=store.save_task('left','New title','Move the left gripper')
            self.assertRegex(renamed['revision'],r'^[0-9a-f]{64}$');self.assertFalse(renamed['archived']);self.assertEqual(renamed['workflow'],task['workflow'])
            before=list((store.root/'episodes').iterdir())
            for context in ({'target':[float('nan')]},{'seed':True},{'source_demo_id':'../escape'},{'large':'x'*65536}):
                with self.subTest(context=list(context)),self.assertRaises(ValueError):store.begin('left','test',MODEL_DIGEST,collection_context=context)
            self.assertEqual(list((store.root/'episodes').iterdir()),before)
            context={'seed':42,'index':0,'target':[.1,0,.2],'generation_method':'independent-ik'}
            result=store.begin('left','test',MODEL_DIGEST,collection_context=context);context['target'][0]=9
            self.assertEqual(result['collection_context']['target'][0],.1)
            self.assertEqual(json.loads((store.root/'episodes'/result['id']/'episode.json').read_text())['collection_context']['seed'],42)


if __name__=='__main__':unittest.main()
