"""Sensor descriptor/byte transport tests; no GPU or image-quality claim."""
import base64
import unittest
from unittest.mock import Mock, patch
import numpy as np

import native_sensor as nx


class SensorTransport(unittest.TestCase):
    def test_v2_projection_requires_native_capability_before_any_render(self):
        viewer,_,_,camera=self.scene();viewer.recipe['projection_clip_space']='webgpu-zero-to-one-v2'
        native=Mock();native.request.return_value={'capabilities':{'binary_channels_v1':True}}
        with patch('native_sensor.NativeSimulation',return_value=native):
            with self.assertRaisesRegex(RuntimeError,'v2 projection'):viewer.render_sensor_camera(camera,depth=True)
        native.close.assert_called_once();self.assertIsNone(viewer._native)
        native.request.assert_called_once();self.assertEqual(native.request.call_args.args[0],'init_sensor')

    def test_private_binary_borrow_is_readonly_and_survives_next_response(self):
        viewer,state,body,camera=self.scene();viewer._binary_channels=True;viewer._native=Mock()
        descriptor=dict(schema='dorobot.sensor-channels.v1',rgb=8*6*3,depth=0,segmentation=0)
        viewer._native.request.return_value=dict(width=8,height=6,_binary_payload=bytes([17])*144,binary_channels=descriptor)
        first,_,_=viewer.render_sensor_camera(camera,_borrow=True)
        self.assertFalse(first.flags.writeable)
        viewer._native.request.return_value=dict(width=8,height=6,_binary_payload=bytes([34])*144,binary_channels=descriptor)
        second,_,_=viewer.render_sensor_camera(camera,_borrow=True)
        self.assertTrue((first==17).all());self.assertTrue((second==34).all())
        owned,_,_=viewer.render_sensor_camera(camera)
        self.assertTrue(owned.flags.writeable);owned[:]=0
        self.assertTrue((second==34).all())

    def test_binary_rgb_depth_and_labels_preserve_exact_bytes(self):
        viewer,state,body,camera=self.scene()
        rgb=np.arange(8*6*3,dtype=np.uint8).reshape(6,8,3)
        depth=np.full((6,8),2.5,dtype='<f4');labels=np.full((6,8),12,dtype='<u4')
        native=Mock();viewer._native=native;viewer._binary_channels=True
        payload=rgb.tobytes()+depth.tobytes()+labels.tobytes()
        native.request.return_value=dict(width=8,height=6,_binary_payload=payload,
            binary_channels=dict(schema='dorobot.sensor-channels.v1',rgb=rgb.nbytes,depth=depth.nbytes,segmentation=labels.nbytes))
        for expected,actual in zip((rgb,depth,labels),viewer.render_sensor_camera(camera,depth=True,segmentation=True)):
            np.testing.assert_array_equal(actual,expected)
        self.assertEqual(native.request.call_args.args[0],'sensor_render_binary')
        native.request.return_value['binary_channels']['depth']+=4
        with self.assertRaisesRegex(RuntimeError,'layout differs'):viewer.render_sensor_camera(camera,depth=True,segmentation=True)

    def scene(self):
        viewer = nx.NexusViewer(8,6).with_backend('webgpu')
        state = nx.NexusState()
        body = state.insert_rigid_body(nx.RigidBodyBuilder.fixed().build(), None, None)
        shape = nx.ColliderBuilder.cuboid(.1,.2,.3).shared_shape()
        viewer.insert_sensor_shape(0,body,shape,nx.Pose.IDENTITY,[.5,.6,.7,1.])
        viewer.set_body_segmentation_id(0,body,12)
        viewer.set_body_casts_shadows(0,body,False)
        state.finalize(viewer)
        camera = viewer.add_sensor_camera(8,6,45.,.1,10.)
        viewer.set_sensor_camera_ambient(camera,.65)
        viewer.set_sensor_camera_ambient_color(camera,[.82,.85,.9])
        viewer.set_sensor_camera_background(camera,[.82,.87,.92,1.])
        return viewer,state,body,camera

    def test_scene_initialization_preserves_geometry_ids_and_materials(self):
        viewer,state,body,camera = self.scene()
        native = Mock()
        with patch.object(nx,'NativeSimulation',return_value=native):
            viewer._start()
        op, args = native.request.call_args.args
        self.assertEqual(op,'init_sensor')
        self.assertEqual(args['bodies'][0]['segmentation_id'],12)
        self.assertFalse(args['bodies'][0]['casts_shadows'])
        np.testing.assert_allclose(args['bodies'][0]['shapes'][0]['size'],[.2,.4,.6])
        self.assertEqual(args['bodies'][0]['shapes'][0]['rgba'],[.5,.6,.7,1.])
        self.assertEqual(args['cameras'][0]['id'],camera)
        self.assertEqual(args['bodies'][0]['id'],body)

    def test_desired_mutations_send_one_render_transaction_with_exact_channels(self):
        viewer,state,body,camera = self.scene()
        rgb = np.arange(8*6*3,dtype=np.uint8).reshape(6,8,3)
        depth = np.full((6,8),2.5,dtype='<f4')
        labels = np.full((6,8),12,dtype='<u4')
        encode = lambda array: base64.b64encode(array.tobytes()).decode('ascii')
        native = Mock()
        native.request.return_value = dict(width=8,height=6,rgb_base64=encode(rgb),
            depth_base64=encode(depth),segmentation_base64=encode(labels))
        viewer._native = native
        state.set_body_pose(viewer,0,body,[1,2,3],[1,0,0,0])
        viewer.set_body_color(0,body,[.1,.2,.3,1.])
        viewer.set_sensor_camera_pose(camera,[4,5,6],[1,0,0,0])
        viewer.sync(state)
        native.request.assert_not_called()
        measured = viewer.render_sensor_camera(camera,depth=True,segmentation=True)
        for expected,actual in zip((rgb,depth,labels),measured):
            np.testing.assert_array_equal(actual,expected)
        native.request.assert_called_once()
        op,args = native.request.call_args.args
        self.assertEqual(op,'sensor_render')
        np.testing.assert_array_equal(np.asarray(args['poses'][body])[:3,3],[1,2,3])
        np.testing.assert_array_equal(np.asarray(args['camera_pose'])[:3,3],[4,5,6])
        self.assertEqual(args['colors'][body],[.1,.2,.3,1.])
        self.assertEqual(args['live_cameras'],[args['camera_spec']])
        viewer.render_sensor_camera(camera,depth=True,segmentation=True)
        self.assertEqual(native.request.call_args.args[1]['poses'],{})
        self.assertEqual(native.request.call_args.args[1]['colors'],{})

    def test_stl_descriptor_uses_existing_asset_without_expanding_json_geometry(self):
        descriptor = nx.ColliderBuilder.stl('/project/mesh.stl',[1.,2.,3.]).shared_shape()
        self.assertEqual(descriptor,dict(kind='mesh',mesh_path='/project/mesh.stl',scale=[1.,2.,3.]))

    def test_malformed_channel_length_is_rejected_and_close_releases_child(self):
        viewer,_,_,camera = self.scene()
        native = Mock()
        native.request.return_value = dict(width=8,height=6,rgb_base64='AA==')
        viewer._native = native
        with self.assertRaisesRegex(RuntimeError,'byte length'):
            viewer.render_sensor_camera(camera)
        viewer.close();viewer.close()
        native.close.assert_called_once()


if __name__ == '__main__':
    unittest.main()
