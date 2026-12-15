"""CPU metadata/persistence fixtures; these do not qualify native contact or GPU training."""
import copy
import json
from pathlib import Path
import tempfile
import subprocess
import sys
from types import SimpleNamespace
import unittest
import zipfile
from unittest.mock import patch

import numpy as np

from assets import ROOT
from dataset import Store,validate_state
from environment_catalog import load_environment,environment_contract
from g1_23_model import CACHE,custom_model
from physics_contract import physics_contract
from robot_contracts import (freeze_robot_contract,resolve_robot_contract,require_robot_match,
    model_for_profile,legacy_model_identity)
from robot_profiles import G1_ID,G1_23_ID,UR3_ID,get_profile
from scene_profiles import observation_contract
from vla import action_label,validate_checkpoint_task,validate_statistics


class LegacyIdentity(unittest.TestCase):
    def test_missing_metadata_only_resolves_original_reference_hash(self):
        expected=freeze_robot_contract()
        self.assertEqual(resolve_robot_contract({'model_sha256':legacy_model_identity()[1]},verify_model=True),expected)
        with self.assertRaisesRegex(ValueError,'original 29-axis'):
            resolve_robot_contract({'model_sha256':'f'*64},verify_model=True)
        for dimension in (12,14):
            with self.assertRaises(ValueError):
                action_label({'action':[0.]*dimension})

    def test_preparing_profile_and_missing_assets_never_fall_back_to_reference(self):
        self.assertIsNone(model_for_profile(G1_ID))
        for selected in (UR3_ID,):
            with self.subTest(profile=selected),self.assertRaisesRegex(ValueError,'not qualified'):
                model_for_profile(selected)
            with self.assertRaisesRegex(ValueError,'explicit frozen'):
                resolve_robot_contract({'robot_profile_id':selected})
        with patch('robot_profiles._prepared_custom_23',return_value=False):
            with self.assertRaisesRegex(ValueError,'Prepare and verify'):model_for_profile(G1_23_ID)
        with self.assertRaisesRegex(ValueError,'explicit frozen'):resolve_robot_contract({'robot_profile_id':G1_23_ID})


@unittest.skipUnless((CACHE/'current.json').is_file(),'Prepared local custom geometry is optional')
class CustomDataContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.model=custom_model();cls.robot=freeze_robot_contract(cls.model)

    def setUp(self):
        base=ROOT/'tmp/g1-workbench/robot-data-contract-tests';base.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=base);self.addCleanup(self.temp.cleanup)
        self.store=Store(self.temp.name)

    def task(self):
        return self.store.save_task('custom','Custom 23 fixture','Move the left gripper.',robot_contract=self.robot)

    def test_assembly_ready_does_not_claim_hardware_continuous_domain_or_model_skill(self):
        profile=get_profile(G1_23_ID)
        self.assertTrue(profile['available']);self.assertTrue(profile['complete_assembly_ready'])
        self.assertEqual(model_for_profile(G1_23_ID).digest,self.model.digest)
        self.assertFalse(profile['readiness']['learned_policy_success'])
        self.assertFalse(profile['readiness']['continuous_pose_domain']);self.assertFalse(profile['hardware_fit_verified'])
        self.assertIn('自定义仿真装配',profile['title']['zh-CN'])

    def test_custom_automatic_teacher_scope_is_exact_and_manual_remains_user_controlled(self):
        from robot_profiles import require_capture_scope
        from task_workflows import default_workflow,CUSTOM_23_PAD_CENTER_POSTURE,CUSTOM_23_GRASP_POSTURE,CUSTOM_23_MEASURED_PLACEMENT_POSTURE
        workflow=default_workflow('pick-place-left');workflow['posture_profile']=CUSTOM_23_PAD_CENTER_POSTURE
        task=dict(robot_contract=self.robot,instruction='Pick with the left arm.',workflow=workflow)
        environment={'id':'g1-nearbench-blocks'}
        for posture in (CUSTOM_23_PAD_CENTER_POSTURE,CUSTOM_23_MEASURED_PLACEMENT_POSTURE):
            workflow['posture_profile']=posture
            for jitter,yaw in ((0.,0.),(.001,.02)):
                workflow['collection']['variation'].update(position_jitter_m=jitter,yaw_jitter_rad=yaw)
                require_capture_scope(task,environment,automatic=True)
        for posture in (CUSTOM_23_GRASP_POSTURE,'g1-23.custom-unknown.v9','g1.nearbench-topdown.v2'):
            bad=copy.deepcopy(task);bad['workflow']['posture_profile']=posture
            with self.assertRaises(ValueError):require_capture_scope(bad,environment,automatic=True)
        with self.assertRaisesRegex(ValueError,'nearbench'):require_capture_scope(task,{'id':'workcell-garment-safe-v2'},automatic=True)
        bad=copy.deepcopy(task);bad['workflow']['collection']['variation']['position_jitter_m']=.005
        with self.assertRaisesRegex(ValueError,'continuous'):require_capture_scope(bad,environment,automatic=True)
        manual=dict(robot_contract=self.robot,instruction='Record the user controls.',workflow=default_workflow('freeform'))
        require_capture_scope(manual,{'id':'workcell-garment-safe-v2'})
        with self.assertRaisesRegex(ValueError,'user-controlled'):require_capture_scope(manual,environment,automatic=True)

    def frame(self,tick=0):
        positions={c['name']:c['home'] for c in self.model.controller}
        # Deliberately asymmetric slides; state must not be reconstructed from
        # a symmetric half-width or just the first finger.
        positions['left_dex1_finger_joint_1']=.021
        positions['left_dex1_finger_joint_2']=.032
        positions['right_dex1_finger_joint_1']=.030
        positions['right_dex1_finger_joint_2']=.019
        names=list(reversed(positions));targets=[positions[name] for name in names]
        observation=[positions[name] for name in self.robot['action_names'][:-2]]+[
            self.model.width(positions[s+'_dex1_finger_joint_1'],positions[s+'_dex1_finger_joint_2']) for s in ('left','right')]
        return dict(model_sha256=self.model.digest,robot_profile_id=G1_23_ID,robot_contract=copy.deepcopy(self.robot),
            sensor_sampling_contract=copy.deepcopy(self.model.sensor_sampling),joint_names=names,joint_positions=targets[:],
            camera_calibration=copy.deepcopy(self.model.assembly['cameras']),
            target_positions=targets,action_names=self.robot['action_names'],observation=observation,action=observation[:],
            sim_time=tick*.1,sequence=tick,observation_profile=observation_contract('nexus-balanced-rgbd-v2'),
            physics_contract=physics_contract(),environment_contract=environment_contract(load_environment('flat')),
            world_from_objects={},renderer={'backend':'cpu-fixture'},
            end_effectors={s:dict(position=[0.,0.,0.],quaternion_xyzw=[0.,0.,0.,1.]) for s in ('left','right')})

    def test_requested_target_combines_both_slides_and_offset_without_rewriting_state(self):
        frame=self.frame();before=copy.deepcopy(frame)
        label=action_label(frame,'requested_target',robot_model=self.model)
        self.assertEqual(label.shape,(12,))
        self.assertAlmostEqual(label[-2],self.model.width(.021,.032),places=7)
        self.assertAlmostEqual(label[-1],self.model.width(.030,.019),places=7)
        self.assertNotAlmostEqual(label[-2],.021)
        self.assertEqual(frame,before)

    def test_same_tick_goal_generation_labels_next_control_without_frame_lookahead(self):
        from simulation import Simulation
        from sampling import freeze_sample
        sim=Simulation.__new__(Simulation);sim.robot_model=self.model
        sim.names=[c['name'] for c in self.model.controller]
        sim.ranges=np.array([(c['lower'],c['upper']) for c in self.model.controller])
        measured=np.array([c['home'] for c in self.model.controller]);sim.goal=measured.copy()
        sim.physics=SimpleNamespace(positions=measured.copy(),commanded=measured.copy(),sequence=25,time=.5)
        sim.action_ids=[sim.names.index(n) for n in self.robot['action_names'][:-2]]
        before_observation=sim.observation().copy();before_action=sim.action().copy()
        joint=self.robot['action_names'][0];requested=float(sim.goal[sim.names.index(joint)])+.02
        sim.command({joint:requested})
        np.testing.assert_array_equal(sim.observation(),before_observation)
        np.testing.assert_array_equal(sim.action(),before_action)
        def state():
            value=self.frame();value.update(sequence=25,sim_time=.5,joint_names=sim.names,
                joint_positions=sim.physics.positions.tolist(),target_positions=sim.goal.tolist(),
                observation=sim.observation().tolist(),action=sim.action().tolist(),
                target_command_provenance=copy.deepcopy(sim.target_command_provenance))
            return value
        sim.state=state
        sim.render_snapshot=lambda:SimpleNamespace(sequence=25,sim_time=.5,model_sha256=self.model.digest,world_from_optical={})
        sim.renderer=None;sim.scene_description=SimpleNamespace();sim.camera=SimpleNamespace()
        frozen=freeze_sample(sim,'fixture',0)
        self.assertEqual(frozen.state['target_command_provenance']['sequence'],25)
        self.assertEqual(frozen.state['target_command_provenance']['sim_time'],.5)
        self.assertAlmostEqual(action_label(frozen.state,'requested_target',robot_model=self.model)[0],requested,places=6)
        self.assertAlmostEqual(action_label(frozen.state,'slewed_command')[0],before_action[0],places=6)
        self.assertEqual((sim.sequence,sim.time),(25,.5))

    def test_task_and_episode_preserve_exact_native_calibration_and_original_finger_state(self):
        task=self.task();sampling=self.robot['sensor_sampling_contract']
        self.assertEqual(task['robot_contract']['sensor_sampling_contract'],sampling)
        header=self.store.begin('custom','cpu-fixture',self.model.digest,robot_contract=self.robot,sensor_sampling_contract=sampling)
        images={name:np.zeros((480,640,3),np.uint8) for name in self.robot['camera_channels']}
        depths={name:np.zeros((480,640),np.float32) for name in images}
        for tick in range(2):self.store.append(self.frame(tick),images,depths)
        self.store.finish(True,True)
        path=Path(self.temp.name)/'episodes'/header['id']/'000000.json'
        saved=json.loads(path.read_text(encoding='utf-8'))
        self.assertEqual(saved['joint_positions'],self.frame()['joint_positions'])
        self.assertEqual(saved['sensor_sampling_contract'],sampling)
        report=self.store.validate('custom')
        self.assertTrue(report['valid'],report['errors']);self.assertEqual(report['robot_contract'],self.robot)

    def test_custom_offline_bundle_verifies_and_labels_without_source_project_assets(self):
        from vla import export
        self.task();sampling=self.model.sensor_sampling
        self.store.begin('custom','cpu-fixture',self.model.digest,robot_contract=self.robot,sensor_sampling_contract=sampling)
        images={name:np.zeros((480,640,3),np.uint8) for name in self.robot['camera_channels']}
        depths={name:np.zeros((480,640),np.float32) for name in images}
        for tick in range(2):self.store.append(self.frame(tick),images,depths)
        self.store.finish(True,True)
        validation=self.store.validate('custom');output=self.store.root/'export';output.mkdir()
        export(dict(output=str(output),task_id='custom'),self.store,validation)
        target=self.store.root/'unpacked'
        with zipfile.ZipFile(output/'training-bundle.zip') as archive:archive.extractall(target)
        code="import sys;sys.path.insert(0,sys.argv[1]);from train_bundle import verify_bundle;from g1_23_model import custom_model;from vla import action_label;s,_=verify_bundle(sys.argv[2]);m=custom_model();f={'robot_contract':s['robot_contract'],'joint_names':[c['name'] for c in m.controller],'target_positions':[c['home'] for c in m.controller]};assert action_label(f,'requested_target').shape==(12,);assert s['training']['image_augmentation']=='photometric-mild-v1'"
        probe=subprocess.run([sys.executable,'-I','-c',code,str(target/'tools/g1_workbench'),str(target)],
            cwd=target,capture_output=True,text=True,timeout=60)
        self.assertEqual(probe.returncode,0,probe.stderr)

    def test_swapped_morphology_and_sensor_mapping_reject_before_recording(self):
        self.task()
        with self.assertRaisesRegex(ValueError,'differs'):
            self.store.begin('custom','bad',legacy_model_identity()[1])
        self.assertIsNone(self.store.active)
        self.assertEqual(self.store.episodes(),[])
        frame=self.frame();frame['sensor_sampling_contract']['sha256']='0'*64
        with self.assertRaisesRegex(ValueError,'sampling/calibration'):
            validate_state(frame,self.model.digest)
        frame=self.frame();frame.pop('robot_contract');frame.pop('robot_profile_id')
        with self.assertRaises(ValueError):validate_state(frame,self.model.digest)

    def test_existing_task_cannot_be_relabelled_to_another_robot(self):
        self.store.save_task('reference','Reference','Move the left gripper.')
        path=Path(self.temp.name)/'tasks/reference.json';before=path.read_bytes()
        with self.assertRaisesRegex(ValueError,'differs'):
            self.store.save_task('reference','Changed','Move the left gripper.',robot_contract=self.robot)
        self.assertEqual(path.read_bytes(),before)

    def runtime_fixture(self):
        environment=load_environment('flat')
        old=SimpleNamespace(environment=environment,environment_contract=environment_contract(environment),
            robot_model=None,digest=legacy_model_identity()[1],closed=False,
            scene_description=SimpleNamespace(observation_profile='nexus-balanced-rgbd-v2'))
        old.close=lambda:setattr(old,'closed',True)
        runtime=SimpleNamespace(root=self.store.root,workspace='manipulation',store=self.store,sim=old,
            running=False,collection=False,agent=None,replay=None,observer=None,policy=None,native_motion=None,
            modules=SimpleNamespace(active=None,future=None),lease=None,jobs=SimpleNamespace(list=lambda:[]),
            publish=lambda:None,invalidate_preview=lambda:None,error=None,overview_owner=None)
        return runtime,old

    def test_same_scene_robot_transaction_prepares_before_swap_and_freezes_distinct_auto_task(self):
        from scene_runtime import Scenes
        runtime,old=self.runtime_fixture();scenes=Scenes(runtime)
        reference_task=scenes.task(old.environment,'nexus-balanced-rgbd-v2',freeze_robot_contract())
        before=(runtime.root/'tasks'/f'{reference_task}.json').read_bytes()
        candidate=SimpleNamespace(environment=old.environment,environment_contract=old.environment_contract,
            robot_model=self.model,digest=self.model.digest,scene_description=old.scene_description,closed=False)
        candidate.close=lambda:setattr(candidate,'closed',True)
        def prepare():
            self.assertIs(runtime.sim,old)
            self.assertFalse(scenes.preference.exists())
            return {'phase':'ready','scope':'CPU transaction fixture only'}
        candidate.prepare=prepare
        calls=[]
        runtime.create_scene=lambda document,**kw:(calls.append(kw) or candidate)
        # Qualification bypass is explicit and limited to the transaction
        # fixture; the unpatched public rejection is tested above.
        with patch('robot_profiles.require_runnable_profile',side_effect=get_profile):
            response=scenes.command('scene/load',dict(id='flat',robot_profile_id=G1_23_ID,observation_profile='nexus-balanced-rgbd-v2'))
            self.assertEqual(response['operation']['phase'],'queued');self.assertIs(runtime.sim,old)
            scenes.poll()
        self.assertEqual(calls[0]['robot_profile_id'],G1_23_ID)
        self.assertEqual(scenes.operation['phase'],'completed');self.assertIs(runtime.sim,candidate);self.assertTrue(old.closed)
        self.assertNotEqual(runtime.task_id,reference_task)
        self.assertEqual(runtime.store.task(runtime.task_id)['robot_contract'],self.robot)
        self.assertEqual(json.loads(scenes.preference.read_text())['robot_profile_id'],G1_23_ID)
        self.assertEqual((runtime.root/'tasks'/f'{reference_task}.json').read_bytes(),before)

    def test_failed_robot_preparation_preserves_selection_task_and_preference(self):
        from scene_runtime import Scenes
        runtime,old=self.runtime_fixture();scenes=Scenes(runtime);runtime.task_id='unchanged'
        candidate=SimpleNamespace(closed=False)
        candidate.close=lambda:setattr(candidate,'closed',True)
        def fail():raise ValueError('CPU candidate preparation failure')
        candidate.prepare=fail;runtime.create_scene=lambda document,**kw:candidate
        with patch('robot_profiles.require_runnable_profile',side_effect=get_profile):
            scenes.command('scene/load',dict(id='flat',robot_profile_id=G1_23_ID));scenes.poll()
        self.assertEqual(scenes.operation['phase'],'failed');self.assertIs(runtime.sim,old)
        self.assertFalse(old.closed);self.assertTrue(candidate.closed)
        self.assertEqual(runtime.task_id,'unchanged');self.assertFalse(scenes.preference.exists())
        self.assertEqual(runtime.store.tasks(),[])

    def test_policy_statistics_and_package_shapes_are_exact_not_trimmed(self):
        from task_packages import _schemas,_validate_vla_config,_validate_stats
        contract=dict(robot_contract=self.robot,model_sha256=self.model.digest)
        inputs,outputs=_schemas('smolvla',contract)
        self.assertEqual(inputs['state']['shape'],[12]);self.assertEqual(outputs['names'],self.robot['action_names'])
        config=dict(type='smolvla',input_features={'observation.state':dict(shape=[12]),
            **{f'observation.images.camera{i}':dict(shape=[3,480,640]) for i in range(1,4)}},output_features={'action':dict(shape=[12])})
        _validate_vla_config(config,contract)
        wrong=copy.deepcopy(config);wrong['output_features']['action']['shape']=[16]
        with self.assertRaisesRegex(ValueError,'output dimensions'):_validate_vla_config(wrong,contract)
        wrong=copy.deepcopy(config);wrong['output_features'].pop('action')
        with self.assertRaisesRegex(ValueError,'output dimensions'):_validate_vla_config(wrong,contract)
        stats={k:dict(mean=[0.]*12,std=[1.]*12) for k in ('observation.state','action')}
        validate_statistics(stats,12);_validate_stats(stats,12)
        with self.assertRaises(ValueError):validate_statistics(stats,16)
        task=self.task()
        with self.assertRaisesRegex(ValueError,'differs'):
            validate_checkpoint_task(dict(model_sha256=legacy_model_identity()[1]),task,'vla_train','weights')
        with self.assertRaisesRegex(ValueError,'differs'):
            require_robot_match(contract,{'robot_contract':freeze_robot_contract()})


if __name__=='__main__':unittest.main()
