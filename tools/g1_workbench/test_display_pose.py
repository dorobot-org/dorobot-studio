import json
import time
import unittest
from dataclasses import replace
from unittest.mock import patch

import numpy as np

from display_pose import DisplayPublication, pack_pose, unpack_pose
from environment_catalog import environment_contract, load_environment
from rendering import SceneDescription, SceneSnapshot


class DisplayPoseTest(unittest.TestCase):
    def setUp(self):
        environment=load_environment('flat')
        self.contract=environment_contract(environment)
        self.scene=SceneDescription('model',{}, {},environment=environment)
        pose=np.eye(4);pose[:3,3]=[.25,-.75,1.]
        self.pose=SceneSnapshot('model',13,.325,{'knee':-.5},{'pelvis':pose.tolist()},
            {'head':np.eye(4).tolist()},None,dict(contract=self.contract,world_from_objects={}))
        self.publication=DisplayPublication('rl')
        self.camera=dict(camera_owner='one',follow_anchor=[.25,-.75,1.])

    def publish(self, now, epoch=1):
        self.publication.update(self.scene,self.pose,'stamp',self.camera,epoch,now)

    def test_only_interested_reader_packs_frozen_pose_and_sensor_matrices_stay_private(self):
        now=time.perf_counter()
        self.publish(now)
        self.assertIsNone(self.publication.pose)
        data,code=self.publication.read('scene','one','1',0,False)
        self.assertEqual(code,200)
        identity=json.loads(data)['identity']
        self.publication.reader_until=now+2
        self.publish(now)
        data,code=self.publication.read('pose','one','1',0,True)
        self.assertEqual(code,200)
        header,pose=unpack_pose(data,identity,self.contract)
        self.assertEqual((header['serial'],pose.sequence,pose.sim_time),(1,13,.325))
        self.assertEqual(header['follow_anchor'],self.camera['follow_anchor'])
        self.assertEqual(pose.world_from_optical,{})
        self.assertEqual(pose.joint_positions,self.pose.joint_positions)
        np.testing.assert_array_equal(pose.world_from_links['pelvis'],self.pose.world_from_links['pelvis'])
        with patch('display_pose.pack_pose',side_effect=AssertionError('unchanged poses must be reused')):
            self.publish(now)
        self.assertGreater(self.publication.presenting_until,now)
        self.publication.invalidate()
        self.assertIsNone(self.publication.pose)
        self.assertEqual(self.publication.presenting_until,0.)
        self.publish(now,epoch=2)
        self.assertEqual(self.publication.read('pose','one','1',0,True)[1],409)
        with self.assertRaisesRegex(ValueError,'retired scene'):
            unpack_pose(data,self.publication.identity,self.contract)

    def test_model_environment_and_affine_validation_preserve_measured_identity(self):
        identity=dict(model='model',environment=self.contract['sha256'])
        for changed in (dict(identity,model='other'),dict(identity,environment='other')):
            with self.assertRaisesRegex(ValueError,'model or environment'):
                pack_pose(self.pose,changed,1,None)
        pose=np.eye(4);pose[3,1]=.4
        with self.assertRaisesRegex(ValueError,'rigid pose'):
            pack_pose(replace(self.pose,world_from_links={'pelvis':pose}),identity,1,None)
