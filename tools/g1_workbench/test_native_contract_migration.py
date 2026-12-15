"""Existing immutable packages remain interpretable after native migration."""
from copy import deepcopy
import unittest

from physics_contract import physics_contract, normalize_physics_contract, require_physics_contract
from task_packages import _requirements, _known_requirements


class NativeContracts(unittest.TestCase):
    def test_immutable_metadata_alias_normalizes_without_mutating_snapshot(self):
        from metadata_inventory import freeze
        from task_workflows import default_workflow,resolve_workflow
        original=physics_contract();original['engine']['version']='0.3.0'
        frozen=freeze(original)
        result=normalize_physics_contract(frozen)
        self.assertEqual(result,physics_contract())
        self.assertEqual(frozen['engine']['version'],'0.3.0')
        self.assertIs(type(result),dict);self.assertIs(type(result['engine']),dict)
        for template,kind in (('reach-left','reach'),('pick-place-left','pick-place')):
            task=freeze(dict(instruction='Move the left gripper.',workflow=default_workflow(template),physics_contract=original))
            self.assertEqual(resolve_workflow(task)['success']['kind'],kind)
    def test_python_release_alias_does_not_rewrite_recorded_data(self):
        for mode in ('fixed','floating'):
            original=physics_contract(mode)
            original['engine']['version']='0.3.0'
            saved=deepcopy(original)
            self.assertEqual(normalize_physics_contract(original,mode),physics_contract(mode))
            self.assertEqual(require_physics_contract(original,physics_contract(mode),mode),physics_contract(mode))
            self.assertEqual(original,saved)
            original['controller']='unrecognized-controller'
            with self.assertRaises(ValueError):
                normalize_physics_contract(original,mode)

    def test_export_declares_native_runtime_without_python_engine_dependency(self):
        for runner in ('smolvla','g1-locomotion'):
            current,previous=_known_requirements(runner)
            self.assertEqual(current,_requirements(runner))
            self.assertEqual(current['native_runtime']['version'],'0.7.0')
            self.assertNotIn('nexus3d',current['packages'])
            self.assertEqual(previous['packages']['nexus3d'],'0.3.0')
            self.assertNotIn('native_runtime',previous)
            changed=deepcopy(previous)
            changed['packages']['nexus3d']='untrusted-version'
            self.assertNotIn(changed,_known_requirements(runner))


if __name__=='__main__':
    unittest.main()
