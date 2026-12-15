"""CPU contract tests with real prepared geometry and synthetic native messages."""
from copy import deepcopy
from functools import partial
from pathlib import Path
import os
import unittest
from unittest.mock import Mock

import numpy as np

from environment_runtime import object_matrix
from joint_trajectory import JointPhase
from nexus_physics import NexusPhysics
from physics_contract import CONTACT_VARIANT, physics_contract
from policy_actions import project_policy_action
from rendering import RenderedFrame
from simulation import Simulation
from spatial import wxyz_from_rotation
from test_ur3_hand_e_adapter import fixture_environment
from ur3_hand_e_core import HandERuntimeModel
from ur3_hand_e_model import ACTION_NAMES, CAMERAS, PHYSICAL_NAMES, SLIDERS, HandECandidateModel

MEASUREMENT = dict(schema='dorobot.post-state-measurement.v1',
                   source='nexus-c94e14b-host-serial-kinematics-post-state-v1',
                   phase='post-integrate-and-final-velocity-solve', velocity_frame='world',
                   linear_velocity_point='center-of-mass; upstream solver convention', physics_mutated=False)


class NativeMessages:
    """Replies use a non-URDF import order, asymmetric sliders and actual model FK."""
    def __init__(self, model, scene):
        self.model = model
        self.scene = scene
        self.names = PHYSICAL_NAMES[8:] + PHYSICAL_NAMES[:8]
        self.links = tuple(reversed(model.adapter.links))
        self.closed = False
        self.calls = []
        self.home = model.prepared.targets(model.home_action)
        self.q = dict(self.home)
        self.sequence = 0

    def snapshot(self, commanded):
        q = self.q
        poses = [self.model.adapter.kinematics.forward(q, link)[0] for link in self.links]
        return dict(sequence=self.sequence, time=.02*self.sequence, measurement=deepcopy(MEASUREMENT),
                    positions=[q[n] for n in self.names], velocities=[i*.001 for i in range(16)],
                    commanded=commanded, motor_targets=commanded.copy(),
                    link_positions=[p[:3,3].tolist() for p in poses],
                    link_quaternions=[wxyz_from_rotation(p[:3,:3]).tolist() for p in poses],
                    link_linear_velocities=[[0.]*3 for _ in poses], link_angular_velocities=[[0.]*3 for _ in poses],
                    objects={item['id']:object_matrix(item).tolist() for item in self.scene['objects']})

    def request(self, op, args, **kwargs):
        self.calls.append((op,deepcopy(args)))
        if op == 'init':
            return dict(names=list(self.names),link_names=list(self.links),
                engine=dict(id='dimforge.nexus',version='0.7.0',implementation='rust-native',backend='webgpu',
                            upstream_revision='c94e14bd1a8a20408a1fb159364b57a5347c0198',measurement=deepcopy(MEASUREMENT),
                            timestep=.0025,physics_build=args['physics_build'],deterministic=True),
                contact_profile=deepcopy(args['contact_profile']),robot_contract=deepcopy(args['robot_contract']),
                snapshot=self.snapshot([self.home[n] for n in self.names]))
        if op == 'reset':
            self.sequence = 0
            self.q = dict(self.home, **args.get('joint_positions', {}))
            return self.snapshot([self.q[n] for n in self.names])
        if op == 'slew':
            self.sequence += 1
            self.q.update(dict(zip(self.names,args['targets'],strict=True)))
            self.q.update(dict(zip(SLIDERS['left'],[-.000009,.003],strict=True)))
            return self.snapshot(args['targets'])
        raise AssertionError(op)

    def close(self): self.closed = True


class HandECore(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try: cls.prepared = HandECandidateModel(os.environ.get('NEXUS_HAND_E_ASSET_DIR'))
        except FileNotFoundError: raise unittest.SkipTest('Prepare the pinned Hand-E assets or provide NEXUS_HAND_E_ASSET_DIR')

    def setUp(self):
        self.scene, roles = fixture_environment()
        self.model = HandERuntimeModel(self.prepared, home_action=[.1]*12+[.05,.04],
                                     action_rates=[.9]*12+[.07,.07],environment_roles=roles)
        self.native = NativeMessages(self.model, self.scene)
        self.factory = Mock(return_value=self.native)

    def start(self):
        sim = Simulation(render=False, environment=self.scene, robot_model=self.model,
            physics_factory=partial(NexusPhysics, backend='webgpu',native_factory=self.factory))
        self.addCleanup(sim.close)
        return sim

    def test_actual_model_config_and_permuted_joint_binding(self):
        sim = self.start()
        self.factory.assert_called_once_with(variant=CONTACT_VARIANT)
        op, args = self.native.calls[0]
        self.assertEqual(op, 'init')
        expected = self.model.adapter.build_config(self.model.home_action,self.scene,self.model.environment_roles,
            backend='webgpu',physics_identity=physics_contract('fixed',variant=CONTACT_VARIANT))
        self.assertEqual(args, expected.native_init)
        self.assertNotIn('visual-marker',args['contact_profile']['groups_by_object'])
        self.assertFalse(expected.to_dict()['scene_contract']['implicit_floor'])
        state = sim.state()
        self.assertEqual(state['physics_contract'],physics_contract('fixed',variant=CONTACT_VARIANT))
        self.assertEqual(state['robot_contract']['model_sha256'], self.model.digest)
        self.assertEqual(state['robot_contract']['sensor_sampling_contract'], self.prepared.sensor_sampling)
        self.assertEqual(state['joint_names'],list(self.native.names))
        self.assertEqual(state['action_names'],list(ACTION_NAMES))
        np.testing.assert_allclose(state['action'],self.model.home_action,rtol=0,atol=2e-8)

    def test_one_control_matches_direct_adapter_and_phase_rates_with_all_axis_gravity(self):
        sim = self.start()
        start = self.model.home_action
        phase = JointPhase.begin(0.,start[:12],np.linspace(.15,.42,12),.9)
        _, arms = phase.sample(.02)
        action = [*arms,.025,.035]
        rates = [*phase.slew_rates,.07,.07]
        binding = sim.physics.hand_e_binding
        tau = self.model.adapter.kinematics.gravity_torques(self.native.q,binding.names)
        self.assertEqual(set(tau),set(PHYSICAL_NAMES))
        self.assertGreater(max(abs(tau[n]) for n in ACTION_NAMES[:12]),.001)
        direct = self.model.adapter.slew_args(action,rates,binding,source_model_sha256=self.model.digest,
                                             dt=.02,physical_torque=tau)
        sim.apply_action(action)
        sim.step(.02,action_rates=rates)
        op, actual = self.native.calls[-1]
        self.assertEqual(op,'slew')
        for field in ('targets','rates','torque'):
            np.testing.assert_array_equal(np.asarray(actual[field],dtype=np.float32),np.asarray(direct[field],dtype=np.float32))
        self.assertEqual(actual['dt'],direct['dt'])
        self.assertEqual((sim.sequence,sim.time),(1,.02))
        self.assertEqual(sim.state()['hand_e_control']['last_applied_request']['requested_feedforward'],direct['torque'])

    def test_raw_jaws_ee_and_three_optics_keep_same_native_tick(self):
        sim = self.start()
        sim.step()
        state, frame = sim.state(),sim.render_snapshot()
        self.assertEqual((frame.sequence,frame.sim_time),(state['sequence'],state['sim_time']))
        jaws=state['hand_e_measured']['raw_fingers']['left']
        np.testing.assert_array_equal(jaws['positions_m'],[-.000009,.003])
        self.assertAlmostEqual(state['observation'][12],.05+.000009-.003,places=7)
        ee=state['hand_e_measured']['end_effectors']['left']
        contact=np.asarray(ee['task_contact'])[:3,3]
        base=sim.physics.transforms['left_hand_e_base']
        np.testing.assert_allclose(state['end_effectors']['left']['position'],contact)
        np.testing.assert_allclose(ee['measured_opening_midpoint_world_m'],contact+base[:3,0]*(-.000009-.003)/2)
        self.assertGreater(np.linalg.norm(np.asarray(ee['device_tcp'])[:3,3]-contact),.001)
        for name, link in CAMERAS.items():
            np.testing.assert_array_equal(frame.world_from_optical[name],sim.physics.transforms[link])
        self.assertEqual(state['hand_e_measured']['camera_contract']['head']['display_role'],'external/environment')
        sim.hold()
        self.assertEqual(state['hand_e_measured']['raw_fingers']['left']['positions_m'],[-.000009,.003])
        sim.step()
        self.assertEqual(sim.sequence,2)

    def test_ik_all_three_entry_points_use_named_six_axis_contact_frame(self):
        sim=self.start()
        for side in ('left','right'):
            names,link,_=self.model.arm(side)
            matrix=sim.physics.transforms[link]
            poses=(sim.ik(side,matrix[:3,3]),sim.ik_pose(side,matrix[:3,3],matrix[:3,:3]),
                   sim.ik_grasp_axis(side,matrix[:3,3],matrix[:3,1]))
            for result in poses:
                self.assertEqual(set(result),set(names))
                np.testing.assert_allclose([result[n] for n in names],[.1]*6,atol=1e-7)

    def test_capture_validates_all_camera_names_rgb_and_optical_depth_on_one_snapshot(self):
        sim = self.start()
        sim.step()
        renderer = Mock()
        renderer.info.return_value = {'backend':'CPU fixture'}
        frames = []
        def render(snapshot, name, view, *, depth):
            self.assertTrue(depth)
            frames.append(snapshot)
            return RenderedFrame(snapshot.model_sha256,snapshot.sequence,snapshot.sim_time,name,
                                 np.zeros((480,640,3),dtype=np.uint8),np.full((480,640),.5,dtype=np.float32))
        renderer.render.side_effect = render
        sim.renderer = renderer
        state, rgb, depth = sim.capture()
        self.assertEqual(tuple(rgb),tuple(CAMERAS))
        self.assertEqual(tuple(depth),tuple(CAMERAS))
        self.assertTrue(all(f is frames[0] for f in frames))
        self.assertEqual(state['world_from_optical'],frames[0].world_from_optical)
        self.assertTrue(all(np.all(image==.5) for image in depth.values()))

    def test_wrong_identity_roles_dimensions_or_noncentered_request_never_advances(self):
        sim=self.start()
        for width in (12,16,29):
            with self.assertRaises(ValueError): sim.apply_action([0.]*width)
            with self.assertRaises(ValueError): project_policy_action([0.]*width,robot_model=self.model)
        with self.assertRaises(ValueError): sim.apply_action([False]*14)
        with self.assertRaises(ValueError): sim.command({SLIDERS['left'][0]:.01})
        with self.assertRaises(ValueError): sim.reset(joint_positions={SLIDERS['left'][0]:.01})
        with self.assertRaises(ValueError): sim.step(.01)
        with self.assertRaises(ValueError): sim.step(action_rates=[1.]*14)
        with self.assertRaises(ValueError): sim.set_observation_profile('nexus-balanced-v1')
        self.assertEqual(len(self.native.calls),1)
        self.assertEqual(project_policy_action(self.model.home_action,robot_model=self.model)['projection']['model_sha256'],self.model.digest)
        self.model.environment_roles['visual-marker']='environment'
        with self.assertRaises(ValueError): self.start()
        self.assertEqual(self.factory.call_count,1)
        sim.reset()
        self.assertEqual(sim.sequence,0)

    def test_bad_native_echo_or_poststate_closes_its_owner(self):
        original = self.native.request
        def bad_init(op,args,**kwargs):
            value=original(op,args,**kwargs)
            value['engine']['physics_build']={}
            return value
        self.native.request=bad_init
        with self.assertRaisesRegex(ValueError,'physics build echo'):self.start()
        self.assertTrue(self.native.closed)
        self.native=NativeMessages(self.model,self.scene)
        self.factory.return_value=self.native
        sim=self.start()
        original=self.native.request
        def bad_sample(op,args,**kwargs):
            value=original(op,args,**kwargs)
            value.pop('measurement')
            return value
        self.native.request=bad_sample
        with self.assertRaisesRegex(ValueError,'post-state'):sim.step()
        self.assertTrue(self.native.closed)


class PreviousAperture(unittest.TestCase):
    def test_custom_dex1_width_and_action_projection_keep_the_original_sign_and_joint_pair(self):
        from g1_23_model import CustomDex1Model
        from robot_profiles import G1_23_ACTION_NAMES, G1_23_ID
        arms=G1_23_ACTION_NAMES[:-2]
        ctrl=tuple(dict(name=n,lower=-1.,upper=1.) for n in arms)
        unused=Path('unused-cpu-fixture')
        model=CustomDex1Model(G1_23_ID,unused,None,{},'fixture',ctrl,unused,unused,
                              {'aperture':{'zero_slide_gap_m':.02,'width_bounds_m':(.02,.08)}})
        sim=object.__new__(Simulation)
        sim.robot_model=model
        sim.action_names=list(model.action_names)
        sim.names=list(arms)+[f'{s}_dex1_finger_joint_{n}' for s in ('left','right') for n in (1,2)]
        sim.action_ids=list(range(len(arms)))
        sim.goal=np.zeros(len(sim.names))
        sim.ranges=np.array([[-1.,1.]]*len(sim.names))
        action=[.1]*len(arms)+[.04,.06]
        sim.apply_action(project_policy_action(action,robot_model=model)['action'])
        np.testing.assert_allclose(sim.goal[-4:],[.01,.01,.02,.02])
        np.testing.assert_allclose(sim._action_vector(sim.goal),action)
