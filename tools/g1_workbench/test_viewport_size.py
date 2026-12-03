"""Overview canvas allocation boundaries and transactional camera replacement."""
import unittest
from types import SimpleNamespace
from unittest.mock import Mock
import numpy as np
from rendering import normalize_viewport_size,overview_frame_size,SceneDescription,OrbitView,RenderedFrame,SceneSnapshot
from render_nexus import _NexusScene,CameraProjection


class ViewportSize(unittest.TestCase):
    def test_limits_preserve_aspect_with_only_integer_pixel_rounding(self):
        for requested in [(128,128),(4096,128),(128,4096),(4096,4096),(2560,1440),(1600,900)]:
            with self.subTest(requested=requested):
                width,height=normalize_viewport_size(requested)
                self.assertLessEqual(max(width,height),1920)
                self.assertLessEqual(width*height,1920*1080)
                scale=min(width/requested[0],height/requested[1])
                self.assertLessEqual(abs(width-requested[0]*scale),1.01)
                self.assertLessEqual(abs(height-requested[1]*scale),1.01)
        self.assertEqual(normalize_viewport_size([1600,900]),(1600,900))

    def test_invalid_or_unbounded_requests_are_rejected(self):
        for value in (None,'1600x900',[],[1600],[1600,900,2],[True,900],[1600.,900],[127,900],[4097,900],[-1,900]):
            with self.subTest(value=value),self.assertRaises(ValueError):normalize_viewport_size(value)

    def test_dynamic_size_validates_only_overview(self):
        scene=SceneDescription('model',{},{});view=OrbitView(viewport_size=(960,540))
        snapshot=SceneSnapshot('model',0,0.,{},{},{},None)
        overview=RenderedFrame('model',0,0.,'overview',np.zeros((540,960,3),np.uint8))
        overview.validate(scene,snapshot,'overview',False,view)
        sensor=RenderedFrame('model',0,0.,'head',np.zeros((480,640,3),np.uint8))
        sensor.validate(scene,snapshot,'head',False,view)
        self.assertEqual(overview_frame_size(scene), (1280,960))
        with self.assertRaises(ValueError):overview.validate(scene,snapshot,'overview',False)

    def test_odd_canvas_uses_exact_native_dimensions_without_sensor_padding(self):
        projection=CameraProjection.perspective(1163,855)
        self.assertEqual((projection.native_width,projection.native_height),(1163,855))
        rgb=np.zeros((855,1163,3),np.uint8)
        self.assertEqual(projection.remap(rgb)[0].shape,rgb.shape)
        self.assertEqual(projection.intrinsics[0][0],projection.intrinsics[1][1])

    def native(self):
        native=_NexusScene.__new__(_NexusScene)
        native.scene=SceneDescription('model',{},{});native.viewer=Mock()
        native.viewer.add_sensor_camera.return_value=9;native.viewer.remove_sensor_camera.return_value=True
        native.cameras={'overview':4};native.recipe=dict(ambient=.5,ambient_color=[1,1,1],background=[0,0,0,1])
        native.projections={'overview':SimpleNamespace(width=1280,height=960)}
        return native

    def test_equal_sizes_do_not_reallocate_and_replacement_releases_old_camera(self):
        native=self.native();native._resize_overview(OrbitView())
        native.viewer.add_sensor_camera.assert_not_called()
        native._resize_overview(OrbitView(viewport_size=(960,540)))
        native.viewer.remove_sensor_camera.assert_called_once_with(4)
        self.assertEqual(native.cameras['overview'],9)
        p=native.projections['overview'];self.assertEqual(p.intrinsics[0][0],p.intrinsics[1][1])
        native._resize_overview(OrbitView(viewport_size=(960,540)))
        native.viewer.add_sensor_camera.assert_called_once()

    def test_failed_initialization_releases_new_camera_and_keeps_old_handle(self):
        native=self.native();native.viewer.set_sensor_camera_ambient.side_effect=RuntimeError('allocation failed')
        with self.assertRaisesRegex(RuntimeError,'allocation failed'):
            native._resize_overview(OrbitView(viewport_size=(960,540)))
        native.viewer.remove_sensor_camera.assert_called_once_with(9)
        self.assertEqual(native.cameras['overview'],4)

    def test_failed_old_camera_removal_reclaims_new_camera_and_keeps_old_mapping(self):
        native=self.native();native.viewer.remove_sensor_camera.side_effect=[False,True]
        with self.assertRaisesRegex(RuntimeError,'release the old'):
            native._resize_overview(OrbitView(viewport_size=(960,540)))
        self.assertEqual([call.args for call in native.viewer.remove_sensor_camera.call_args_list],[(4,),(9,)])
        self.assertEqual(native.cameras['overview'],4)


if __name__=='__main__':unittest.main()
