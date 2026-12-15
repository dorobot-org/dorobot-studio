"""Isolated compiler-cache admission tests; no real KnownFolder, compiler or GPU."""
import copy
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
import rust_toolchain as tools

ROOT=Path(__file__).resolve().parents[2]

class SharedCompilerCache(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/robotics/tests/shared-compiler-cache';scratch.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.temp.cleanup)
        self.scope=Path(self.temp.name);self.project=self.scope/'project';self.project.mkdir()
        self.target=self.scope/'shared';self.target.mkdir()
        self.codegen=self.target/'codegen/0_10_0';self.codegen.mkdir(parents=True)
        (self.codegen/'Cargo.toml').write_text('[dependencies.spirv-builder]\npackage="rustc_codegen_spirv"\nversion="0.10.0"\n')
        (self.codegen/'Cargo.lock').write_text('[[package]]\nname="rustc_codegen_spirv"\nversion="0.10.0"\n')
        (self.codegen/'rustc_codegen_spirv.dll').write_bytes(b'isolated fixture, never executable')
        self.local=self.scope/'knownfolder';self.local.mkdir();self.cache=self.local/'rust-gpu';self.cache.mkdir()
        self.home=self.scope/'home';self.home.mkdir()
        self.env=dict(LOCALAPPDATA=str(self.local),HOME=str(self.home),DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT=str(self.target))

    def admit(self,env=None,resolved_target=None):
        original=Path.resolve
        def resolve(path,*args,**kwargs):
            if path==self.cache:return resolved_target or self.target
            return original(path,*args,**kwargs)
        with patch.object(Path,'resolve',resolve),patch.object(tools.subprocess,'run') as run:
            try:tools._prepare_gpu_cache(self.project,self.env if env is None else env)
            finally:run.assert_not_called()

    @unittest.skipUnless(os.name=='nt','Windows KnownFolder/Junction shared compiler cache')
    def test_explicit_prepared_version_and_existing_matching_link_accepted(self):
        self.admit()
        self.assertFalse((self.project/'.cache/rust-gpu').exists())

    @unittest.skipIf(os.name=='nt','Non-Windows rejects explicit shared compiler cache')
    def test_explicit_shared_cache_rejected_off_windows(self):
        with self.assertRaisesRegex(RuntimeError,'supported only on Windows'):
            self.admit()
        self.assertFalse((self.home/'Library/Caches/rust-gpu').exists())

    @unittest.skipUnless(os.name=='nt','Windows KnownFolder foreign link guard')
    def test_default_foreign_link_guard_unchanged(self):
        with self.assertRaisesRegex(RuntimeError,'outside this project'):
            self.admit(dict(LOCALAPPDATA=str(self.local)))

    @unittest.skipUnless(os.name=='nt','Windows KnownFolder project cache acceptance')
    def test_default_own_project_cache_accepted(self):
        target=self.project/'.cache/rust-gpu';target.mkdir(parents=True)
        self.admit(dict(LOCALAPPDATA=str(self.local)),resolved_target=target)

    @unittest.skipUnless(sys.platform=='darwin','macOS isolated HOME cache symlink admission')
    def test_macos_default_cache_uses_injected_home_and_guards_foreign_link(self):
        expected=self.project/'.cache/rust-gpu'
        link=self.home/'Library/Caches/rust-gpu'
        self.admit(dict(HOME=str(self.home)))
        self.assertTrue(link.is_symlink())
        self.assertEqual(link.resolve(),expected.resolve())
        other=self.scope/'other-macos-cache';other.mkdir()
        link.unlink();link.symlink_to(other,target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError,'belongs to another location'):
            self.admit(dict(HOME=str(self.home)))

    def test_explicit_relative_empty_or_missing_directory_rejected_without_creation(self):
        for value in ('','relative/path',str(self.scope/'missing')):
            with self.subTest(value=value),self.assertRaisesRegex(RuntimeError,'existing absolute'):
                self.admit(dict(self.env,DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT=value))
        self.assertFalse((self.scope/'missing').exists())

    @unittest.skipUnless(os.name=='nt','Windows KnownFolder/Junction shared compiler cache')
    def test_explicit_wrong_existing_link_rejected(self):
        with self.assertRaisesRegex(RuntimeError,'outside this project'):
            self.admit(resolved_target=self.scope/'other')

    @unittest.skipUnless(os.name=='nt','Windows KnownFolder/Junction shared compiler cache')
    def test_explicit_missing_link_never_creates_one(self):
        self.cache.rmdir()
        with self.assertRaisesRegex(RuntimeError,'no link will be created'):self.admit()
        self.assertFalse(self.cache.exists())

    def test_wrong_manifest_version_rejected(self):
        (self.codegen/'Cargo.toml').write_text('[dependencies.spirv-builder]\npackage="rustc_codegen_spirv"\nversion="0.9.0"\n')
        with self.assertRaisesRegex(RuntimeError,'matching manifest/lock'):self.admit()

    def test_wrong_lock_version_rejected(self):
        (self.codegen/'Cargo.lock').write_text('[[package]]\nname="rustc_codegen_spirv"\nversion="0.9.0"\n')
        with self.assertRaisesRegex(RuntimeError,'matching manifest/lock'):self.admit()

    def test_missing_compiler_rejected(self):
        (self.codegen/'rustc_codegen_spirv.dll').unlink()
        with self.assertRaisesRegex(RuntimeError,'matching manifest/lock'):self.admit()

    def test_rust_build_outputs_remain_project_local(self):
        env=tools.rust_build_env(self.project,self.env)
        self.assertEqual(env['CARGO_TARGET_DIR'],str(self.project/'target/rust-sim'))
        self.assertEqual(env['CARGO_HOME'],str(self.project/'.cache/cargo-rust-sim'))
        self.assertEqual(env['DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT'],str(self.target))

if __name__=='__main__':unittest.main()
