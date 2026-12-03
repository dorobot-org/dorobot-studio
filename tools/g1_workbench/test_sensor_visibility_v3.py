"""CPU visibility/validity contract checks; no native renderer or physics."""
import copy
import unittest
import numpy as np
from scene_profiles import (DEFAULT_SENSOR_PROFILE,RGBD_V2_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE,SENSOR_PROFILES,
    OBSERVATION_PROFILES,observation_contract,is_rgbd_sensor_profile,normalize_observation_contract)
from render_nexus import sensor_clip_planes,sensor_channel_contract,mask_sensor_depth
from rendering import renderer_provenance
from native_sensor import NexusViewer


class SensorVisibilityV3(unittest.TestCase):
    def setUp(self):
        self.camera=dict(near=.07,far=.5)
        self.recipe=OBSERVATION_PROFILES[RGBD_V3_SENSOR_PROFILE]

    def test_v2_default_recipe_and_hash_are_frozen(self):
        self.assertEqual(DEFAULT_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE)
        self.assertEqual(len(SENSOR_PROFILES),3)
        self.assertEqual(len(set(SENSOR_PROFILES)),3)
        self.assertEqual(observation_contract(RGBD_V2_SENSOR_PROFILE)['visual_revision'],
            '5bc754dbf5f1c6cb9f24e735d6bc9d361419f1c481eba4be46f902c48021560f')
        self.assertEqual(observation_contract(RGBD_V3_SENSOR_PROFILE)['visual_revision'],
            '77bdcb8f40a1d47b5e5dbdf8e80e150f587de45c6824b1c227e93853dde51b79')
        self.assertNotIn('rgb_geometric_clip_m',OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE])
        self.assertIsNone(sensor_channel_contract(OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE],{'wrist':self.camera}))

    def test_native_projection_uses_small_geometry_planes_without_changing_calibration(self):
        original=copy.deepcopy(self.camera)
        near,far=sensor_clip_planes(self.recipe,self.camera)
        self.assertEqual((near,far),(.005,10.))
        viewer=NexusViewer(8,6,headless=True)
        handle=viewer.add_sensor_camera(8,6,58.,near,far)
        actual=viewer._camera_spec(viewer.cameras[handle])
        self.assertEqual((actual['near'],actual['far']),(.005,10.))
        self.assertEqual(self.camera,original)
        self.assertEqual(sensor_clip_planes(OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE],self.camera),(.07,.5))

    def test_near_foreground_stays_visible_while_depth_invalidates_without_back_return(self):
        # Native first-hit is the red foreground at41mm, not the cyan background
        # at93mm. The mask gets only that first-hit buffer; no farther hit exists
        # in its inputs and it must not invent one.
        rgb=np.array([[[204,88,72],[20,113,128]]],dtype=np.uint8)
        labels=np.array([[20002,20003]],dtype=np.uint32)
        depth=np.array([[.041305,.093486]],dtype=np.float32)
        originals=(rgb.copy(),labels.copy(),depth.copy())
        masked=mask_sensor_depth(depth,self.recipe,self.camera)
        np.testing.assert_array_equal(masked,np.array([[0.,.093486]],dtype=np.float32))
        for actual,expected in zip((rgb,labels,depth),originals):np.testing.assert_array_equal(actual,expected)

    def test_depth_range_is_inclusive_and_preserves_original_head_range(self):
        depth=np.array([[0,.069,.07,.5,.501]],dtype=np.float32)
        np.testing.assert_array_equal(mask_sensor_depth(depth,self.recipe,self.camera),
            np.array([[0,0,.07,.5,0]],dtype=np.float32))
        head=np.array([[.099,.1,10.,10.01]],dtype=np.float32)
        np.testing.assert_array_equal(mask_sensor_depth(head,self.recipe,dict(near=.1,far=10.)),
            np.array([[0,.1,10.,0]],dtype=np.float32))

    def test_v2_depth_values_and_identity_are_unchanged(self):
        depth=np.array([[.041,.093]],dtype=np.float32)
        self.assertIs(mask_sensor_depth(depth,OBSERVATION_PROFILES[RGBD_V2_SENSOR_PROFILE],self.camera),depth)

    def test_nonfinite_depth_is_not_hidden_by_mask(self):
        for value in (float('nan'),float('inf'),-.01):
            with self.assertRaises(ValueError):
                mask_sensor_depth(np.array([[value]],dtype=np.float32),self.recipe,self.camera)

    def test_registered_profile_requires_exact_hash_and_metadata_is_recorded(self):
        for name in (RGBD_V2_SENSOR_PROFILE,RGBD_V3_SENSOR_PROFILE):
            value=observation_contract(name)
            self.assertTrue(is_rgbd_sensor_profile(name));self.assertTrue(is_rgbd_sensor_profile(value))
            self.assertEqual(normalize_observation_contract(value),value)
            for changed in (dict(value,visual_revision='forged'),dict(value,extra=True)):
                self.assertFalse(is_rgbd_sensor_profile(changed))
        self.assertFalse(is_rgbd_sensor_profile('nexus-balanced-v1'))
        self.assertFalse(is_rgbd_sensor_profile('nexus-balanced-rgbd-v999'))
        contract=sensor_channel_contract(self.recipe,{'left_wrist':self.camera,'head':dict(near=.1,far=10.)})
        self.assertEqual(contract['rgb_clip_near_far_m']['left_wrist'],[.005,10.])
        self.assertEqual(contract['depth_valid_range_m']['left_wrist'],[.07,.5])
        provenance=renderer_provenance(dict(sensor_channel_visibility=contract))
        self.assertEqual(provenance['sensor_channel_visibility'],contract)


if __name__=='__main__':unittest.main()
