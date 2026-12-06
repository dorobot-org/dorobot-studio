"""CPU fixtures for source ownership and measured reference-report semantics."""
import copy
from contextlib import nullcontext
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import numpy as np

import zealot_probe as probe
import zealot_stack as stack
from zealot_native import validate_state
from zealot_jobs import training_parameters


class RecordedReference(unittest.TestCase):
    def frames(self):
        from zealot_scene import render_frame
        identity={'backend':'zealot-nexus','robot':{'id':'fixture'}}
        frames=[]
        for sequence in (0,5,10):
            raw=PhysicalFrames().frame();raw['body_names'][0]='pelvis'
            raw.update(sequence=sequence,sim_time=sequence*.02)
            frames.append(render_frame(raw,identity))
        frames[-1].update(terminal=True,fell=True)
        return identity,frames

    def test_playback_uses_recorded_clock_and_preserves_terminal_frame(self):
        from zealot_scene import RecordedReferencePlayback
        identity,frames=self.frames()
        renderer=unittest.mock.MagicMock();renderer.info.return_value={}
        with patch('zealot_contract.reference_identity',return_value=identity):
            view=RecordedReferencePlayback(frames,job_id='fixture',episode=0,renderer_factory=lambda _:renderer)
            self.assertFalse(view.advance(.15));self.assertEqual(view.state()['sequence'],5)
            self.assertTrue(view.advance(.1));self.assertEqual(view.state()['sequence'],10)
            self.assertTrue(view.state()['terminal']);self.assertFalse(view.info()['live_policy'])
            self.assertEqual(view.state()['cameras'],[]);view.close()
        renderer.close.assert_called_once()

    def test_live_head_observer_follows_measured_parent_without_adding_wrist_sensors(self):
        from zealot_scene import LiveReferenceView
        identity,frames=self.frames()
        local=np.eye(4);local[:3,3]=[.1,.2,.3]
        renderer=unittest.mock.MagicMock();renderer.info.return_value={}
        with patch('zealot_contract.reference_identity',return_value=identity), \
                patch('zealot_scene.reference_head_binding',return_value=('pelvis',local,{'parent':'pelvis'})):
            view=LiveReferenceView(frames[0],renderer_factory=lambda _:renderer)
            self.assertEqual(view.state()['cameras'],['head'])
            self.assertEqual(set(view.scene.cameras),{'head'})
            expected=np.asarray(frames[0]['world_from_links']['pelvis'])@local
            np.testing.assert_allclose(view.render_snapshot().world_from_optical['head'],expected)
            np.testing.assert_allclose(view.state()['world_from_optical']['head'],expected)
            updated=copy.deepcopy(frames[1]);updated['world_from_links']['pelvis'][0][3]+=2.
            view.update(updated)
            self.assertAlmostEqual(view.render_snapshot().world_from_optical['head'][0][3],expected[0,3]+2.)
            self.assertEqual(view.state()['observation'],updated['observation'])
            view.close()
        renderer.close.assert_called_once()

    def test_reset_or_backward_time_rejected_before_allocating_renderer(self):
        from zealot_scene import RecordedReferencePlayback
        identity,frames=self.frames()
        for changed in ('reset','backwards','post-terminal','assembly'):
            values=copy.deepcopy(frames)
            if changed=='reset':values[1]['epoch']=2
            if changed=='backwards':values[1].update(sequence=0,sim_time=0.)
            if changed=='post-terminal':values[0].update(terminal=True,fell=True)
            if changed=='assembly':values[1]['world_from_links']['fake-gripper']=np.eye(4).tolist()
            factory=unittest.mock.MagicMock()
            with self.subTest(changed=changed),patch('zealot_contract.reference_identity',return_value=identity):
                with self.assertRaises(ValueError):
                    RecordedReferencePlayback(values,job_id='fixture',episode=0,renderer_factory=factory)
                factory.assert_not_called()


class PhysicalFrames(unittest.TestCase):
    def frame(self):
        return dict(epoch=1,sequence=0,terminal=False,fell=False,terminal_pose_retained=True,
            base_position=[0.,0.,.8],base_rotation_xyzw=[0.,0.,0.,1.],joint_positions=[0.]*12,
            body_positions=[[0.,0.,.8]]*26,body_rotations_xyzw=[[0.,0.,0.,1.]]*26,
            observation=[0.]*395,critic_observation=[0.]*90,policy_action=[0.]*12,
            command=[.3,0.,0.],joint_names=[f'joint{i}' for i in range(12)],
            body_names=[f'body{i}' for i in range(26)],reward=0.,sim_time=0.)

    def test_stale_frames_bad_clocks_and_fake_assembly_are_rejected(self):
        previous=self.frame()
        for name in ('stale','clock','epoch','assembly','bindings','nan','quaternion','terminal'):
            frame=copy.deepcopy(previous);frame.update(sequence=1,sim_time=.02)
            if name=='stale':frame.update(sequence=0,sim_time=0.)
            if name=='clock':frame['sim_time']=.04
            if name=='epoch':frame['epoch']=2
            if name=='assembly':frame['joint_positions']=[0.]*33
            if name=='bindings':frame['body_names'][0]='new-body'
            if name=='nan':frame['body_positions'][0][0]=np.nan
            if name=='quaternion':frame['base_rotation_xyzw']=[0.]*4
            if name=='terminal':frame['fell']=True
            with self.subTest(name=name),self.assertRaises(ValueError):
                validate_state(frame,previous,'step',[.3,0.,0.])

    def test_explicit_reset_requires_new_epoch_and_zero_simulation_clock(self):
        previous=self.frame();previous.update(sequence=20,sim_time=.4,terminal=True,fell=True)
        reset=self.frame();reset['epoch']=2
        validate_state(reset,previous,'reset',[.3,0.,0.])
        reset['epoch']=1
        with self.assertRaises(ValueError):validate_state(reset,previous,'reset',[.3,0.,0.])

    def test_step_budget_is_rounded_to_whole_native_rollouts_and_disclosed(self):
        value=training_parameters(dict(steps=1000,num_envs=32))
        self.assertEqual(value['iterations'],2)
        self.assertEqual(value['environment_steps'],1536)
        self.assertEqual(value['requested_environment_steps'],1000)
        with self.assertRaises(ValueError):training_parameters(dict(n_epochs=4))

    def test_refresh_diagnostic_does_not_accept_presence_flag_strings(self):
        for value in ('0','1',True,2):
            with self.subTest(value=value),self.assertRaises(ValueError):
                probe.baseline_environment([.3,0.,0.],substep_refresh=value)


class MeasuredReference(unittest.TestCase):
    def trajectory(self):
        base = np.zeros((101, 7))
        base[:, 0] = np.arange(101) * .02 * .3
        base[:, 2] = .8
        base[:, 6] = 1.
        return dict(dt=.02, base=base.tolist(), joints=np.zeros((101, 12)).tolist(), resets=[])

    def test_known_translation_is_measured_but_never_certified_as_gait(self):
        result = probe.summarize_rollout(self.trajectory(), np.array([.3, 0., 0.]), 2.)
        self.assertLess(result['planar_velocity_rmse_m_s'], 1e-12)
        self.assertEqual(result['pose_yaw_rate_rmse_rad_s'], 0.)
        self.assertAlmostEqual(result['net_displacement_m'][0], .6)
        self.assertFalse(result['gait_certified'])
        self.assertFalse(result['terminal_pose_retained'])

    def test_reset_teleport_cannot_count_as_velocity_or_forward_progress(self):
        value = self.trajectory()
        value['resets'] = [50]
        for row in value['base'][51:]:
            row[0] += 100.
        result = probe.summarize_rollout(value, np.array([.3, 0., 0.]), 2.)
        self.assertTrue(result['interrupted'])
        self.assertEqual(result['reset_count'], 1)
        self.assertIsNone(result['net_displacement_m'])
        self.assertLess(result['planar_velocity_rmse_m_s'], 1e-10)

    def test_invalid_state_or_reset_indices_are_rejected(self):
        for change in ('nan', 'quaternion', 'frame_count', 'reset'):
            value = self.trajectory()
            if change == 'nan': value['joints'][5][2] = float('nan')
            if change == 'quaternion': value['base'][5][6] = 0.
            if change == 'frame_count': value['base'].pop()
            if change == 'reset': value['resets'] = [100]
            with self.subTest(change=change), self.assertRaises(ValueError):
                probe.summarize_rollout(value, np.array([.3, 0., 0.]), 2.)

    def test_presence_based_experiment_flags_do_not_leak_into_baseline(self):
        scratch=stack.ROOT/'tmp/pr-split/python/baseline-fixtures';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as folder:
            root=Path(folder);asset=root/'zealot/assets/robots/unitree_g1_29dof.xml';asset.parent.mkdir(parents=True)
            asset.write_text('<mujoco/>',encoding='utf-8')
            with patch.object(stack,'STACK',root),patch.dict(os.environ, {'BIPED_LOCK_HELD':'0', 'BIPED_ARM_MOTION':'off',
                                     'KHAL_SKIP_SPIRV':'0', 'BIPED_ACCEL_MOTOR':'1'}):
                env, profile = probe.baseline_environment([.3, 0., 0.])
        for name in ('BIPED_LOCK_HELD', 'BIPED_ARM_MOTION', 'KHAL_SKIP_SPIRV', 'BIPED_ACCEL_MOTOR'):
            self.assertNotIn(name, env)
        self.assertEqual(profile['BIPED_EVAL_CMD'], '0.3,0.0,0.0')
        self.assertEqual(env['BIPED_ROBOT'], 'g1_29dof_agile')
        self.assertEqual(env['KHAL_BACKEND'], 'webgpu')


class SourceOwnership(unittest.TestCase):
    def test_clean_setup_prepares_shader_compiler_before_noninteractive_build(self):
        from types import SimpleNamespace
        directory=stack.ROOT/'tmp/zealot-backend/test-fixtures';directory.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=directory) as temporary:
            root=Path(temporary);sources=root/'sources';(sources/'zealot').mkdir(parents=True)
            events=[]
            def prepare(*args,**kwargs):events.append('compiler')
            def build(*args,**kwargs):events.append('build');return SimpleNamespace(returncode=0)
            with patch.object(stack,'ROOT',root),patch.object(stack,'STACK',sources),patch.object(stack,'WORK',root), \
                    patch.object(stack,'STAMP',sources/'build.json'),patch('manage.lock',return_value=nullcontext()), \
                    patch.object(stack,'prepare_sources',return_value={'features':['gpu'],'binaries':[]}), \
                    patch.object(stack,'current',return_value=False),patch.object(stack,'source_identity',return_value={}), \
                    patch.object(stack,'build_environment',return_value={}), \
                    patch('rust_toolchain.ensure_rust_toolchain',side_effect=prepare) as compiler, \
                    patch.object(stack.subprocess,'run',side_effect=build):
                stack.setup()
            compiler.assert_called_once_with(root,shader_crate=sources/'nexus/crates/nexus_rbd_shaders3d')
            self.assertEqual(events,['compiler','build'])

    def test_existing_different_checkout_is_preserved(self):
        directory = stack.ROOT / 'tmp/zealot-backend/test-fixtures'
        directory.mkdir(parents=True, exist_ok=True)
        spec = copy.deepcopy(stack.specification())
        spec['repos'] = spec['repos'][:1]
        repo = spec['repos'][0]
        with tempfile.TemporaryDirectory(dir=directory) as temporary:
            root = Path(temporary)
            (root / repo['directory']).mkdir()
            def read(command, **kwargs):
                return repo['url'] if command[1] == 'remote' else '0' * 40
            with patch.object(stack, 'STACK', root), patch.object(stack, 'specification', return_value=spec), \
                    patch.object(stack, 'run', side_effect=read) as calls:
                with self.assertRaisesRegex(RuntimeError, 'differs from the source lock'):
                    stack.prepare_sources()
            self.assertTrue((root / repo['directory']).is_dir())
            self.assertTrue(all(call.args[0][1] in ('remote', 'rev-parse') for call in calls.call_args_list))


class OptimizerEvidence(unittest.TestCase):
    def state(self):
        return {'best_ema': np.array([-np.inf]), 'rew_ema': np.array([-.2]),
                'gstep': np.array([40.]), 'iter_done': np.array([1.]),
                'actor.mw_0': np.array([.1])}

    def test_uninitialized_best_reward_is_not_a_nonfinite_network(self):
        counters = probe.validate_training_state({'actor.w_0': np.array([1.])}, self.state())
        self.assertEqual(counters['gstep'], 40)
        self.assertFalse(counters['best_reward_initialized'])

    def test_sentinel_exception_cannot_hide_bad_weights_or_optimizer(self):
        for key in ('actor.w_0', 'actor.mw_0', 'best_ema'):
            weights, state = {'actor.w_0': np.array([1.])}, self.state()
            (weights if key in weights else state)[key] = np.array([np.nan])
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                probe.validate_training_state(weights, state)


if __name__ == '__main__':
    unittest.main()
