"""Windows per-executable preferences preserve prior settings and user edits."""
from contextlib import contextmanager,nullcontext
import json
from pathlib import Path
import stat
from types import SimpleNamespace
import tempfile
import unittest
from unittest.mock import Mock, patch

import windows_graphics as graphics


class NativeGraphics(unittest.TestCase):
    def setUp(self):
        root=Path(__file__).resolve().parents[2]/'tmp/rust-runtime/tests'
        root.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=root)
        self.addCleanup(self.temporary.cleanup)
        self.target=Path(self.temporary.name)/'nexus-sim-runtime.exe'
        self.target.write_bytes(b'fixture executable identity only')
        self.values={};self.edits=[]
        def read(_key,name):
            if name not in self.values:raise FileNotFoundError(name)
            return self.values[name]
        def write(_key,name,_reserved,kind,value):
            self.values[name]=(value,kind);self.edits.append(('set',name,value))
        def remove(_key,name):
            del self.values[name];self.edits.append(('delete',name))
        self.registry=SimpleNamespace(HKEY_CURRENT_USER=1,KEY_QUERY_VALUE=1,KEY_SET_VALUE=2,REG_SZ=1,
            CreateKeyEx=Mock(return_value=nullcontext(object())),QueryValueEx=read,SetValueEx=write,DeleteValue=remove)
        self.addCleanup(patch.stopall)
        patch.object(graphics.sys,'platform','win32').start()
        patch.object(graphics,'NATIVE_EXECUTABLE',self.target).start()
        patch.dict('sys.modules',winreg=self.registry).start()
        patch('manage.lock',side_effect=lambda _name:nullcontext()).start()

    def test_high_then_power_then_auto_remove_only_the_value_we_created(self):
        graphics.prepare_native(self.target,'high-performance')
        self.assertEqual(self.values[str(self.target)],('GpuPreference=2;',1))
        graphics.prepare_native(self.target,'power-saving')
        self.assertEqual(self.values[str(self.target)],('GpuPreference=1;',1))
        record=json.loads(self.target.with_name('graphics.json').read_text())
        self.assertIsNone(record['original'])
        graphics.prepare_native(self.target,'auto')
        self.assertEqual(self.values,{})
        self.assertFalse(self.target.with_name('graphics.json').exists())
        self.assertTrue(all(edit[1]==str(self.target) for edit in self.edits))

    def test_auto_restores_original_custom_value_after_managed_switches(self):
        original=('GpuPreference=1;CustomFlag=9;',1)
        self.values[str(self.target)]=original
        graphics.prepare_native(self.target,'high-performance')
        graphics.prepare_native(self.target,'power-saving')
        graphics.prepare_native(self.target,'auto')
        self.assertEqual(self.values[str(self.target)],original)

    def test_auto_preserves_manual_edits_after_a_managed_preference(self):
        graphics.prepare_native(self.target,'high-performance')
        self.values[str(self.target)]=('GpuPreference=1;UserOverride=1;',1)
        self.edits.clear()
        graphics.prepare_native(self.target,'auto')
        self.assertEqual(self.edits,[])
        self.assertEqual(self.values[str(self.target)],('GpuPreference=1;UserOverride=1;',1))
        self.assertFalse(self.target.with_name('graphics.json').exists())

    def test_auto_without_owned_metadata_does_not_open_or_change_registry(self):
        self.values[str(self.target)]=('GpuPreference=2;',1)
        graphics.prepare_native(self.target,'auto')
        self.registry.CreateKeyEx.assert_not_called()
        self.assertEqual(self.edits,[])

    def test_malformed_metadata_does_not_authorize_auto_to_remove_any_value(self):
        self.target.with_name('graphics.json').write_text('{broken')
        self.values[str(self.target)]=('GpuPreference=2;',1)
        graphics.prepare_native(self.target,'auto')
        self.assertEqual(self.edits,[])
        self.registry.CreateKeyEx.assert_not_called()

    def test_nonwindows_auto_is_a_noop_and_foreign_executable_is_rejected_on_windows(self):
        with patch.object(graphics.sys,'platform','darwin'):
            graphics.prepare_native(self.target,'auto')
        self.registry.CreateKeyEx.assert_not_called()
        with self.assertRaisesRegex(RuntimeError,'canonical project executable'):
            graphics.prepare_native(self.target.with_name('foreign.exe'),'high-performance')
        self.registry.CreateKeyEx.assert_not_called()

    def contact_target(self):
        import native_collision_build as build
        target=self.target.parent/build.VARIANT/self.target.name
        target.parent.mkdir()
        target.write_bytes(b'attested fixture only')
        self.enterContext(patch.object(build,'EXE',target))
        return target

    def test_contact_has_its_own_preference_and_restores_it(self):
        target=self.contact_target()
        with patch('native_collision_build.current',return_value=True):
            graphics.prepare_native(target,'auto')
            self.registry.CreateKeyEx.assert_not_called()
            graphics.prepare_native(target,'high-performance')
            graphics.prepare_native(target,'power-saving')
            self.assertEqual(self.values,{str(target):('GpuPreference=1;',1)})
            self.assertFalse(self.target.with_name('graphics.json').exists())
            graphics.prepare_native(target,'auto')
            self.assertFalse(target.with_name('graphics.json').exists())
        self.assertEqual(self.values,{})

    def test_stale_contact_wrong_path_and_reparse_parent_are_refused(self):
        target=self.contact_target()
        with patch('native_collision_build.current',return_value=False) as current:
            with self.assertRaisesRegex(RuntimeError,'current attested'):
                graphics.prepare_native(target,'auto')
            current.assert_called_once_with()
            current.reset_mock()
            for alias in (target.parent/'nested'/'..'/target.name, self.target.with_name('other.exe')):
                with self.assertRaisesRegex(RuntimeError,'canonical project executable'):
                    graphics.prepare_native(alias,'high-performance')
            lstat=Path.lstat
            def inspect(path):
                if path==target.parent:
                    return SimpleNamespace(st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
                return lstat(path)
            with patch.object(Path,'lstat',inspect), self.assertRaisesRegex(RuntimeError,'canonical project executable'):
                graphics.prepare_native(target,'power-saving')
            current.assert_not_called()
        self.registry.CreateKeyEx.assert_not_called()

    def test_contact_constructor_reaches_only_its_selected_spawn_after_graphics_preflight(self):
        import native_simulation
        import native_collision_build as build
        target=self.contact_target()
        with patch.object(build,'current',return_value=True), patch.object(native_simulation,'ROOT',self.target.parent), \
             patch.dict('os.environ',G1_GRAPHICS='auto'), \
             patch('native_simulation.subprocess.Popen',side_effect=OSError('fixture intercepted spawn')) as spawn:
            with self.assertRaisesRegex(OSError,'fixture intercepted spawn'):
                native_simulation.NativeSimulation(variant=build.VARIANT)
        self.assertEqual(spawn.call_args.args[0],[str(target),'--stdio'])
        self.assertTrue(spawn.call_args.kwargs['stderr'].closed)
        self.registry.CreateKeyEx.assert_not_called()

    def test_transient_registry_owner_contention_retries_before_read_modify_write(self):
        @contextmanager
        def occupied():
            raise RuntimeError('G1 native-graphics-preference is already running')
            yield
        with patch('manage.lock',side_effect=[occupied(),nullcontext()]) as lease, \
             patch.object(graphics.time,'sleep') as sleep:
            graphics.prepare_native(self.target,'high-performance')
        self.assertEqual(lease.call_count,2)
        lease.assert_called_with('native-graphics-preference')
        sleep.assert_called_once_with(.05)
        self.assertEqual(self.values[str(self.target)],('GpuPreference=2;',1))

    def test_registry_lock_wait_is_bounded_before_any_setting_changes(self):
        @contextmanager
        def occupied():
            raise RuntimeError('G1 native-graphics-preference is already running')
            yield
        with patch('manage.lock',side_effect=lambda _name:occupied()), \
             patch.object(graphics.time,'monotonic',side_effect=[0.,6.]):
            with self.assertRaisesRegex(RuntimeError,'Timed out'):
                graphics.prepare_native(self.target,'high-performance')
        self.registry.CreateKeyEx.assert_not_called()
        self.assertEqual(self.edits,[])


if __name__=='__main__':unittest.main()
