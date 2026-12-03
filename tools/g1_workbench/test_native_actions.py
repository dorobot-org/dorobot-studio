from test_support import requires_gpu_test
import unittest
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock,patch
import numpy as np
from native_actions import move_end_effector,NativeMotion,catalogue
from simulation import Simulation,ARM_PARTS


class EndEffector(unittest.TestCase):
    results=[]

    @classmethod
    def tearDownClass(cls):
        if not cls.results:return
        destination=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/integration-modules/native-convergence.json'
        destination.parent.mkdir(parents=True,exist_ok=True)
        destination.write_text(json.dumps(dict(cases=cls.results,scope='Actual Dimforge Nexus without rendering; measured native TCP convergence, not hardware safety'),indent=2),encoding='utf-8')

    def finish(self,simulation,controller):
        for _ in range(270):
            state=controller.update(.02)
            if state['phase']!='running':return state
            simulation.step(.02)
        self.fail('Native motion did not terminate within its timeout')

    @requires_gpu_test
    def test_actual_closed_loop_converges_for_both_arms_and_world_axes(self):
        translations=[[.01,0,0],[-.01,0,0],[0,.01,0],[0,-.01,0],[0,0,.01],[0,0,-.01]]
        cases=[(v,[0.,0.,0.]) for v in translations]+[([.01,0,.01],[0,.04,0]),
            ([0.,0.,0.],[.05,0,0]),([0.,0.,0.],[0,-.05,0]),([0.,0.,0.],[0,0,.05]),([0.,0.,0.],[0.,0.,0.])]
        for side in ('left','right'):
            for translation,rotation in cases:
                with self.subTest(side=side,translation=translation,rotation=rotation):
                    simulation=Simulation(render=False)
                    try:
                        before=simulation.physics.positions.copy();model_before=np.stack([simulation.physics.kp,simulation.physics.kd,simulation.physics.effort]).copy()
                        simulation.physics.reset=MagicMock(wraps=simulation.physics.reset)
                        simulation.physics.set_gains=MagicMock(wraps=simulation.physics.set_gains)
                        args=dict(side=side,translation=translation,rotation=rotation)
                        controller=NativeMotion(simulation,args)
                        np.testing.assert_array_equal(simulation.physics.positions,before)
                        self.assertEqual(controller.state()['phase'],'running')
                        state=self.finish(simulation,controller);self.results.append(dict(arguments=args,**state))
                        self.assertEqual(state['phase'],'completed',state)
                        self.assertLess(state['position_error_m'],.003);self.assertLess(state['orientation_error_rad'],.03)
                        self.assertEqual(state['stable_steps'],10)
                        # Completing leaves only a position goal; continued normal
                        # physics must not reveal a transient crossing as success.
                        for _ in range(25):simulation.step()
                        after=controller.state();self.assertLess(after['position_error_m'],.003)
                        self.assertLess(after['orientation_error_rad'],.03)
                        np.testing.assert_array_equal(np.stack([simulation.physics.kp,simulation.physics.kd,simulation.physics.effort]),model_before)
                        # The adapter exposes position targets, not MuJoCo's
                        # qfrc_applied. Prove the controller neither teleports
                        # state nor silently changes the native PD recipe.
                        simulation.physics.reset.assert_not_called()
                        simulation.physics.set_gains.assert_not_called()
                    finally:simulation.close()

    @requires_gpu_test
    def test_pause_and_resume_keep_world_target_and_do_not_advance_timeout(self):
        simulation=Simulation(render=False)
        try:
            controller=NativeMotion(simulation,dict(side='right',translation=[.01,0,.01],rotation=[0,.04,0]))
            for _ in range(8):controller.update();simulation.step()
            simulation.hold();paused=controller.state();positions=simulation.physics.positions.copy()
            for _ in range(30):self.assertEqual(controller.state(),paused)
            np.testing.assert_array_equal(simulation.physics.positions,positions)
            result=self.finish(simulation,controller)
            self.assertEqual(result['phase'],'completed');self.assertEqual(result['target_position'],paused['target_position'])
        finally:simulation.close()

    @requires_gpu_test
    def test_failed_delivery_times_out_on_measured_error_and_cancel_holds(self):
        simulation=Simulation(render=False)
        try:
            with patch.object(simulation,'command',return_value=None):
                controller=NativeMotion(simulation,dict(side='left',translation=[0,0,.03],rotation=[0,0,0]))
                state=self.finish(simulation,controller)
            self.assertEqual(state['phase'],'failed');self.assertGreaterEqual(state['elapsed'],5.)
            self.assertGreater(state['position_error_m'],.003)
            self.results.append(dict(case='blocked-command-delivery',**state))
            simulation.reset();controller=NativeMotion(simulation,dict(side='left',translation=[.01,0,0]))
            controller.update();simulation.step();state=controller.cancel()
            self.assertEqual(state['phase'],'failed');self.assertIn('cancelled',state['message'])
            expected=simulation.physics.positions.copy()
            np.testing.assert_array_equal(simulation.goal,expected)
            goal=simulation.goal.copy();controller.update();np.testing.assert_array_equal(simulation.goal,goal)
        finally:simulation.close()

    @requires_gpu_test
    def test_unreachable_pose_is_rejected_without_mutating_live_targets(self):
        simulation=Simulation(render=False)
        try:
            simulation.physics.reset({f'left_{part}_joint':0. for part in ARM_PARTS})
            simulation.hold()
            before=simulation.physics.positions.copy();goal=simulation.goal.copy()
            # Straight arm cannot extend another 10 cm down while preserving orientation.
            with self.assertRaisesRegex(ValueError,'cannot be reached'):
                NativeMotion(simulation,dict(side='left',translation=[0,0,-.1],rotation=[0,0,0]))
            np.testing.assert_array_equal(simulation.physics.positions,before);np.testing.assert_array_equal(simulation.goal,goal)
        finally:simulation.close()

    @requires_gpu_test
    def test_simulation_without_native_controller_keeps_original_dynamics(self):
        baseline=Simulation(render=False);other=Simulation(render=False)
        try:
            # Failed validation must not install callbacks, change gains, or leave
            # any gravity compensation in the baseline simulation.
            with self.assertRaises(ValueError):NativeMotion(other,dict(side='left',translation=[2,0,0]))
            for simulation in (baseline,other):simulation.command({'left_elbow_joint':.7})
            for _ in range(80):baseline.step();other.step()
            np.testing.assert_array_equal(baseline.physics.positions,other.physics.positions)
            np.testing.assert_array_equal(baseline.physics.velocities,other.physics.velocities)
            for name in ('kp','kd','effort'):
                np.testing.assert_array_equal(getattr(baseline.physics,name),getattr(other.physics,name))
        finally:baseline.close();other.close()

    def test_catalogue_blocks_a_paused_native_operation_and_loading_home(self):
        runtime=SimpleNamespace(store=SimpleNamespace(active=None),agent=None,replay=None,policy=None,observer=None,lease=None,
            native_motion=object(),modules=SimpleNamespace(active=None,future=None,operation=None))
        entries={value['id']:value for value in catalogue(runtime)}
        self.assertFalse(entries['move_end_effector']['available']);self.assertIn('暂停',entries['move_end_effector']['reason'])
        self.assertTrue(entries['resume']['available'])
        runtime.running=True
        self.assertFalse(next(value for value in catalogue(runtime) if value['id']=='resume')['available'])
        runtime.modules.future=object();runtime.modules.operation={'kind':'load'}
        self.assertFalse(next(value for value in catalogue(runtime) if value['id']=='home')['available'])

    @requires_gpu_test
    def test_nonfinite_measured_state_fails_with_json_safe_errors(self):
        simulation=Simulation(render=False)
        try:
            controller=NativeMotion(simulation,dict(side='left',translation=[.01,0,0]))
            simulation.physics.velocities[0]=float('nan')
            state=controller.update()
            self.assertEqual(state['phase'],'failed');self.assertIsNone(state['position_error_m'])
            self.assertIsNone(state['orientation_error_rad']);json.dumps(state,allow_nan=False)
            expected=simulation.physics.positions.copy()
            np.testing.assert_array_equal(simulation.goal,expected)
        finally:simulation.close()

    @requires_gpu_test
    def test_pose_increment_changes_target_without_teleporting_physics(self):
        simulation=Simulation(render=False)
        try:
            before=simulation.physics.positions.copy()
            result=move_end_effector(simulation,dict(side='left',translation=[.01,0,.01],rotation=[0,.04,0]))
            np.testing.assert_array_equal(simulation.physics.positions,before)
            self.assertLess(result['position_residual'],.01)
            self.assertLess(result['rotation_residual'],.05)
            start=np.asarray(simulation.pose('left')['position'])
            for _ in range(70):simulation.step()
            self.assertGreater(np.linalg.norm(np.asarray(simulation.pose('left')['position'])-start),.003)
        finally:simulation.close()

    @requires_gpu_test
    def test_bad_arguments_do_not_change_actuator_targets(self):
        simulation=Simulation(render=False)
        try:
            before=simulation.goal.copy()
            for arguments in [dict(side='left',translation=[10,0,0]),dict(side='left',rotation=[float('nan'),0,0]),dict(side='left',translation=[True,0,0]),dict(side='right',rotation=[0,0,2]),dict(side='other')]:
                with self.subTest(arguments=arguments),self.assertRaises(ValueError):move_end_effector(simulation,arguments)
                np.testing.assert_array_equal(simulation.goal,before)
        finally:simulation.close()


if __name__=='__main__':unittest.main()
