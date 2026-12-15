"""Contact builds must stage the same shared renderer used by the normal host."""
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import native_collision_build as build

ROOT = Path(__file__).resolve().parents[2]


class ContactStaging(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/g1-workbench/contact-stage-tests';scratch.mkdir(parents=True,exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(self.area.cleanup)
        self.root=Path(self.area.name);self.crate=self.root/'crates/nexus-sim-runtime'
        self.grid=self.root/'crates/nexus-editor-grid';self.cache=self.root/'cache';self.cache.mkdir()
        self.kernel=self.root/'kernel';self.kernel.mkdir()
        manifest='''[package]
name = "fixture"
version = "0.0.0"
[dependencies]
nexus3d = { git = "https://example.invalid/nexus", rev = "fixture-revision" }
nexus_viewer3d = { git = "https://example.invalid/nexus", rev = "fixture-revision" }
[patch.crates-io]
kiss3d = { path = "../../vendor/kiss3d" }
'''
        for crate in (self.crate,self.grid):
            (crate/'src').mkdir(parents=True)
            (crate/'Cargo.toml').write_text(manifest,encoding='utf-8')
            (crate/'src/lib.rs').write_text('// explicit nonexecutable fixture',encoding='utf-8')
        (self.crate/'Cargo.contact.lock').write_bytes(b'fixture-lock')
        vendor=self.root/'vendor/kiss3d';(vendor/'src').mkdir(parents=True)
        for name,data in {'Cargo.toml':b'fixture renderer manifest','LICENSE':b'fixture notice','src/ssao.wgsl':b'fixture shader'}.items():
            (vendor/name).write_bytes(data)
        for key,value in dict(ROOT=self.root,CRATE=self.crate,GRID=self.grid,CACHE=self.cache,
                              CARGO_LOCK=self.crate/'Cargo.contact.lock').items():
            self.enterContext(patch.object(build,key,value))
        self.spec=dict(upstream='https://example.invalid/nexus',revision='fixture-revision',collision={'sha256':'a'*64})

    def stage(self):
        return build.stage_host(self.kernel,'b'*64,self.spec)

    def test_each_staged_manifest_resolves_one_attested_renderer_closure(self):
        host=self.stage()
        for directory in (host,host.parent/self.grid.name):
            manifest=tomllib.loads((directory/'Cargo.toml').read_text(encoding='utf-8'))
            vendor=(directory/manifest['patch']['crates-io']['kiss3d']['path']).resolve()
            self.assertEqual(vendor,host.parent/'vendor/kiss3d')
            for source in build.vendor_files():
                self.assertEqual((vendor/source.relative_to(self.root/'vendor/kiss3d')).read_bytes(),source.read_bytes())
        manifest=tomllib.loads((host/'Cargo.toml').read_text(encoding='utf-8'))
        for name in ('nexus3d','nexus_viewer3d'):
            self.assertEqual((host/manifest['dependencies'][name]['path']).resolve(),self.kernel/'crates'/name)
        self.assertEqual(self.stage(),host)

    def test_cached_renderer_tampering_is_rejected_before_a_build(self):
        host=self.stage();(host.parent/'vendor/kiss3d/src/ssao.wgsl').write_bytes(b'tampered fixture')
        with self.assertRaisesRegex(ValueError,'renderer sources changed'):
            self.stage()


if __name__=='__main__':unittest.main()
