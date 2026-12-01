"""Physical outcome gates and common episode setup without GPU/model/service."""
import copy
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch
import numpy as np
from environment_catalog import load_environment,environment_contract
from grasp_task import setup_episode,GraspEvaluator,GraspTeacher,observation_context,posture_profile,FIXED_CONTROLLER_TARGETS,GRASP_TCP_LOCAL,READY_ARM,ROTATION
from nexus_model import joint_limits,home_position
from simulation import Simulation
from spatial import transform
from task_workflows import default_workflow,normalize_workflow


class MeasuredSimulation:
    def __init__(self):
        self.environment=load_environment('g1-nearbench-blocks');self.environment_contract=environment_contract(self.environment)
        self.names=list(joint_limits());self.time=0.;self.sequence=0;self.reset_calls=[];self.target=None
        self.physics=SimpleNamespace(base_mode='fixed',positions=np.asarray([home_position(n) for n in self.names]),velocities=np.zeros(33),
            world_from_objects={o['id']:transform(o['position'],np.eye(3)) for o in self.environment['objects']},
            transforms={'left_dex1_base_link':transform([.2,.2,.8],np.eye(3))})
        self.goal=self.physics.positions.copy();self.pairs=[];self.physics.diagnostic_contacts=self.contacts;self.penetration=0.
        self.physics.diagnostic_geometry=self.geometry
    def geometry(self,links,object_id):
        return dict(available=True,source='parry-current-native-collision-proxy-sat-f64',sim_time=self.time,sequence=self.sequence,
            pairs=[dict(link=name,object_id=object_id,signed_distance_m=-self.penetration) for name in links])
    def reset(self,**kwargs):
        self.reset_calls.append(copy.deepcopy(kwargs));self.time=0.;self.sequence=0
        self.physics.positions=np.asarray([kwargs['joint_positions'][n] for n in self.names]);self.goal=self.physics.positions.copy()
        for name,pose in kwargs['object_poses'].items():self.physics.world_from_objects[name]=np.asarray(pose,dtype=float)
    def command(self,values):
        for name,value in values.items():self.goal[self.names.index(name)]=value
    def pose(self,side):return dict(position=[.2,.2,.8])
    def contacts(self):return dict(available=True,sim_time=self.time,sample_substep_seconds=.0025,normal_contacts=copy.deepcopy(self.pairs))
    def measured(self,time,position,*,bilateral=False,open_jaws=True):
        self.time=time;self.sequence=round(time/.02);self.physics.world_from_objects['block']=transform(position,np.eye(3))
        for i in (1,2):self.physics.positions[self.names.index(f'left_dex1_finger_joint_{i}')]=.0245 if open_jaws else 0.
        self.pairs=[dict(link=f'left_dex1_finger_link_{i}',other_object_id='block',normal_impulse=.005) for i in ((1,2) if bilateral else ())]


class GraspTask(unittest.TestCase):
    def setUp(self):
        self.sim=MeasuredSimulation()
        self.task=dict(id='grasp',instruction='Pick up the red block and put it on the blue target.',
            environment_contract=self.sim.environment_contract,workflow=default_workflow('pick-place-left'))
        self.context=setup_episode(self.sim,self.task,seed=1001,index=2)

    def test_selected_posture_drives_setup_teacher_and_passive_context_without_global_mutation(self):
        from task_workflows import DEFAULT_GRASP_POSTURE,LEGACY_GRASP_POSTURE
        legacy=copy.deepcopy(self.task);legacy['workflow'].pop('posture_profile')
        before_arm=copy.deepcopy(READY_ARM);before_rotation=ROTATION.copy()
        for task,profile_id,teacher_id in ((legacy,LEGACY_GRASP_POSTURE,'contact-pick-place-v2'),
                                          (self.task,DEFAULT_GRASP_POSTURE,'contact-pick-place-v3')):
            with self.subTest(profile=profile_id):
                profile=posture_profile(task);context=setup_episode(self.sim,task,seed=42)
                self.assertEqual(context['posture_profile'],profile_id)
                self.assertEqual(context['ready_pose_id'],profile['ready_pose_id'])
                self.assertEqual(context['reference_teacher']['id'],teacher_id)
                self.assertEqual(context['rotation_world_from_gripper'],profile['rotation_world_from_gripper'])
                for name,value in profile['ready_arm'].items():self.assertEqual(context['initial_robot_positions'][name],value)
                passive=observation_context(self.sim,task)
                self.assertEqual(passive['posture_profile'],profile_id)
                self.assertEqual(passive['rotation_world_from_gripper'],context['rotation_world_from_gripper'])
                self.sim.ik_pose=Mock(return_value=profile['ready_arm'])
                self.sim.physics.gravity_torques=Mock(return_value={name:0. for name in profile['ready_arm']})
                self.sim.physics.kp=np.ones(len(self.sim.names));self.sim.ranges=np.asarray([joint_limits()[n] for n in self.sim.names])
                teacher=GraspTeacher(self.sim,task,context)
                with patch.object(self.sim,'command') as command:
                    self.assertFalse(teacher.update()['done']);command.assert_called_once()
                np.testing.assert_array_equal(self.sim.ik_pose.call_args.args[2],profile['rotation_world_from_gripper'])
        self.assertEqual(READY_ARM,before_arm);np.testing.assert_array_equal(ROTATION,before_rotation)

    def test_context_posture_mismatch_is_rejected_before_teacher_or_policy_scoring(self):
        legacy=copy.deepcopy(self.task);legacy['workflow'].pop('posture_profile')
        legacy_context=setup_episode(self.sim,legacy,seed=42)
        for task,context in ((self.task,legacy_context),(legacy,self.context)):
            with self.assertRaisesRegex(ValueError,'posture_profile'):GraspEvaluator(task,context)
            with self.assertRaisesRegex(ValueError,'posture_profile'):GraspTeacher(self.sim,task,context)
        historical=copy.deepcopy(legacy_context)
        for key in ('posture_profile','grasp_rotation_id','rotation_world_from_gripper'):historical.pop(key)
        GraspEvaluator(legacy,historical)
        changed=copy.deepcopy(self.context);changed['rotation_world_from_gripper']=ROTATION.tolist()
        with self.assertRaisesRegex(ValueError,'rotation'):GraspEvaluator(self.task,changed)
        changed=copy.deepcopy(self.context);changed.pop('grasp_rotation_id')
        with self.assertRaisesRegex(ValueError,'grasp_rotation_id'):GraspEvaluator(self.task,changed)

    def test_model_compatibility_rejects_both_posture_directions_before_inference_or_resume(self):
        from physics_contract import physics_contract
        from scene_profiles import observation_contract
        from vla import validate_checkpoint_task
        legacy=copy.deepcopy(self.task);legacy['workflow'].pop('posture_profile')
        for source,target in ((legacy,self.task),(self.task,legacy)):
            source=copy.deepcopy(source);target=copy.deepcopy(target)
            for task in (source,target):task.update(physics_contract=physics_contract(),observation_profile=observation_contract('nexus-balanced-v1'))
            manifest=dict(task=source,environment_contract=source['environment_contract'],physics_contract=source['physics_contract'],observation_profile=source['observation_profile'])
            for kind in ('vla_test','vla_train'):
                with self.subTest(kind=kind),self.assertRaisesRegex(ValueError,'goal/success'):
                    validate_checkpoint_task(manifest,target,kind)
            validate_checkpoint_task(manifest,source,'vla_test')
            # Explicit initialization is a new training run, not model acceptance.
            validate_checkpoint_task(manifest,target,'vla_train','weights')

    def test_five_positions_share_robot_start_state_and_keep_resets_explicit(self):
        starts=[];objects=[]
        for index in range(5):
            context=setup_episode(self.sim,self.task,seed=42,index=index)
            starts.append(self.sim.physics.positions.copy());objects.append(np.asarray(context['initial_object_pose'])[:3,3])
            self.assertEqual(self.sim.time,0.);self.assertEqual(self.sim.sequence,0)
            self.assertEqual(context['position_index'],index)
            self.assertEqual(context['generation_method'],'native-contact-episode-setup')
            self.assertEqual(context['fixed_controller_targets'],FIXED_CONTROLLER_TARGETS)
            self.assertEqual(context['grasp_tcp_local_m'],list(GRASP_TCP_LOCAL))
        for row in starts[1:]:np.testing.assert_array_equal(starts[0],row)
        self.assertGreater(np.ptp(np.asarray(objects)[:,1]),.1)
        self.assertEqual(len(self.sim.reset_calls),6)
        first=setup_episode(self.sim,self.task,seed=7,index=1)
        second=setup_episode(self.sim,self.task,seed=7,index=1)
        self.assertEqual(first['initial_object_pose'],second['initial_object_pose'])

    def test_placement_without_contact_lift_cannot_be_success(self):
        evaluator=GraspEvaluator(self.task,self.context)
        for tick in range(1,11):
            self.sim.measured(tick*.1,[.3,.16,.74]);result=evaluator.update(self.sim)
            self.assertIsNone(result['success']);self.assertFalse(result['lift_verified'])
        self.assertEqual(result['held_seconds'],0.)

    def test_bilateral_lift_then_release_and_stability_are_all_required(self):
        evaluator=GraspEvaluator(self.task,self.context)
        self.sim.measured(.1,[.3,.2,.78],bilateral=True,open_jaws=False);lift=evaluator.update(self.sim)
        self.assertTrue(lift['lift_verified']);self.assertIsNone(lift['success'])
        self.sim.measured(.2,[.3,.16,.74],bilateral=True,open_jaws=False)
        self.assertFalse(evaluator.update(self.sim)['released'])
        self.sim.measured(.3,[.3,.16,.74]);result=evaluator.update(self.sim)
        self.assertTrue(result['released']);self.assertIsNone(result['success'])
        self.sim.measured(.4,[.3,.16,.74]);self.assertIsNone(evaluator.update(self.sim)['success'])
        self.sim.measured(.5,[.3,.16,.74]);result=evaluator.update(self.sim)
        self.assertTrue(result['done']);self.assertTrue(result['success'])
        self.assertIn('pose-difference',result['velocity_semantics'])
        self.assertEqual(result['contact_sample']['sim_time'],.5)

    def test_motion_unstable_robot_or_invalid_policy_action_reset_hold(self):
        evaluator=GraspEvaluator(self.task,self.context)
        self.sim.measured(.1,[.3,.2,.78],bilateral=True,open_jaws=False);evaluator.update(self.sim)
        self.sim.measured(.2,[.3,.16,.74]);evaluator.update(self.sim)
        self.sim.measured(.3,[.3,.16,.74]);self.sim.physics.velocities[0]=.3
        self.assertEqual(evaluator.update(self.sim)['held_seconds'],0.)
        self.sim.physics.velocities[:]=0.;self.sim.measured(.4,[.3,.16,.74])
        self.assertEqual(evaluator.update(self.sim,valid_action=False)['held_seconds'],0.)

    def test_generic_tcp_cannot_substitute_for_real_contact_frame_clearance(self):
        evaluator=GraspEvaluator(self.task,self.context)
        self.sim.measured(.1,[.3,.2,.78],bilateral=True,open_jaws=False);evaluator.update(self.sim)
        self.sim.measured(.2,[.3,.16,.74]);evaluator.update(self.sim)
        self.sim.physics.transforms['left_dex1_base_link'][2,3]=.765
        for tick in range(3,9):
            self.sim.measured(tick*.1,[.3,.16,.74]);result=evaluator.update(self.sim)
            self.assertFalse(result['released']);self.assertIsNone(result['success'])

    def test_stale_contact_timestamp_and_unknown_scene_fail_early(self):
        evaluator=GraspEvaluator(self.task,self.context);self.sim.measured(.1,[.3,.2,.78])
        contacts=self.sim.contacts();contacts['sim_time']=0.
        with self.assertRaisesRegex(ValueError,'physics tick'):evaluator.update(self.sim,contacts=contacts)
        wrong=copy.deepcopy(self.task);wrong['environment_contract']=environment_contract(load_environment('flat'))
        before=len(self.sim.reset_calls)
        with self.assertRaisesRegex(ValueError,'environment differs'):setup_episode(self.sim,wrong,seed=1)
        self.assertEqual(len(self.sim.reset_calls),before)

    def test_pause_hold_preserves_only_explicit_fixed_task_targets(self):
        sim=Simulation.__new__(Simulation);sim.names=['waist_pitch_joint','left_elbow_joint']
        sim.physics=SimpleNamespace(positions=np.asarray([.01,.8]));sim.fixed_task_targets=FIXED_CONTROLLER_TARGETS
        sim.hold();np.testing.assert_array_equal(sim.goal,[-.05,.8])
        sim.fixed_task_targets={};sim.hold();np.testing.assert_array_equal(sim.goal,[.01,.8])

    def test_geometry_violation_between_capture_ticks_latches_and_cannot_be_cleared_by_release(self):
        evaluator=GraspEvaluator(self.task,self.context);evaluator.update(self.sim)
        self.sim.measured(.02,[.3,.2,.74]);self.sim.penetration=.0025;immediate=evaluator.update(self.sim)
        self.assertTrue(immediate['done']);self.assertFalse(immediate['success'])
        self.assertEqual(immediate['sim_time'],.02)
        self.assertEqual(immediate['contact_sample']['sim_time'],.02)
        self.sim.penetration=0.;self.sim.measured(.1,[.3,.16,.74]);result=evaluator.update(self.sim)
        self.assertFalse(result['success']);self.assertTrue(result['done'])
        self.assertTrue(result['geometry_quality']['violation_latched'])
        self.assertEqual(result['geometry_quality']['max_observed_penetration_m'],.0025)

    def test_geometry_needs_both_finger_proxies_at_the_exact_current_native_tick(self):
        evaluator=GraspEvaluator(self.task,self.context)
        original=self.sim.physics.diagnostic_geometry
        def stale(links,object_id):
            result=original(links,object_id);result['sim_time']=-1.;return result
        self.sim.physics.diagnostic_geometry=stale
        with self.assertRaisesRegex(ValueError,'physics tick'):evaluator.update(self.sim)

    def test_geometry_reads_each_new_twenty_ms_tick_once_while_hold_score_stays_ten_hz(self):
        measure=Mock(wraps=self.sim.physics.diagnostic_geometry);self.sim.physics.diagnostic_geometry=measure
        evaluator=GraspEvaluator(self.task,self.context);evaluator.update(self.sim);evaluator.update(self.sim)
        self.assertEqual(measure.call_count,1)
        self.sim.measured(.02,[.3,.2,.74]);self.sim.penetration=.001
        result=evaluator.update(self.sim);evaluator.update(self.sim)
        self.assertEqual(measure.call_count,2)
        self.assertEqual(result['geometry_quality']['native']['sim_time'],.02)
        self.assertEqual(result['geometry_quality']['max_observed_penetration_m'],.001)
        self.assertEqual(result['held_seconds'],0.)

    def test_balanced_variation_contract_rejects_duplicates_bad_count_and_wrong_object(self):
        value=default_workflow('pick-place-left');self.assertEqual(normalize_workflow(value),value)
        for count in (True,'50',49):
            changed=copy.deepcopy(value);changed['collection']['target_episodes']=count
            with self.assertRaises(ValueError):normalize_workflow(changed)
        changed=copy.deepcopy(value);changed['collection']['variation']['object_positions_m'][0]=changed['collection']['variation']['object_positions_m'][1]
        with self.assertRaises(ValueError):normalize_workflow(changed)


if __name__=='__main__':unittest.main()
