"""Cross-platform source identity and concurrent generated-scene safety."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

from assets import ASSETS, ROOT
from nexus_model import (
    model_contract,
    optional_visual_mesh_status,
    optional_visual_meshes,
    resolve_mesh_path,
    write_scene,
)
from robot_contracts import LEGACY_REFERENCE_DIGEST


class ModelTests(unittest.TestCase):
    def test_optional_legacy_bracket_preserves_identity_and_rejects_tampering(self):
        import json
        import shutil
        import studio_bracket_prepare as bracket

        record = json.loads((ASSETS/'sources/bracket.json').read_text(encoding='utf-8'))
        self.assertEqual(
            {item['file']: item['sha256'] for item in record['meshes']},
            {Path(item['relative']).name: item['sha256'] for item in bracket._FILES},
        )
        work = ROOT/'tmp/g1-workbench/nexus-migration/model-tests'
        work.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=work) as directory:
            asset_copy = Path(directory)/'g1_workbench'
            shutil.copytree(ASSETS, asset_copy, ignore=shutil.ignore_patterns('dex1_d405_mount_*.stl'))
            self.assertEqual(optional_visual_mesh_status(asset_copy), {'dex1_d405_mount': 'absent'})
            for name in optional_visual_meshes(asset_copy):
                self.assertIsNone(resolve_mesh_path(name, asset_copy, optional=True))
                with self.assertRaisesRegex(ValueError, 'Missing or nonlocal robot mesh'):
                    resolve_mesh_path(name, asset_copy, optional=False)
            _, fixed_digest = model_contract('fixed', asset_root=asset_copy)
            _, floating_digest = model_contract('floating', asset_root=asset_copy)
            self.assertEqual(fixed_digest, LEGACY_REFERENCE_DIGEST)
            self.assertTrue(floating_digest.startswith('077cd19d7d8184b1'))

            scene_dir = Path(directory)/'scene'
            generated = write_scene(scene_dir, 'fixed', urdf_path=asset_copy/'g1_workbench.urdf', asset_root=asset_copy)
            robot = ET.parse(generated).getroot()
            mesh_names = [Path(m.attrib['filename']).name for m in robot.iter('mesh')]
            self.assertFalse(any(name.startswith('dex1_d405_mount_') for name in mesh_names))
            self.assertGreater(len(mesh_names), 20)
            self.assertIsNotNone(robot.find("link[@name='left_wrist_camera_bracket']/inertial"))
            self.assertIsNotNone(robot.find("link[@name='right_wrist_camera_bracket']/inertial"))

            tampered = asset_copy/'meshes/dex1_d405_mount_0.stl'
            tampered.write_bytes(b'not-the-pinned-bracket-bytes')
            with self.assertRaisesRegex(ValueError, 'differs from its pinned bytes'):
                model_contract('fixed', asset_root=asset_copy)
            with self.assertRaisesRegex(ValueError, 'differs from its pinned bytes'):
                write_scene(scene_dir, 'fixed', urdf_path=asset_copy/'g1_workbench.urdf', asset_root=asset_copy)

    @unittest.skipUnless(os.name=='nt','Windows rename publication semantics')
    def test_stale_existence_checks_never_replace_identical_loader_input(self):
        import nexus_model
        work=ROOT/'tmp/g1-workbench/nexus-migration/model-tests';work.mkdir(parents=True,exist_ok=True)
        is_file=Path.is_file
        with tempfile.TemporaryDirectory(dir=work) as directory:
            def stale(path):return False if path.name=='nexus_fixed.urdf' else is_file(path)
            with patch.object(Path,'is_file',stale), \
                 patch.object(nexus_model.os,'replace',side_effect=AssertionError('Identical XML must not be replaced')):
                first=write_scene(directory);second=write_scene(directory)
            self.assertEqual(first,second)
            self.assertEqual(ET.parse(second).getroot().tag,'robot')

    def test_windows_and_unix_line_endings_have_the_same_model_identity(self):
        source = ASSETS/'g1_workbench.urdf'
        read_bytes = Path.read_bytes
        original = read_bytes(source).replace(b'\r\n', b'\n')

        def windows_bytes(path):
            return original.replace(b'\n', b'\r\n') if path == source else read_bytes(path)

        def unix_bytes(path):
            return original if path == source else read_bytes(path)

        with patch.object(Path, 'read_bytes', windows_bytes):
            windows = model_contract()
        with patch.object(Path, 'read_bytes', unix_bytes):
            unix = model_contract()
        self.assertEqual(windows, unix)
        with patch.object(Path, 'read_bytes', lambda path: original.replace(b'0.06', b'0.07', 1)
                          if path == source else read_bytes(path)):
            changed = model_contract()
        self.assertNotEqual(unix[1], changed[1])

    def test_concurrent_scene_generation_never_exposes_partial_xml(self):
        work = ROOT/'tmp/g1-workbench/nexus-migration/model-tests'
        work.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=work) as directory:
            def write_and_read(_):
                path = write_scene(directory)
                robot = ET.parse(path).getroot()
                self.assertEqual(robot.find("joint[@name='world_to_pelvis']/origin").get('xyz'), '0 0 0.79')
                self.assertIsNone(robot.find('mujoco'))
            with ThreadPoolExecutor(max_workers=4) as pool:
                list(pool.map(write_and_read, range(16)))
            self.assertEqual([path.name for path in Path(directory).iterdir()], ['nexus_fixed.urdf'])


if __name__ == '__main__':
    unittest.main()
