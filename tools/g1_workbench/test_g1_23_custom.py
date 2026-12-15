from types import SimpleNamespace
import hashlib
import json
import unittest
import xml.etree.ElementTree as ET

import numpy as np

from g1_23_model import CACHE, SOURCE, custom_model
from kinematics import URDFKinematics
from policy_actions import project_policy_action
from pose_ik import solve_grasp_axis
from robot_profiles import G1_23_ACTION_NAMES
from simulation import Simulation


@unittest.skipUnless((CACHE/'current.json').is_file(), 'Prepare the pinned custom model for geometry tests')
class CustomG123(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.model=custom_model()
        cls.kin=URDFKinematics(cls.model.document)
        cls.home={c['name']:c['home'] for c in cls.model.controller}

    def test_all_body_joints_unchanged_and_gripper_has_distinct_collision_pieces(self):
        source=ET.parse(SOURCE/'g1_23dof_rev_1_0.urdf').getroot()
        actual=self.model.document
        for j in source.findall('joint'):
            if j.get('type')=='fixed':continue
            found=actual.find(f"joint[@name='{j.get('name')}']")
            self.assertEqual(dict(found.attrib),dict(j.attrib))
            self.assertEqual([(a.tag,a.attrib) for a in found],[(a.tag,a.attrib) for a in j])
        self.assertEqual(len(self.model.controller),27)
        for side in ('left','right'):
            for idx in (1,2):
                link=actual.find(f"link[@name='{side}_dex1_finger_link_{idx}']")
                self.assertEqual([c.get('name') for c in link.findall('collision')],['rack','shank','jaw'])
                self.assertEqual(len(link.findall('visual')),1)
            self.assertAlmostEqual(float(actual.find(f"link[@name='{side}_dex1_base_link']/inertial/mass").get('value')),.3649)

    def test_action_round_trip_observes_both_slides_without_padding_or_clamping(self):
        model=self.model
        sim=object.__new__(Simulation)
        sim.robot_model=model
        sim.names=list(self.home)
        sim.action_names=list(model.action_names)
        sim.action_ids=[sim.names.index(n) for n in sim.action_names[:-2]]
        sim.ranges=np.array([(c['lower'],c['upper']) for c in model.controller])
        sim.goal=np.array(list(self.home.values()))
        sim.physics=SimpleNamespace(commanded=sim.goal.copy(),positions=sim.goal.copy())
        action=np.array([self.home[n] for n in G1_23_ACTION_NAMES[:-2]]+[.035,.07])
        sim.apply_action(action)
        sim.physics.commanded=sim.goal.copy()
        np.testing.assert_allclose(sim.action(),action,atol=1e-7)
        sim.physics.positions=sim.goal.copy()
        sim.physics.positions[sim.names.index('left_dex1_finger_joint_2')]+=.001
        self.assertAlmostEqual(sim.observation()[-2],.036,places=6)
        with self.assertRaises(ValueError):sim.apply_action(np.r_[action,[0]*4])
        with self.assertRaises(ValueError):sim.command({'right_gripper':.082})
        projected=project_policy_action(np.r_[action[:-1],.081],robot_model=model)
        self.assertEqual(projected['projection']['clipped_indices'],[11])
        self.assertAlmostEqual(projected['action'][-1],.0800447532)
        self.assertEqual(projected['projection']['model_sha256'],model.digest)

    def test_23_axis_model_cannot_silently_use_historical_top_down_profile(self):
        from grasp_task import _grasp_frame
        from task_workflows import default_workflow,CUSTOM_23_GRASP_POSTURE
        sim=SimpleNamespace(robot_model=self.model)
        task=dict(instruction='Pick with the left arm.',workflow=default_workflow('pick-place-left'))
        with self.assertRaisesRegex(ValueError,'morphology'):_grasp_frame(sim,task)
        task['workflow']['posture_profile']=CUSTOM_23_GRASP_POSTURE
        self.assertEqual(_grasp_frame(sim,task)['model_sha256'],self.model.digest)
        with self.assertRaisesRegex(ValueError,'morphology'):_grasp_frame(SimpleNamespace(robot_model=None),task)

    def test_sensor_contract_exposes_native_and_policy_calibration(self):
        from render_nexus import CameraProjection

        contract = self.model.sensor_sampling.copy()
        digest = contract.pop('sha256')
        payload = json.dumps(contract, sort_keys=True, separators=(',', ':')).encode()
        self.assertEqual(digest, hashlib.sha256(payload).hexdigest())
        self.assertEqual(set(contract['cameras']), {'head', 'left_wrist', 'right_wrist'})
        for name, actual in contract['cameras'].items():
            spec = self.model.assembly['cameras'][name]
            projection = CameraProjection.calibrated(spec['width'], spec['height'], spec['intrinsics'])
            self.assertEqual(actual, projection.info())
            self.assertEqual(actual['depth_axis'], 'optical +Z')
            self.assertEqual(contract['near_far_m'][name], [spec['near'], spec['far']])

    def test_new_default_tracks_pad_center_and_preserves_device_calibration(self):
        from grasp_task import _grasp_frame, _posture_context, _require_context_posture, posture_profile
        from robot_profiles import G1_23_ID, profile_definition
        from task_workflows import CUSTOM_23_GRASP_POSTURE, CUSTOM_23_PAD_CENTER_POSTURE, CUSTOM_23_MEASURED_PLACEMENT_POSTURE, default_workflow

        sim = SimpleNamespace(robot_model=self.model)
        task = dict(instruction='Pick with the left arm.', workflow=default_workflow('pick-place-left'))
        profile = profile_definition(G1_23_ID)
        self.assertEqual(profile['default_grasp_posture'], CUSTOM_23_MEASURED_PLACEMENT_POSTURE)
        task['workflow']['posture_profile'] = CUSTOM_23_GRASP_POSTURE
        legacy = _posture_context(task)
        self.assertNotIn('task_center_gripper_base_x_m', legacy)
        self.assertEqual(posture_profile(task)['teacher_id'], 'g1-23-contact-pick-place-v1')
        frame = _grasp_frame(sim, task)
        task['workflow']['posture_profile'] = CUSTOM_23_PAD_CENTER_POSTURE
        modern = _posture_context(task)
        self.assertEqual(modern['task_center_gripper_base_x_m'], .122)
        self.assertEqual(posture_profile(task)['teacher_id'], 'g1-23-contact-pick-place-v2')
        self.assertEqual(frame, _grasp_frame(sim, task))
        self.assertEqual(frame['grasp_tcp_local_m'], [.142, 0., 0.])
        with self.assertRaisesRegex(ValueError, 'posture'):
            _require_context_posture(task, legacy)
        with self.assertRaisesRegex(ValueError, 'task_center'):
            _require_context_posture(task, dict(modern, task_center_gripper_base_x_m=.142))

    def test_contact_tcp_and_five_axis_jacobian_reach_the_workbench(self):
        points=[[.30,.14,.74],[.30,.17,.74],[.30,.20,.74],[.29,.23,.74],[.28,.26,.74]]
        for side,sign in [('left',1),('right',-1)]:
            names,link,point=self.model.arm(side)
            pose,jac=self.kin.forward(self.home,link,dofs=names)
            np.testing.assert_allclose(pose[:3,3],[.23,sign*.21,.84],atol=5e-5)
            for idx,n in enumerate(names):
                a=dict(self.home);b=dict(self.home);a[n]+=1e-6;b[n]-=1e-6
                dp=(self.kin.forward(a,link)[0][:3,3]-self.kin.forward(b,link)[0][:3,3])/2e-6
                np.testing.assert_allclose(dp,jac[:3,idx],atol=1e-8)
            bounds=[(c['lower'],c['upper']) for c in self.model.controller if c['name'] in names]
            for target in points:
                ik=solve_grasp_axis(self.kin,self.home,link,names,bounds,np.array(target)*[1,sign,1],[0,1,0])
                self.assertLess(ik.position_error,.00016)
                self.assertLess(ik.rotation_error,.0016)


if __name__=='__main__':
    unittest.main()
