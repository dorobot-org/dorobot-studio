"""Canonical RL preparation routing; all builders/processes are mocked."""
import contextlib
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'tools'))
import studio_robotics_setup as setup
import zealot_walk23_job_training as jobs
from native_ppo_profiles import STAND23,WALK23,STRAIGHT23


class CanonicalRlSetupTest(unittest.TestCase):
    def invoke(self,selection):
        argv=['studio_robotics_setup.py','native']+(['--rl',selection] if selection else [])
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(sys,'argv',argv))
            stack.enter_context(patch.object(setup,'PYTHON',Path(sys.executable)))
            stack.enter_context(patch.object(setup.shutil,'which',return_value='mise'))
            process=stack.enter_context(patch.object(setup.subprocess,'run'))
            simulator=stack.enter_context(patch('native_simulation.ensure_built'))
            presentation=stack.enter_context(patch('presentation_native.ensure_built'))
            modules={runner:SimpleNamespace(setup=Mock())for runner in [STAND23,WALK23,STRAIGHT23]}
            bindings={runner:SimpleNamespace(core=Mock(return_value=module))for runner,module in modules.items()}
            binding=stack.enter_context(patch('native_ppo_profiles.binding',side_effect=bindings.__getitem__))
            setup.main()
            process.assert_not_called();simulator.assert_called_once_with();presentation.assert_called_once_with()
            return modules,bindings,binding

    def test_explicit_selection_prepares_training_binding_instead_of_only_worker_stack(self):
        for selector,runner in [('stand',STAND23),('walk',WALK23),('straight',STRAIGHT23)]:
            with self.subTest(selector=selector):
                modules,bindings,binding=self.invoke(selector)
                binding.assert_called_once_with(runner)
                bindings[runner].core.assert_called_once_with('training')
                modules[runner].setup.assert_called_once_with()
                for other in set(modules)-{runner}:modules[other].setup.assert_not_called()

    def test_all_prepares_every_existing_training_binding_once_in_profile_order(self):
        modules,bindings,binding=self.invoke('all')
        self.assertEqual([call.args[0]for call in binding.call_args_list],[STAND23,WALK23,STRAIGHT23])
        for runner,module in modules.items():
            bindings[runner].core.assert_called_once_with('training');module.setup.assert_called_once_with()

    def test_native_without_rl_does_not_prepare_any_optional_trainer(self):
        modules,bindings,binding=self.invoke(None)
        binding.assert_not_called()
        for module in modules.values():module.setup.assert_not_called()

    def test_missing_training_error_names_the_matching_canonical_selector_without_starting_or_building(self):
        for runner,selector in [(STAND23,'stand'),(WALK23,'walk'),(STRAIGHT23,'straight')]:
            with self.subTest(runner=runner):
                training=SimpleNamespace(current=Mock(return_value=False),setup=Mock())
                selected=SimpleNamespace(runner=runner,core=lambda kind:training if kind=='training' else SimpleNamespace())
                with patch.object(jobs,'for_config',return_value=selected),patch.object(jobs,'freeze',side_effect=lambda value:value), \
                    patch.object(jobs,'parameters',return_value={}),patch.object(jobs.subprocess,'Popen') as spawn,patch.object(jobs.subprocess,'run') as build:
                    with self.assertRaisesRegex(RuntimeError,'mise run robotics:native --rl '+selector):
                        jobs.train(dict(profile=runner),ROOT/'tmp/robotics/tests/rl-setup-unstarted')
                training.current.assert_called_once();training.setup.assert_not_called()
                spawn.assert_not_called();build.assert_not_called()


if __name__=='__main__':unittest.main()
