"""Isolated compiler-cache admission tests; no real KnownFolder, compiler or GPU."""
import copy
import json
from pathlib import Path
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
        self.env=dict(LOCALAPPDATA=str(self.local),DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT=str(self.target))

    def admit(self,env=None,resolved_target=None):
        original=Path.resolve
        def resolve(path,*args,**kwargs):
            if path==self.cache:return resolved_target or self.target
            return original(path,*args,**kwargs)
        with patch.object(Path,'resolve',resolve),patch.object(tools.subprocess,'run') as run:
            try:tools._prepare_gpu_cache(self.project,self.env if env is None else env)
            finally:run.assert_not_called()

    def test_explicit_prepared_version_and_existing_matching_link_accepted(self):
        self.admit()
        self.assertFalse((self.project/'.cache/rust-gpu').exists())

    def test_default_foreign_link_guard_unchanged(self):
        with self.assertRaisesRegex(RuntimeError,'outside this project'):
            self.admit(dict(LOCALAPPDATA=str(self.local)))

    def test_default_own_project_cache_accepted(self):
        target=self.project/'.cache/rust-gpu';target.mkdir(parents=True)
        self.admit(dict(LOCALAPPDATA=str(self.local)),resolved_target=target)

    def test_explicit_relative_empty_or_missing_directory_rejected_without_creation(self):
        for value in ('','relative/path',str(self.scope/'missing')):
            with self.subTest(value=value),self.assertRaisesRegex(RuntimeError,'existing absolute'):
                self.admit(dict(self.env,DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT=value))
        self.assertFalse((self.scope/'missing').exists())

    def test_explicit_wrong_existing_link_rejected(self):
        with self.assertRaisesRegex(RuntimeError,'outside this project'):
            self.admit(resolved_target=self.scope/'other')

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
