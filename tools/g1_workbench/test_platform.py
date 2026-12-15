"""Behavioral boundaries for portable device selection and runtime ownership."""
import unittest
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

from devices import execution_profile, resolve_device
import manage
import windows_graphics


def fake_torch(cuda=False, mps=False):
    return SimpleNamespace(__version__='test', cuda=SimpleNamespace(is_available=lambda: cuda),
                           backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: mps)))


class DeviceSelection(unittest.TestCase):
    def test_mac_auto_uses_mps_and_portable_precision(self):
        with patch('devices.platform.system', return_value='Darwin'):
            result = execution_profile('auto', torch=fake_torch(mps=True, cuda=True))
        self.assertEqual(result['device'], 'mps')
        self.assertEqual(result['precision'], 'float32')

    def test_auto_works_without_a_gpu_but_explicit_device_never_falls_back(self):
        for system in ('Darwin', 'Windows', 'Linux'):
            with self.subTest(system=system), patch('devices.platform.system', return_value=system):
                self.assertEqual(resolve_device('auto', torch=fake_torch()), 'cpu')
                for requested in ('cuda', 'mps'):
                    with self.assertRaises(ValueError): resolve_device(requested, torch=fake_torch())

    def test_nvidia_auto_and_explicit_cpu_remain_distinct(self):
        with patch('devices.platform.system', return_value='Windows'):
            self.assertEqual(resolve_device('auto', torch=fake_torch(cuda=True)), 'cuda')
            self.assertEqual(resolve_device('cpu', torch=fake_torch(cuda=True)), 'cpu')


class Ownership(unittest.TestCase):
    def identity(self):
        return dict(schema=manage.SCHEMA, project_root=str(manage.ROOT),
                    data_root=str(manage.DATA.resolve()), platform=manage.sys.platform,
                    render_context='nexus-headless', physics_backend=manage.physics_backend_preference(),
                    executable=str(manage.python_path().absolute()), source_revision=manage.source_revision())

    def test_foreign_project_environment_and_platform_cannot_be_reused_or_stopped(self):
        own = self.identity()
        manage.check_owner(own, current=True)
        for key in ('schema', 'project_root', 'data_root', 'platform', 'executable'):
            with self.subTest(field=key), self.assertRaises(RuntimeError):
                manage.check_owner(dict(own, **{key: 'different'}))

    def test_old_code_requires_restart_but_can_be_stopped_by_its_owner(self):
        old = dict(self.identity(), source_revision='old')
        with self.assertRaises(RuntimeError): manage.check_owner(old, current=True)
        manage.check_owner(old)

    def test_render_context_change_cannot_silently_reuse_a_different_configuration(self):
        other=dict(self.identity(),render_context='another-context')
        with self.assertRaises(RuntimeError):manage.check_owner(other,current=True)
        manage.check_owner(other)

    def test_physics_backend_change_requires_restart_but_owner_can_stop_it(self):
        own = self.identity()
        for field, value in (('physics_backend', 'another-backend'), ('render_context', 'platform-default')):
            other = dict(own, **{field: value})
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                manage.check_owner(other, current=True)
            manage.check_owner(other)

    def test_concurrent_startup_is_rejected_and_lock_is_released(self):
        with manage.lock('test-startup'):
            with self.assertRaises(RuntimeError):
                with manage.lock('test-startup'): pass
        with manage.lock('test-startup'): pass

    @unittest.skipUnless(manage.os.name == 'nt', 'Windows has a dedicated graphics executable')
    def test_graphics_reuse_checks_both_preference_and_executable_but_stop_accepts_both(self):
        own = self.identity()
        dedicated = dict(own, graphics='high-performance',
                         executable=str(windows_graphics.dedicated_python(manage.python_path()).absolute()))
        manage.check_owner(dedicated, current=True, graphics='high-performance')
        manage.check_owner(dedicated)
        manage.check_owner(own)
        for value, requested in ((dedicated, 'auto'), (dedicated, 'power-saving'),
                                 (dict(own, graphics='high-performance'), 'high-performance')):
            with self.assertRaisesRegex(RuntimeError, 'graphics'):
                manage.check_owner(value, current=True, graphics=requested)


class GraphicsPreference(unittest.TestCase):
    def test_auto_never_queries_base_or_writes_registry_on_any_platform(self):
        env = {'PATH': 'unchanged'}
        with patch.object(windows_graphics, 'venv_base') as base, patch.object(windows_graphics, 'set_preference') as registry:
            for platform in ('win32', 'darwin', 'linux'):
                with patch.object(windows_graphics.sys, 'platform', platform):
                    executable, child = windows_graphics.prepare('project/python', 'auto', env)
                    self.assertEqual(executable, 'project/python'); self.assertEqual(child, env)
                    self.assertIsNot(child, env)
            base.assert_not_called(); registry.assert_not_called()

    def test_nonwindows_explicit_graphics_is_rejected(self):
        for platform in ('darwin', 'linux'):
            for preference in ('high-performance', 'power-saving'):
                with self.assertRaisesRegex(ValueError, 'Windows-only'):
                    windows_graphics.validate(preference, platform)

    def test_preference_only_targets_project_executable_and_child_path(self):
        env = {'PATH': 'original'}
        with patch.object(windows_graphics.sys, 'platform', 'win32'), \
             patch.object(windows_graphics, 'venv_base', return_value=Path('mise/python.exe')), \
             patch.object(windows_graphics, 'sync_executable') as sync, \
             patch.object(windows_graphics, 'set_preference') as registry:
            executable, child = windows_graphics.prepare(Path('project/Scripts/python.exe'), 'high-performance', env)
            self.assertEqual(executable, str(Path('project/g1-graphics/python.exe')))
            registry.assert_called_once_with(Path(executable), 'high-performance')
            sync.assert_called_once_with(Path('mise/python.exe'), Path(executable))
            self.assertEqual(env, {'PATH': 'original'})
            self.assertEqual(child['PATH'], 'mise' + manage.os.pathsep + 'original')

    def test_dedicated_layout_preserves_cpython_basename_and_venv_parent(self):
        original = Path('project/venv/Scripts/python.exe')
        dedicated = windows_graphics.dedicated_python(original)
        self.assertEqual(dedicated.name, original.name)
        self.assertEqual(dedicated.parent.parent, original.parent.parent)
        self.assertNotEqual(dedicated, original)

    def test_replacement_is_hash_checked_and_never_overwrites_a_running_executable(self):
        manage.WORK.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=manage.WORK) as temporary:
            base = Path(temporary)/'base.exe'; target = Path(temporary)/'g1-python.exe'
            base.write_bytes(b'current'); target.write_bytes(b'old')
            with patch.object(windows_graphics, 'executable_in_use', return_value=True):
                with self.assertRaisesRegex(RuntimeError, 'running'):
                    windows_graphics.sync_executable(base, target)
                self.assertEqual(target.read_bytes(), b'old')
            with patch.object(windows_graphics, 'executable_in_use', return_value=False):
                windows_graphics.sync_executable(base, target)
                self.assertEqual(target.read_bytes(), b'current')
            with patch.object(windows_graphics, 'executable_in_use') as running:
                windows_graphics.sync_executable(base, target)
                running.assert_not_called()

    def test_base_is_resolved_from_this_venv_and_foreign_prefix_is_rejected(self):
        manage.WORK.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=manage.WORK) as temporary:
            root=Path(temporary).resolve(); base=root/'mise/python.exe'
            base.parent.mkdir(); base.write_bytes(b'executable')
            venv=root/'venv/Scripts/python.exe'
            record=dict(prefix=str(venv.parent.parent), base_prefix=str(base.parent), base_executable=str(base))
            with patch.object(windows_graphics.subprocess, 'run', return_value=SimpleNamespace(stdout=json.dumps(record))) as command:
                self.assertEqual(windows_graphics.venv_base(venv, {}), base)
                self.assertEqual(command.call_args.args[0][0], str(venv))
            record['prefix']=str(root/'foreign')
            with patch.object(windows_graphics.subprocess, 'run', return_value=SimpleNamespace(stdout=json.dumps(record))):
                with self.assertRaisesRegex(RuntimeError, 'verify'):
                    windows_graphics.venv_base(venv, {})


if __name__ == '__main__': unittest.main()
