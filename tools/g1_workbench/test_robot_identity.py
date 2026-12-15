"""CPU checks for the 23-axis target and the preserved historical 29-axis asset."""
from pathlib import Path
import json
import unittest
import xml.etree.ElementTree as ET
import numpy as np

from kinematics import URDFKinematics
from spatial import rotation_vector
import robot_identity as identity
import robot_profiles as profiles
from prepare_g1_23_assets import DECLARATION, OUTPUT, checked_file, geometry_ready

ROOT = Path(__file__).resolve().parents[2]


class G1Identity(unittest.TestCase):
    def test_historical_profile_is_explicitly_29_axis_with_unchanged_actions(self):
        profile = profiles.get_profile(profiles.G1_ID)
        self.assertEqual(profile['id'], 'g1u1-fixed-dex1-3cam')
        self.assertEqual(profile['arm_dofs'], [7, 7])
        self.assertEqual(profile['action_dimension'], 16)
        self.assertNotIn('U1', profile['title']['en'])
        self.assertEqual(profile['robot'], 'unitree-g1-29dof-rev-1-0')
        self.assertFalse(profile['source_identity']['commercial_model_verified'])
        identity.verify_assembly_sources(ROOT)

    def test_source_guard_accepts_only_line_ending_transport_changes(self):
        data = (ROOT/'data/g1/g1.urdf').read_bytes()
        for payload in (data, data.replace(b'\r\n', b'\n'), data.replace(b'\r\n', b'\n').replace(b'\n', b'\r\n')):
            identity.checked_source(payload, identity.BODY_SHA256, 'body')
        with self.assertRaisesRegex(ValueError, 'prepare a new version'):
            identity.checked_source(data.replace(b'0.046 0 0', b'0.051 0 0'), identity.BODY_SHA256, 'body')

    def test_23_target_is_separate_and_cannot_load_16_action_data(self):
        target = profiles.get_profile(profiles.G1_23_ID)
        self.assertEqual(target['arm_dofs'], [5, 5])
        self.assertEqual(target['action_dimension'], 12)
        self.assertEqual(target['action_units'], ['rad']*10+['m', 'm'])
        self.assertFalse(target['available'])
        self.assertFalse(target['complete_assembly_ready'])
        self.assertFalse(target['tool_mount_qualified'])
        with self.assertRaisesRegex(ValueError, 'layout differs'):
            profiles.validate_action_layout(profiles.G1_23_ID, profiles.G1_ACTION_NAMES)
        with self.assertRaises(profiles.ProfileUnavailable) as rejected:
            profiles.require_runnable_profile(profiles.G1_23_ID)
        self.assertEqual(rejected.exception.profile_id, profiles.G1_23_ID)

    def test_official_23_topology_has_no_invented_waist_or_wrist_axes(self):
        declaration = json.loads(DECLARATION.read_text(encoding='utf-8'))
        body = DECLARATION.parent/declaration['body_file']
        root = ET.fromstring(checked_file(body, declaration['body_sha256']))
        joints = [j for j in root.findall('joint') if j.get('type') != 'fixed']
        self.assertEqual([j.get('name') for j in joints], declaration['body_joint_names'])
        self.assertEqual(len(joints), 23)
        self.assertEqual([j.get('name') for j in joints if j.get('name').startswith('waist')], ['waist_yaw_joint'])
        for side in ('left', 'right'):
            expected = list(profiles.G1_23_ACTION_NAMES[:5] if side == 'left' else profiles.G1_23_ACTION_NAMES[5:10])
            kinematics = URDFKinematics(root)
            chain = kinematics.chains[side+'_wrist_roll_rubber_hand']
            self.assertEqual([j['name'] for j in chain if j['name'] in expected], expected)
            self.assertEqual([j['axis'].tolist() for j in chain if j['name'] in expected],
                             [[0,1,0],[1,0,0],[0,0,1],[0,1,0],[1,0,0]])
            self.assertNotIn(side+'_wrist_pitch_joint', declaration['body_joint_names'])
            self.assertNotIn(side+'_wrist_yaw_joint', declaration['body_joint_names'])

    def test_actual_23_five_axis_jacobians_and_limits(self):
        declaration = json.loads(DECLARATION.read_text(encoding='utf-8'))
        root = ET.parse(DECLARATION.parent/declaration['body_file']).getroot()
        kinematics = URDFKinematics(root)
        rng = np.random.default_rng(2310)
        for side, names in (('left', profiles.G1_23_ACTION_NAMES[:5]), ('right', profiles.G1_23_ACTION_NAMES[5:10])):
            limits = np.array([[float(root.find(f"joint[@name='{n}']/limit").get(key)) for key in ('lower','upper')] for n in names])
            self.assertTrue(np.isfinite(limits).all())
            self.assertTrue((limits[:,0] < limits[:,1]).all())
            self.assertTrue((limits[:,0] <= 0).all() and (limits[:,1] >= 0).all())
            for values in (limits[:,0], limits[:,1], *(rng.uniform(limits[:,0], limits[:,1]) for _ in range(5))):
                q = dict(zip(names, values))
                pose, jac = kinematics.forward(q, side+'_wrist_roll_rubber_hand', local_point=(.2,0,0), dofs=names)
                self.assertTrue(np.isfinite(pose).all())
                self.assertAlmostEqual(np.linalg.det(pose[:3,:3]), 1., places=11)
                self.assertEqual(jac.shape, (6,5))
                for column, name in enumerate(names):
                    perturbed = dict(q); perturbed[name] += 1e-7
                    following = kinematics.forward(perturbed, side+'_wrist_roll_rubber_hand', local_point=(.2,0,0))[0]
                    numeric = np.r_[(following[:3,3]-pose[:3,3])/1e-7, rotation_vector(following[:3,:3]@pose[:3,:3].T)/1e-7]
                    np.testing.assert_allclose(jac[:,column], numeric, rtol=0, atol=2e-7)

    @unittest.skipUnless((OUTPUT/'prepared.json').is_file(), 'Optional 23-axis geometry cache is not prepared')
    def test_prepared_23_meshes_are_complete_and_hash_checked(self):
        self.assertTrue(geometry_ready())
        declaration = json.loads(DECLARATION.read_text(encoding='utf-8'))
        root = ET.parse(OUTPUT/declaration['body_file']).getroot()
        paths = {i['path'] for i in declaration['files']}
        for mesh in root.iter('mesh'):
            self.assertIn(mesh.get('filename'), paths)
            self.assertTrue((OUTPUT/mesh.get('filename')).is_file())
        record = json.loads((OUTPUT/'prepared.json').read_text(encoding='utf-8'))
        self.assertFalse(record['runnable'])
        self.assertFalse(record['complete_assembly'])


if __name__ == '__main__':
    unittest.main()
