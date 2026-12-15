"""Visual profiles must not change canonical physics or sensor calibration."""
import unittest
from dataclasses import replace

import numpy as np

from assets import ASSETS
from nexus_model import model_contract, scene_document
from rendering import SceneDescription, SceneSnapshot, RenderedFrame
from scene_profiles import (LEGACY, default_view, profile, observation_contract,
                            normalize_observation_contract)


class SceneProfileTests(unittest.TestCase):
    def test_corrected_sensor_profile_has_a_new_hash_and_preserves_frozen_v1(self):
        from scene_profiles import DEFAULT_SENSOR_PROFILE,RGBD_V2_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE,OBSERVATION_PROFILES
        from simulation import Simulation,DEFAULT_OBSERVATION_PROFILE
        self.assertEqual(observation_contract('nexus-balanced-v1'),dict(id='nexus-balanced-v1',
            visual_revision='8e3a47c58c31d6dcac901dff1dd5952cbf8b7432e0528d8a508b0d9961c6e3bb'))
        self.assertNotIn('projection_clip_space',OBSERVATION_PROFILES['nexus-balanced-v1'])
        self.assertEqual(OBSERVATION_PROFILES[DEFAULT_SENSOR_PROFILE]['projection_clip_space'],'webgpu-zero-to-one-v2')
        self.assertNotEqual(observation_contract(DEFAULT_SENSOR_PROFILE),observation_contract('nexus-balanced-v1'))
        self.assertEqual(DEFAULT_OBSERVATION_PROFILE,DEFAULT_SENSOR_PROFILE)
        self.assertEqual(DEFAULT_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE)
        for name in ('nexus-balanced-v1',RGBD_V2_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE):self.assertEqual(Simulation._profile(name),observation_contract(name))
        with self.assertRaises(ValueError):Simulation._profile('legacy-v1')

    def test_profiles_are_explicit_versioned_and_legacy_data_stays_identifiable(self):
        self.assertEqual(profile('auto')['id'], 'vla-lab-v1')
        self.assertEqual(profile('auto', 'floating')['id'], 'rl-arena-v1')
        self.assertEqual(profile(LEGACY), {'id': LEGACY, 'visual_revision': LEGACY})
        self.assertNotEqual(profile('auto')['visual_revision'], profile('auto', 'floating')['visual_revision'])
        self.assertNotEqual(observation_contract('nexus-balanced-v1'), observation_contract('balanced-v1'))
        self.assertEqual(normalize_observation_contract(None), observation_contract(LEGACY))
        new = observation_contract('nexus-balanced-v1')
        self.assertEqual(normalize_observation_contract(new), new)
        with self.assertRaisesRegex(ValueError, 'revision'):
            normalize_observation_contract(dict(new, visual_revision='old'))
        for invalid in ['modern', '', None]:
            with self.assertRaises(ValueError):
                profile(invalid)

    def test_profile_selection_preserves_canonical_asset_and_physics_identity(self):
        source = ASSETS/'g1_workbench.urdf'
        original = source.read_bytes()
        for mode in ('fixed', 'floating'):
            contract, digest = model_contract(mode)
            root = scene_document(mode)
            joints = {joint.get('name'): joint.attrib for joint in root.findall('joint')}
            for selected in ('auto', 'vla-lab-v1', 'rl-arena-v1'):
                profile(selected, mode)
                default_view(selected, mode)
                self.assertEqual(model_contract(mode), (contract, digest))
                self.assertEqual({joint.get('name'): joint.attrib for joint in scene_document(mode).findall('joint')}, joints)
                self.assertEqual(source.read_bytes(), original)

    def test_default_views_are_independent_values(self):
        a = default_view(); b = default_view()
        a.lookat[:] = 100
        self.assertLess(np.linalg.norm(b.lookat), 2)
        self.assertGreater(default_view(base_mode='floating').distance, b.distance)
        self.assertEqual(default_view(LEGACY).distance, 2.1)

    def test_overview_resolution_is_independent_of_sensor_frame_contract(self):
        scene = SceneDescription('test', {}, {})
        snapshot = SceneSnapshot('test', 1, .1, {}, {}, {}, None)
        self.assertEqual(scene.frame_size('head'), (640, 480))
        self.assertEqual(scene.frame_size('overview'), (1280, 960))
        sensor = RenderedFrame('test', 1, .1, 'head', np.zeros((480, 640, 3), np.uint8))
        overview = RenderedFrame('test', 1, .1, 'overview', np.zeros((960, 1280, 3), np.uint8))
        sensor.validate(scene, snapshot, 'head', False)
        overview.validate(scene, snapshot, 'overview', False)
        with self.assertRaisesRegex(ValueError, 'RGB'):
            replace(overview, rgb=sensor.rgb).validate(scene, snapshot, 'overview', False)
        self.assertEqual(replace(scene, overview_profile=LEGACY).frame_size('overview'), (640, 480))


if __name__ == '__main__':
    unittest.main()
