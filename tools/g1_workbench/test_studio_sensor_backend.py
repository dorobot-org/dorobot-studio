"""Sensor diagnostic selection never rewrites the physics/parent environment."""
import os
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

from native_sensor import NexusViewer


class SensorBackendScope(unittest.TestCase):
    def viewer(self):
        viewer=NexusViewer(64,48);viewer.state=SimpleNamespace(bodies={})
        return viewer

    def test_default_retains_original_constructor_and_environment(self):
        with patch.dict(os.environ,{'WGPU_BACKEND':'dx12'},clear=True),patch('native_sensor.NativeSimulation') as native:
            native.return_value.request.return_value=dict(capabilities=dict(binary_channels_v1=True))
            self.viewer()._start();native.assert_called_once_with()
            self.assertEqual(os.environ['WGPU_BACKEND'],'dx12')

    def test_explicit_vulkan_and_all_apply_only_to_sensor_child(self):
        for selected in ('vulkan','all'):
            with self.subTest(selected=selected),patch.dict(os.environ,{'WGPU_BACKEND':'dx12','DOROBOT_ROBOTICS_SENSOR_WGPU_BACKEND':selected},clear=True),patch('native_sensor.NativeSimulation') as native:
                native.return_value.request.return_value=dict(capabilities=dict(binary_channels_v1=True))
                self.viewer()._start();child=native.call_args.kwargs['_environment']
                if selected=='vulkan':self.assertEqual(child['WGPU_BACKEND'],'vulkan')
                else:self.assertNotIn('WGPU_BACKEND',child)
                self.assertEqual(os.environ['WGPU_BACKEND'],'dx12')


if __name__=='__main__':unittest.main()
