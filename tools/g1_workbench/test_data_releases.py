"""Data release integrity, review history, grouped split and curated reader tests."""
import copy
import hashlib
import json
from pathlib import Path
import tempfile
import subprocess
import sys
import unittest
from unittest.mock import patch
import zipfile
import numpy as np
from PIL import Image
from assets import ROOT
from robot_contracts import legacy_model_identity
MODEL_DIGEST=legacy_model_identity()[1]
from dataset import Store, atomic_json
from data_releases import DataWorkspace, grouped_splits, resolve_training_snapshot, run as release_worker
from task_workflows import default_workflow
from scene_profiles import observation_contract
from physics_contract import physics_contract
from environment_catalog import normalize_environment_contract
from simulation import CAMERAS,ACTION_NAMES
from vla import selected_frames, sample, statistics, export, run
from train_bundle import verify_bundle


class DatasetReleases(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/workflow-redesign/vla-research/test-runs';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.base=Path(temporary.name);self.store=Store(self.base/'data');self.workspace=DataWorkspace(self.store.root)
        self.store.save_task('reach','Reach','Move the left gripper',workflow=default_workflow('reach-left'),observation_profile=observation_contract('nexus-balanced-v1'))
        self.episodes=[self.record(i) for i in range(3)]
        for episode in self.episodes:self.workspace.review_episode(episode['id'],dict(decision='accepted',outcome='success',frame_range=[1,3]))

    def record(self,number=0,keep=True,success=True,context=None):
        self.store.begin('reach','finite-fixture',MODEL_DIGEST,collection_context=context)
        for index in range(4):
            state=dict(model_sha256=MODEL_DIGEST,sequence=index,sim_time=index*.1,action_names=ACTION_NAMES,
                       observation=[float(number*10+index)]*16,action=[float(index)]*16,
                       observation_profile=observation_contract('nexus-balanced-v1'),physics_contract=physics_contract(),
                       environment_contract=normalize_environment_contract(None),world_from_objects={},
                       end_effectors={side:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for side in ('left','right')},
                       renderer={'backend':'finite-fixture'})
            self.store.append(state,{c:np.full((480,640,3),index*30,np.uint8) for c in CAMERAS},
                              {c:np.full((480,640),.5,np.float32) for c in CAMERAS})
        return self.store.finish(keep,success)

    def build(self,**kwargs):
        return self.workspace.build_release(dict(task_id='reach',release_id='first',seed=42,**kwargs))

    def test_metadata_reader_never_creates_workspace(self):
        root=self.base/'nonexistent';self.assertEqual(DataWorkspace(root).metadata_snapshot(),dict(datasets=[],reviews=[]));self.assertFalse(root.exists())

    def test_review_append_only_raw_unchanged_optimistic_edit_and_frozen_request(self):
        eid=self.episodes[0]['id'];path=self.store.root/'episodes'/eid/'episode.json';raw=path.read_bytes()
        first=self.workspace._latest_review(eid);request=self.workspace.freeze_release_request(dict(task_id='reach',release_id='queued'))
        second=self.workspace.review_episode(eid,dict(decision='rejected',outcome='success',reason_codes=['occlusion'],expected_revision=first['revision']))
        self.assertEqual(second['previous_revision'],first['revision']);self.assertEqual(path.read_bytes(),raw)
        self.assertEqual(len(list((self.store.root/'reviews'/eid).glob('*.json'))),2)
        with self.assertRaisesRegex(ValueError,'changed'):self.workspace.review_episode(eid,dict(decision='accepted',expected_revision=first['revision']))
        published=self.workspace.build_release(request);self.assertEqual(published['episode_count'],3)
        self.assertEqual(self.workspace.release('queued')['episodes'][eid]['review']['revision'],first['revision'])

    def test_failed_and_interrupted_data_remain_but_do_not_enter_bc_release(self):
        episode=self.record(keep=False,success=False);eid=episode['id'];path=self.store.root/'episodes'/eid/'episode.json';raw=path.read_bytes()
        self.workspace.review_episode(eid,dict(decision='accepted',outcome='failure'))
        with self.assertRaisesRegex(ValueError,'failed episodes'):self.workspace.freeze_release_request(dict(task_id='reach',episode_ids=[eid]))
        with self.assertRaisesRegex(ValueError,'failed recording'):self.workspace.review_episode(eid,dict(decision='accepted',outcome='unknown'))
        self.assertEqual(path.read_bytes(),raw)
        unfinished=self.store.begin('reach','test',MODEL_DIGEST)
        with self.assertRaisesRegex(ValueError,'Incomplete'):self.workspace.review_episode(unfinished['id'],dict(decision='accepted'))

    def test_partial_review_keeps_crop_and_lineage_even_if_wall_clock_moves_back(self):
        eid=self.episodes[0]['id'];previous=self.workspace._latest_review(eid)
        with patch('data_releases.time.time_ns',return_value=0):
            changed=self.workspace.review_episode(eid,dict(notes='Reviewed camera visibility'))
        self.assertEqual(changed['frame_range'],[1,3]);self.assertEqual(changed['decision'],'accepted')
        self.assertEqual(changed['source_group'],previous['source_group'])
        self.assertEqual(self.workspace._latest_review(eid)['revision'],changed['revision'])

    def test_release_splits_independent_families_and_is_immutable_across_later_review_and_title(self):
        self.build();release=self.workspace.release('first');snapshot=resolve_training_snapshot(self.store.root,'first')
        self.assertEqual(set(snapshot['episode_ids']),{e['id'] for e in self.episodes})
        self.assertEqual({k:len(v) for k,v in release['splits'].items()},dict(train=1,validation=1,test=1))
        before=(self.store.root/'datasets/first.json').read_bytes()
        eid=self.episodes[0]['id'];self.workspace.review_episode(eid,dict(decision='rejected'))
        self.store.update_episode(eid,'discarded');self.store.save_task('reach','Changed title','Changed instruction')
        verified=self.workspace.validate_release('first');self.assertTrue(verified['valid'],verified['errors']);self.assertEqual(verified['samples'],6)
        self.assertEqual((self.store.root/'datasets/first.json').read_bytes(),before)
        with self.assertRaises(ValueError):self.workspace.build_release(dict(task_id='reach',release_id='first'))
        self.assertEqual((self.store.root/'datasets/first.json').read_bytes(),before)

    def test_changed_valid_pixels_break_release_content_pin(self):
        self.build();eid=self.episodes[0]['id']
        Image.fromarray(np.full((480,640,3),99,np.uint8)).save(self.store.root/'episodes'/eid/'000001-head.png')
        result=self.workspace.validate_release('first');self.assertFalse(result['valid']);self.assertTrue(any('raw payload' in x for x in result['errors']))

    def test_goal_changes_require_new_task_but_collection_budget_does_not(self):
        task=self.store.task('reach');spec=copy.deepcopy(task['workflow']);spec['collection']['target_episodes']=100
        self.store.save_task('reach',task['title'],task['instruction'],workflow=spec)
        self.assertTrue(self.store.validate('reach')['valid'])
        spec['success']['tolerance_m']=.02;self.store.save_task('reach',task['title'],task['instruction'],workflow=spec)
        with self.assertRaisesRegex(ValueError,'goal/success'):self.build()

    def test_duplicate_frozen_requests_cannot_overwrite_published_release(self):
        request=self.workspace.freeze_release_request(dict(task_id='reach',release_id='same'))
        self.workspace.build_release(request);path=self.store.root/'datasets/same.json';before=path.read_bytes()
        with self.assertRaisesRegex(ValueError,'already exists'):self.workspace.build_release(request)
        self.assertEqual(path.read_bytes(),before)
        self.assertFalse(list((self.store.root/'datasets').glob('*.pending')))

    def test_crop_uses_original_rgb_indices_and_chunks_never_escape_selection(self):
        self.build();release=self.workspace.release('first');values=selected_frames(self.store,release['splits']['train'],release)
        class ZeroRng:
            def integers(self,n):return 0
        value=sample(values,ZeroRng(),4)
        self.assertAlmostEqual(float(value['observation.images.camera1'][0,0,0]),30/255,places=6)
        self.assertEqual(value['action'][0,:,0].tolist(),[1.,2.,2.,2.]);self.assertEqual(value['action_is_pad'][0].tolist(),[False,False,True,True])
        self.assertAlmostEqual(statistics(values)['observation.state']['mean'][0],np.mean([f['observation'][0] for f in values[0][2]]))

    def test_export_contains_frozen_release_and_roundtrips_all_splits_without_source_change(self):
        self.build();validation=self.workspace.validate_release('first');output=self.base/'export';output.mkdir()
        source={p:p.read_bytes() for p in (self.store.root/'episodes').glob('*/episode.json')}
        export(dict(output=str(output),task_id='reach',task_snapshot=self.workspace.release('first')['task'],release_id='first',
                    batch_size=7,microbatch_size=3),self.store,validation)
        target=self.base/'unpacked'
        with zipfile.ZipFile(output/'training-bundle.zip') as archive:archive.extractall(target)
        spec,_=verify_bundle(target);self.assertEqual(spec['release_id'],'first')
        self.assertEqual(spec['training']['action_label_source'],'requested_target')
        self.assertEqual((spec['training']['chunk_size'],spec['training']['n_action_steps']),(10,2))
        self.assertEqual((spec['training']['batch_size'],spec['training']['microbatch_size']),(7,3))
        self.assertEqual(spec['training']['loss_reduction'],'per-sample-valid-mean')
        self.assertTrue((target/'tools/g1_workbench/training_batches.py').is_file())
        # A fresh interpreter must resolve limits and labels solely from the
        # extracted bundle; the source project's robot asset path is unavailable.
        code="import sys;sys.path.insert(0,sys.argv[1]);from nexus_model import joint_limits,home_position;from vla import action_label;n=list(joint_limits());a=action_label({'joint_names':n,'target_positions':[home_position(x) for x in n]},'requested_target');assert len(a)==16"
        probe=subprocess.run([sys.executable,'-I','-c',code,str(target/'tools/g1_workbench')],
                             cwd=target,capture_output=True,text=True,timeout=30)
        self.assertEqual(probe.returncode,0,probe.stderr)
        self.assertTrue((target/'data/g1_workbench/sources/UNITREE-LICENSE').is_file())
        again=DataWorkspace(target/'workbench-data').validate_release('first');self.assertTrue(again['valid'],again['errors']);self.assertEqual(again['dataset_sha256'],validation['dataset_sha256'])
        self.assertEqual({p:p.read_bytes() for p in source},source)

    def test_cancel_or_corrupt_data_never_publishes_a_release(self):
        request=self.workspace.freeze_release_request(dict(task_id='reach',release_id='cancelled'))
        with self.assertRaises(InterruptedError):self.workspace.build_release(request,cancelled=lambda:True)
        self.assertFalse((self.store.root/'datasets/cancelled.json').exists())
        eid=self.episodes[0]['id'];(self.store.root/'episodes'/eid/'000001-head.png').write_bytes(b'not an image')
        with self.assertRaisesRegex(ValueError,'validation failed'):self.build()
        self.assertFalse((self.store.root/'datasets/first.json').exists())

    def test_worker_and_vla_validate_use_release_not_current_mutable_selection(self):
        output=self.base/'job';output.mkdir()
        result=release_worker(dict(task_id='reach',release_id='worker',data_root=str(self.store.root),output=str(output),seed=7))
        self.assertEqual(result['id'],'worker');self.assertEqual(json.loads((output/'progress.json').read_text())['phase'],'completed')
        config=dict(kind='validate',task_id='reach',release_id='worker',data_root=str(self.store.root),output=str(self.base/'validation'))
        run(config);self.assertEqual(json.loads((self.base/'validation/validation.json').read_text())['release_id'],'worker')
        config['dataset_release_sha256']='0'*64
        with self.assertRaisesRegex(ValueError,'snapshot'):run(config)

    def test_source_groups_are_not_seed_groups_and_siblings_never_leak(self):
        reviews={f'ep{i}':dict(source_group='parent' if i<4 else f'ep{i}') for i in range(8)}
        splits=grouped_splits(reviews,12)
        self.assertEqual(sum(bool(set(f'ep{i}' for i in range(4))&set(v)) for v in splits.values()),1)
        self.assertEqual(splits,grouped_splits(dict(reversed(list(reviews.items()))),12))
        episode=self.record(context={'source_demo_id':'parent','seed':42})
        with self.assertRaisesRegex(ValueError,'source demonstration'):self.workspace.review_episode(episode['id'],dict(decision='accepted',source_group='different'))
        a=self.record(context={'seed':42});b=self.record(context={'seed':42})
        self.assertNotEqual(self.workspace.review_episode(a['id'],dict(decision='accepted'))['source_group'],self.workspace.review_episode(b['id'],dict(decision='accepted'))['source_group'])

    def test_corrupt_published_metadata_is_visible_in_inventory(self):
        self.build();path=self.store.root/'datasets/first.json';value=json.loads(path.read_text());value['samples']+=1;atomic_json(path,value)
        with self.assertRaisesRegex(ValueError,'corrupt'):self.workspace.metadata_snapshot()


if __name__=='__main__':unittest.main()
