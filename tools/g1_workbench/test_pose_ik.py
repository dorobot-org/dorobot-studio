"""Independent forward-kinematic checks of the new opt-in pose solver."""
import copy
import unittest
import numpy as np
from kinematics import URDFKinematics
from nexus_model import scene_document,joint_limits,home_position
from pose_ik import solve_pose
from spatial import rotation_vector


class PoseIK(unittest.TestCase):
    def setUp(self):
        self.kin=URDFKinematics(scene_document());limits=joint_limits()
        self.names=[n for n in limits if n.startswith('left_') and any(k in n for k in ('shoulder','elbow','wrist'))]
        self.bounds=np.asarray([limits[n] for n in self.names]);self.home={n:home_position(n) for n in limits}

    def test_reachable_pose_is_verified_against_independent_forward_kinematics(self):
        target=dict(self.home);target.update(left_shoulder_pitch_joint=-.3,left_elbow_joint=1.2,left_wrist_pitch_joint=.2)
        pose,_=self.kin.forward(target,'left_dex1_base_link',local_point=[.144,0,0])
        initial=copy.deepcopy(self.home)
        solved=solve_pose(self.kin,initial,'left_dex1_base_link',self.names,self.bounds,pose[:3,3],pose[:3,:3],local_point=[.144,0,0],iterations=300)
        measured,_=self.kin.forward(dict(self.home,**solved.joints),'left_dex1_base_link',local_point=[.144,0,0])
        self.assertLess(np.linalg.norm(measured[:3,3]-pose[:3,3]),.0003)
        self.assertLess(np.linalg.norm(rotation_vector(pose[:3,:3]@measured[:3,:3].T)),.003)
        self.assertEqual(initial,self.home)

    def test_unreachable_pose_never_escapes_joint_limits_or_reports_false_convergence(self):
        solved=solve_pose(self.kin,self.home,'left_dex1_base_link',self.names,self.bounds,[10.,10.,10.],np.eye(3),iterations=20)
        values=np.asarray([solved.joints[n] for n in self.names])
        self.assertTrue(np.isfinite(values).all());self.assertTrue((values>=self.bounds[:,0]).all());self.assertTrue((values<=self.bounds[:,1]).all())
        self.assertGreater(solved.position_error,1.)


if __name__=='__main__':unittest.main()
