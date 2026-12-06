"""Native first-use preparation must precede readiness and preserve Home."""
from test_support import requires_gpu_test
import copy
import importlib.util
from native_simulation import current as native_simulation_current
import unittest
import numpy as np
from unittest.mock import MagicMock,patch
from runtime import Runtime
from simulation import Simulation


class Preparation(unittest.TestCase):
    def fake(self):
        sim=Simulation.__new__(Simulation)
        value=dict(sim_time=0.,sequence=0,model_sha256='model',physics_contract={},
                   observation_profile={'id':'frozen'},camera_calibration={'head':{}},
                   renderer={'id':'nexus'},joint_positions=[0.],joint_velocities=[0.],
                   commanded_positions=[0.],target_positions=[0.],motor_targets=[0.],
                   target=None,end_effectors={})
        sim.state=lambda:copy.deepcopy(value)
        sim.step=lambda dt:value.update(sim_time=dt,sequence=1)
        sim.reset=lambda:value.update(sim_time=0.,sequence=0)
        return sim,value

    def test_preparation_discards_tick_and_records_elapsed_time(self):
        sim,_=self.fake();result=sim.prepare()
        self.assertTrue(result['restored_home']);self.assertEqual(result['discarded_steps'],1)
        self.assertEqual(sim.state()['sequence'],0);self.assertGreaterEqual(result['seconds'],0.)

    def test_unrestored_velocity_and_sensor_recipe_fail_preparation(self):
        for field,bad in [('joint_velocities',[1.]),('observation_profile',{'id':'changed'})]:
            sim,value=self.fake()
            def reset():value.update(sim_time=0.,sequence=0);value[field]=bad
            sim.reset=reset
            with self.assertRaisesRegex(RuntimeError,field):sim.prepare()

    def test_kernel_error_is_not_swallowed(self):
        sim,_=self.fake()
        def fail(dt):raise RuntimeError('native kernel failure')
        sim.step=fail
        with self.assertRaisesRegex(RuntimeError,'native kernel failure'):sim.prepare()

    def test_failed_preparation_never_publishes_a_ready_runtime(self):
        runtime=Runtime.__new__(Runtime)
        runtime.identity={};runtime.lock=MagicMock();runtime.stop=MagicMock();runtime.ready=MagicMock()
        runtime.stop.is_set.return_value=False
        runtime.jobs=MagicMock();runtime.modules=MagicMock();runtime.images={}
        runtime.publish=MagicMock()
        sim=MagicMock();sim.prepare.side_effect=RuntimeError('native initialization failed')
        with patch('runtime.Simulation',return_value=sim):runtime.run()
        self.assertEqual(runtime.snapshot['phase'],'failed')
        self.assertEqual(runtime.startup['phase'],'failed');runtime.publish.assert_not_called()
        sim.close.assert_called_once()

    @unittest.skipUnless(native_simulation_current(),'native backend unavailable')
    @requires_gpu_test
    def test_real_preparation_restores_home_and_next_step_runs(self):
        sim=Simulation()
        try:
            _,rgb,depth=sim.capture();before=sim.state();result=sim.prepare()
            self.assertEqual(before,sim.state());self.assertTrue(result['restored_home'])
            _,after_rgb,after_depth=sim.capture()
            for camera in rgb:
                np.testing.assert_array_equal(rgb[camera],after_rgb[camera])
                np.testing.assert_array_equal(depth[camera],after_depth[camera])
            sim.step();self.assertEqual(sim.sequence,1);self.assertEqual(sim.time,.02)
        finally:sim.close()

    @unittest.skipUnless(native_simulation_current(),'native backend unavailable')
    @requires_gpu_test
    def test_prepared_and_fresh_dynamics_have_equal_measured_trajectory(self):
        prepared=Simulation(render=False);fresh=Simulation(render=False)
        try:
            prepared.prepare()
            for _ in range(5):
                prepared.step();fresh.step()
                np.testing.assert_allclose(prepared.physics.positions,fresh.physics.positions,rtol=0,atol=1e-7)
                np.testing.assert_allclose(prepared.physics.velocities,fresh.physics.velocities,rtol=0,atol=1e-7)
        finally:prepared.close();fresh.close()


if __name__=='__main__':unittest.main()
