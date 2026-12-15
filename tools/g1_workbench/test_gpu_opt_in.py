"""Verify test opt-in without importing or executing a device backend."""
import ast
import os
from pathlib import Path
import unittest
from unittest.mock import patch
from test_support import GPU_TEST_ENV,requires_gpu_test


class ResourceOptIn(unittest.TestCase):
    def test_only_explicit_one_authorizes_a_real_resource_test(self):
        for value in (None,'','0','true','yes','1'):
            with self.subTest(value=value),patch.dict(os.environ,{},clear=True):
                if value is not None:os.environ[GPU_TEST_ENV]=value
                calls=[]
                @requires_gpu_test
                def operation():calls.append(True)
                if value=='1':operation();self.assertEqual(calls,[True])
                else:
                    with self.assertRaises(unittest.SkipTest):operation()
                    self.assertEqual(calls,[])

    def test_all_audited_real_device_and_training_entries_have_an_explicit_gate(self):
        scopes={
            'test_presentation_materials.py':['NativePresentation'],
            'test_render_nexus.py':['NativeRenderingTests'],
            'test_physics_training.py':['NexusHeadlessIntegration'],
            'test_locomotion_training.py':['LocomotionTraining'],
            'test_nexus_deployment.py':['NexusDeployment'],
            'test_operator_control.py':['NativeLease'],
            'test_rendering.py':['RenderingBoundary'],
            'test_training_data.py':['DatasetTraining'],
            'test_workbench.py':['Physics','Recording'],
            'test_reach_training.py':['ReachTraining'],
            'test_preparation.py':['test_real_preparation_restores_home_and_next_step_runs','test_prepared_and_fresh_dynamics_have_equal_measured_trajectory'],
            'test_locomotion_import.py':['test_original_actor_parity_and_zero_optimizer_updates'],
        }
        base=Path(__file__).parent
        for filename,names in scopes.items():
            nodes={node.name:node for node in ast.walk(ast.parse((base/filename).read_text(encoding='utf-8'))) if isinstance(node,(ast.ClassDef,ast.FunctionDef))}
            for name in names:
                with self.subTest(file=filename,entry=name):
                    self.assertTrue(any(isinstance(d,ast.Name) and d.id=='requires_gpu_test' for d in nodes[name].decorator_list))
        actions=ast.parse((base/'test_native_actions.py').read_text(encoding='utf-8'))
        for node in ast.walk(actions):
            if isinstance(node,ast.FunctionDef) and node.name.startswith('test_'):
                gated=any(isinstance(d,ast.Name) and d.id=='requires_gpu_test' for d in node.decorator_list)
                self.assertEqual(gated,node.name!='test_catalogue_blocks_a_paused_native_operation_and_loading_home',node.name)


if __name__=='__main__':unittest.main()
