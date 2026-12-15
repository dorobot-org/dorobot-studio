"""Normal Hand-E selection and actual Store/SamplingWriter persistence on CPU.

Prepared publication, task writes and image persistence are real. Native replies
and RGB-D pixels are explicit CPU fixtures, never product qualification evidence.
"""
from copy import deepcopy
from functools import partial
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

import numpy as np

from assets import ROOT
from dataset import Store,task_revision
from environment_catalog import load_environment,environment_contract,UR3_HAND_E_BLOCKS
from nexus_physics import NexusPhysics
from rendering import RenderedFrame
from robot_contracts import model_for_profile,simulation_contract
from robot_profiles import G1_ID,UR3_ID,UR3_HAND_E_ID,get_profile,require_runnable_profile,require_training_profile,require_policy_profile
from runtime import Runtime
from sampling import SamplingWriter,freeze_sample
from scene_profiles import DEFAULT_SENSOR_PROFILE,observation_contract
from scene_runtime import Scenes
from simulation import Simulation
from task_workflows import default_workflow
from test_ur3_hand_e_core import NativeMessages
from ur3_hand_e_release import default_operation,published_directory,publish_assets,require_task_operation,ASSEMBLY_SHA256
from workcell_catalog import resolve,catalogue,for_environment,require_scene_robot
from workflow_runtime import Workflows
from ur3_hand_e_model import CACHE


class FixtureRenderer:
    def info(self):return dict(backend='CPU synthetic fixture',contract='dorobot.scene-render.v1')
    def render(self,snapshot,name,view,*,depth):
        return RenderedFrame(snapshot.model_sha256,snapshot.sequence,snapshot.sim_time,name,
            np.full((480,640,3),snapshot.sequence,np.uint8),np.full((480,640),.5,np.float32))
    def close(self):pass


@unittest.skipUnless((CACHE/'current.json').is_file(), 'Optional published Hand-E geometry integration requires explicitly prepared immutable assets; UR3 delivery is deferred')
class HandEUIRoute(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/ur3-hande-product/ui-route-01/fixtures';base.mkdir(parents=True,exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.area.cleanup)
        self.root=Path(self.area.name);self.store=Store(self.root)
        self.operation=default_operation();self.scene=self.operation['environment']

    def simulation(self,document=None):
        model=model_for_profile(UR3_HAND_E_ID,environment=document or self.scene)
        native=NativeMessages(model,document or self.scene)
        sim=Simulation(environment=document or self.scene,robot_model=model,renderer_factory=lambda _:FixtureRenderer(),
            physics_factory=partial(NexusPhysics,backend='webgpu',native_factory=Mock(return_value=native)))
        self.addCleanup(sim.close)
        return sim

    def runtime(self,sim=None):
        owner=object.__new__(Runtime)
        owner.workspace='manipulation';owner.root=self.root;owner.store=self.store;owner.sim=sim or self.simulation()
        owner.running=False;owner.collection=False;owner.agent=None;owner.replay=None;owner.observer=None;owner.policy=None
        owner.native_motion=None;owner.lease=None;owner.error=None;owner.sampling_token=None
        owner.modules=SimpleNamespace(active=None,future=None);owner.jobs=SimpleNamespace(list=lambda:[])
        owner.invalidate_preview=lambda:None;owner.publish=lambda:None
        return owner

    def workflow(self,owner):
        workflow=object.__new__(Workflows);workflow.runtime=owner;workflow.root=self.root
        workflow.pending_setup=None;workflow.pending_model=None;workflow.operation=None
        return workflow

    def save_task(self,tid='manual'):
        model=model_for_profile(UR3_HAND_E_ID)
        from robot_contracts import freeze_robot_contract
        return self.store.save_task(tid,'Manual block demonstration','Move the wooden block by manual control.',
            workflow=default_workflow('freeform'),robot_contract=freeze_robot_contract(model),
            environment_contract=environment_contract(self.scene),physics_contract=self.operation['physics_contract'],
            observation_profile=observation_contract(DEFAULT_SENSOR_PROFILE),operation_contract=self.operation)

    @patch('ur3_hand_e_teacher_gate.status',return_value=dict(
        qualified=False,positions_tested=0,reason='Explicit manual-only capability fixture'))
    def test_canonical_model_and_narrow_capabilities_have_no_tmp_dependency(self,_teacher_status):
        model=model_for_profile(UR3_HAND_E_ID)
        self.assertEqual(model.asset_root,published_directory())
        self.assertNotIn('tmp',model.asset_root.relative_to(ROOT).parts)
        profile=require_runnable_profile(UR3_HAND_E_ID)
        self.assertTrue(profile['runtime_ready'] and profile['camera_ready'] and profile['manual_capture_ready'])
        self.assertTrue(profile['training_ready']);self.assertFalse(profile['readiness']['automatic_teacher'])
        self.assertFalse(profile['readiness']['learned_policy_success'])
        self.assertTrue(require_training_profile(UR3_HAND_E_ID)['readiness']['training_adapter'])
        self.assertTrue(require_policy_profile(UR3_HAND_E_ID)['readiness']['policy_adapter'])
        qualification=profile['integration_qualification']
        self.assertEqual((qualification['episodes'],qualification['samples'],qualification['optimizer_updates']),(5,535,2))
        self.assertEqual((qualification['action_dimension'],qualification['native_control_steps']),(14,5))
        self.assertFalse(qualification['model_success'])
        self.assertFalse(profile['readiness']['continuous_pose_domain'])
        self.assertFalse(profile['readiness']['hardware_fit'])
        self.assertNotIn('tmp/',json.dumps(qualification))
        self.assertTrue(require_training_profile(G1_ID)['available'])
        self.assertTrue(require_policy_profile(G1_ID)['available'])
        self.assertFalse(get_profile(UR3_ID)['available'])

    def test_offline_training_has_no_publication_dependency_but_policy_requires_assets(self):
        with patch('ur3_hand_e_release.published_directory',side_effect=FileNotFoundError('Unpublished fixture')):
            self.assertTrue(require_training_profile(UR3_HAND_E_ID)['readiness']['training_adapter'])
            self.assertFalse(get_profile(UR3_HAND_E_ID)['readiness']['policy_adapter'])
            with self.assertRaisesRegex(ValueError,'published Hand-E simulation assets'):
                require_policy_profile(UR3_HAND_E_ID)
        with patch('ur3_hand_e_release.published_directory',side_effect=AssertionError('Live pointer read')):
            self.assertTrue(require_training_profile(UR3_HAND_E_ID)['training_ready'])

    def test_robot_specific_workbench_and_unsupported_combinations(self):
        self.assertEqual(resolve('blocks',UR3_HAND_E_ID)['environment_id'],UR3_HAND_E_BLOCKS)
        self.assertEqual(resolve('blocks',G1_ID)['environment_id'],'g1-nearbench-blocks')
        self.assertEqual(for_environment(UR3_HAND_E_BLOCKS),'blocks')
        self.assertEqual(sum(row['available'] for row in catalogue(robot_profile_id=UR3_HAND_E_ID)),1)
        for cell in ('cloth','screw','scale'):
            with self.assertRaises(ValueError):resolve(cell,UR3_HAND_E_ID)
        for robot,scene in ((G1_ID,UR3_HAND_E_BLOCKS),(UR3_HAND_E_ID,'g1-nearbench-blocks')):
            with self.assertRaises(ValueError):require_scene_robot(robot,scene)

    def test_published_pointer_and_license_source_identity_are_checked(self):
        from ur3_hand_e_release import checked_assets
        source=published_directory();cache=self.root/'isolated-publication';report=publish_assets(source,cache=cache)
        self.assertEqual(report['pointer']['assembly_sha256'],ASSEMBLY_SHA256)
        self.assertEqual(checked_assets(cache/ASSEMBLY_SHA256)['files']['ROBOTIQ-LICENSE'],
            checked_assets(source)['files']['ROBOTIQ-LICENSE'])
        pointer=json.loads((cache/'current.json').read_text());pointer['assembly_sha256']='f'*64
        (cache/'current.json').write_text(json.dumps(pointer),encoding='utf-8')
        with patch('ur3_hand_e_release.CACHE',cache):
            self.assertFalse(get_profile(UR3_HAND_E_ID)['available'])
            with self.assertRaises(ValueError):model_for_profile(UR3_HAND_E_ID)

    def test_store_publishes_operation_in_one_atomic_task_and_reopens_exact_revision(self):
        from dataset import atomic_json
        written=[]
        def observe(path,value):written.append(deepcopy(value));return atomic_json(path,value)
        with patch('dataset.atomic_json',side_effect=observe):task=self.save_task()
        self.assertEqual(len(written),1);self.assertEqual(written[0]['operation_contract'],self.operation)
        reopened=Store(self.root).task('manual')
        self.assertEqual(task,reopened);self.assertEqual(reopened['revision'],task_revision(reopened))
        self.assertEqual(reopened['physics_contract'],self.operation['physics_contract'])
        before=(self.root/'tasks/manual.json').read_bytes()
        changed=deepcopy(self.operation);changed['action_rates'][0]=.8
        with self.assertRaisesRegex(ValueError,'frozen operation'):
            self.store.save_task('manual','Rename','Changed words.',operation_contract=changed)
        self.assertEqual((self.root/'tasks/manual.json').read_bytes(),before)

    def test_normal_initial_selection_and_factory_use_published_operation(self):
        owner=self.runtime()
        selection=dict(id=UR3_HAND_E_BLOCKS,robot_profile_id=UR3_HAND_E_ID,
            operation=dict(id='setup',phase='queued'))
        scenes=Scenes(owner,selection)
        self.assertEqual(scenes.initial,self.scene)
        with patch('runtime.Simulation',return_value=object()) as allocation:
            owner.create_scene(scenes.initial,robot_profile_id=scenes.initial_robot_profile_id)
        model=allocation.call_args.kwargs['robot_model']
        self.assertEqual(model.operation_contract,self.operation);self.assertEqual(model.asset_root,published_directory())

    def test_setup_queues_robot_specific_scene_and_creates_manual_task_transactionally(self):
        owner=self.runtime();owner.scenes=Scenes(owner)
        owner.sim=SimpleNamespace(environment_contract=environment_contract(load_environment('flat')),
            robot_model=None,scene_description=SimpleNamespace(observation_profile=DEFAULT_SENSOR_PROFILE),close=Mock())
        owner.create_scene=lambda document,**kwargs:self.simulation(document)
        workflow=self.workflow(owner)
        accepted=workflow.command('workflow/setup',dict(robot_profile_id=UR3_HAND_E_ID,workstation_id='blocks'))
        self.assertEqual(accepted['operation']['target'],UR3_HAND_E_BLOCKS)
        previous=owner.sim
        owner.scenes.poll()
        self.assertEqual(owner.scenes.operation['phase'],'completed')
        self.assertIsNot(owner.sim,previous)
        task=Store(self.root).task(owner.task_id)
        self.assertEqual(task['workflow']['collection']['method'],'manual')
        self.assertEqual(task['operation_contract'],self.operation)
        self.assertEqual(task['physics_contract'],self.operation['physics_contract'])

    def test_workflow_save_prepare_duplicate_use_real_store_and_reject_teacher(self):
        owner=self.runtime();owner.scenes=Scenes(owner)
        workflow=self.workflow(owner)
        task=workflow.command('workflow/task/save',dict(id='user-manual',title='Blocks',instruction='Move the block manually.',
            workflow=default_workflow('freeform')))
        self.assertEqual(Store(self.root).task(task['id'])['operation_contract'],self.operation)
        clone=workflow.command('workflow/task/duplicate',dict(id=task['id'],new_id='manual-copy'))
        self.assertEqual(clone['operation_contract'],task['operation_contract'])
        prepared=workflow.command('workflow/task/prepare',dict(id=clone['id']))
        self.assertIn('message',prepared)
        with self.assertRaisesRegex(ValueError,'teacher'):
            workflow.command('workflow/task/save',dict(id='auto',title='Auto',instruction='Pick and place the block.',
                workflow=default_workflow('pick-place-left')))
        self.assertFalse((self.root/'tasks/auto.json').exists())

    def test_manual_collection_uses_frozen_operation_and_never_grants_automatic_teacher(self):
        task=self.save_task();owner=self.runtime()
        owner._command('collection/start',dict(task_id=task['id']))
        self.assertTrue(owner.collection)
        with self.assertRaisesRegex(ValueError,'teacher'):
            from robot_profiles import require_capture_scope
            require_capture_scope(task,owner.sim.environment_contract,automatic=True)
        mutated=deepcopy(task);mutated['operation_contract']['action_rates'][0]=.8
        with self.assertRaises(ValueError):require_task_operation(mutated,owner.sim.robot_model.operation_contract)

    def test_actual_sampling_writer_persists_three_views_and_reopens_native_fourteen_state(self):
        task=self.save_task();sim=self.simulation();writer=SamplingWriter(self.root)
        self.addCleanup(writer.close)
        token='manual-cpu-fixture'
        writer.begin(freeze_sample(sim,token,0),task['id'],'manual-cpu-fixture').result(5)
        for _ in range(5):sim.step()
        writer.submit(freeze_sample(sim,token,0))
        episode=writer.finish(token,keep=True).result(5)
        self.assertEqual(episode['frames'],2)
        reopened=Store(self.root);saved=reopened.episodes()[0]
        self.assertEqual(saved['task']['operation_contract'],self.operation)
        frame=json.loads((self.root/'episodes'/saved['id']/'000001.json').read_text())
        self.assertEqual(len(frame['observation']),14);self.assertEqual(len(frame['joint_positions']),16)
        self.assertEqual(frame['hand_e_measured']['raw_fingers']['left']['positions_m'],[-.000009,.003])
        for name in ('head','left_wrist','right_wrist'):
            self.assertTrue((self.root/'episodes'/saved['id']/('000001-'+name+'.png')).is_file())
        with np.load(self.root/'episodes'/saved['id']/'000001-depth.npz') as depths:
            self.assertEqual(set(depths.files),{'head','left_wrist','right_wrist'})
            self.assertTrue(all(depths[name].shape==(480,640) for name in depths.files))
        report=reopened.validate(task['id'])
        self.assertTrue(report['valid'],report['errors'])


if __name__=='__main__':unittest.main()
