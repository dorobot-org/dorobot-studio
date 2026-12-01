"""CPU-only released-data preparation, using the production release/export schemas."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import threading
import unittest
from unittest.mock import patch
import zipfile

from studio_dataset_pipeline import prepare_training_bundle, _io_path
import test_data_releases as release_fixtures


class StudioDatasetPipeline(unittest.TestCase):
    def setUp(self):
        self.fixture = release_fixtures.DatasetReleases(methodName='runTest')
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.build()
        self.root = self.fixture.store.root
        self.job = self.fixture.base / 'studio-input'
        self.record = dict(path=str(self.root), validation='validated',
                           meta=dict(reference=dict(id='first', version=1)))

    def snapshot(self):
        return {p.relative_to(self.root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                for p in self.root.rglob('*') if p.is_file()}

    def test_production_release_export_and_import_reuse_preserve_raw_bytes(self):
        before = self.snapshot()
        result = prepare_training_bundle(self.record, self.job)
        bundle = Path(result['bundle_path'])
        self.assertEqual(bundle, _io_path(self.job / 'bundle'))
        self.assertEqual(result['release_id'], 'first')
        self.assertEqual(result['dataset_release_sha256'], self.fixture.workspace.release('first')['release_sha256'])
        self.assertEqual(before, self.snapshot())
        self.assertFalse((self.job / 'bundle.incomplete').exists())
        self.assertFalse((self.job / 'export/training-bundle.zip').exists())
        untouched = self.fixture.base / 'must-not-create'
        imported = prepare_training_bundle(dict(path=str(bundle)), untouched)
        self.assertEqual(imported['bundle_path'], str(bundle))
        self.assertTrue(imported['receipt']['reused'])
        self.assertFalse(untouched.exists())
        self.assertEqual(before, self.snapshot())

    def test_unpublished_unvalidated_and_mismatched_release_rejected(self):
        for change, release in ((dict(validation='unvalidated'), None),
                                (dict(meta=dict(reference=dict(id='missing', version=1))), None),
                                ({}, 'another')):
            with self.subTest(change=change), self.assertRaises((ValueError, FileNotFoundError)):
                prepare_training_bundle(dict(self.record, **change), self.job, release_id=release)
        self.assertFalse(self.job.exists())

    def test_changed_raw_payload_rejected_before_export(self):
        eid = self.fixture.episodes[0]['id']
        (self.root / 'episodes' / eid / '000001-head.png').write_bytes(b'corrupt')
        with self.assertRaisesRegex(ValueError, 'validation failed'):
            prepare_training_bundle(self.record, self.job)
        self.assertFalse(self.job.exists())

    def test_imported_bundle_corruption_is_rejected_without_copy(self):
        result = prepare_training_bundle(self.record, self.job)
        bundle = Path(result['bundle_path'])
        spec = bundle / 'training-spec.json'
        spec.write_bytes(spec.read_bytes() + b' ')
        with self.assertRaisesRegex(ValueError, 'changed bundle payload'):
            prepare_training_bundle(dict(path=str(bundle)), self.fixture.base / 'unused')

    def test_cancel_during_export_is_relayed_and_partial_output_retained(self):
        cancelled = threading.Event()
        def exporter(config, store, validation):
            output = Path(config['output'])
            (output / 'training-bundle.zip.incomplete').write_bytes(b'partial')
            cancelled.set()
            for _ in range(100):
                if (output / 'cancel').exists():
                    raise InterruptedError('export observed cancellation')
                threading.Event().wait(.01)
            self.fail('Exporter did not receive cancellation')
        with patch('vla.export', side_effect=exporter):
            with self.assertRaises(InterruptedError):
                prepare_training_bundle(self.record, self.job, cancelled=cancelled.is_set)
        self.assertFalse((self.job / 'bundle').exists())
        self.assertTrue((self.job / 'export/training-bundle.zip.incomplete').exists())

    def test_unsafe_export_archive_is_never_published(self):
        def exporter(config, store, validation):
            with zipfile.ZipFile(Path(config['output']) / 'training-bundle.zip', 'w') as archive:
                archive.writestr('../outside', b'escape')
        with patch('vla.export', side_effect=exporter):
            with self.assertRaisesRegex(ValueError, 'Unsafe'):
                prepare_training_bundle(self.record, self.job)
        self.assertFalse((self.job / 'outside').exists())
        self.assertFalse((self.job / 'bundle').exists())
        self.assertTrue((self.job / 'export/training-bundle.zip').exists())

    def test_real_long_path_export_verify_and_atomic_publish_remain_portable(self):
        before = self.snapshot()
        # The input, extracted payloads and final bundle all exceed MAX_PATH;
        # each individual filename remains comfortably below component limits.
        job = self.fixture.base / ('long-job-' + 'a' * 100) / ('b' * 75)
        controlled = _io_path(job).resolve()
        self.assertTrue(controlled.is_relative_to(_io_path(self.fixture.base).resolve()))
        # Only this explicitly created isolated fixture is recursively removed,
        # using extended-length IO so cleanup also works on stock Windows.
        self.addCleanup(lambda: shutil.rmtree(controlled) if controlled.exists() else None)
        result = prepare_training_bundle(self.record, job)
        bundle = Path(result['bundle_path'])
        manifest_path = bundle / 'bundle-manifest.json'
        self.assertGreater(len(str(manifest_path)), 260)
        self.assertTrue(manifest_path.is_file())
        manifest = json.loads(manifest_path.read_text(encoding='utf-8'))
        self.assertTrue(manifest['files'])
        self.assertFalse((controlled / 'bundle.incomplete').exists())
        for name in manifest['files']:
            self.assertFalse(Path(name).is_absolute())
            self.assertNotIn('\\', name)
            self.assertNotIn(':', name)
            self.assertTrue((bundle / name).is_file())
        # Reusing the imported result exercises the production validators and
        # hashes after the atomic rename, through the learner-facing path.
        reused = prepare_training_bundle(dict(path=str(bundle)), self.fixture.base / 'unused-long-import')
        self.assertEqual(reused['dataset_release_sha256'], result['dataset_release_sha256'])
        self.assertEqual(reused['receipt']['manifest_sha256'], result['receipt']['manifest_sha256'])
        receipt_bytes = (controlled / 'input-receipt.json').read_bytes()
        self.assertNotIn(b'\\\\?\\', receipt_bytes)
        self.assertEqual(before, self.snapshot())
        if os.name == 'nt':
            self.assertTrue(str(bundle).startswith('\\\\?\\'))

    def test_windows_style_archive_escape_and_stream_names_are_rejected(self):
        for index, name in enumerate(('..\\outside', 'C:/outside', 'payload:stream')):
            def exporter(config, store, validation):
                with zipfile.ZipFile(Path(config['output']) / 'training-bundle.zip', 'w') as archive:
                    archive.writestr(name, b'escape')
            job = self.fixture.base / f'unsafe-windows-{index}'
            with self.subTest(name=name), patch('vla.export', side_effect=exporter):
                with self.assertRaisesRegex(ValueError, 'Unsafe'):
                    prepare_training_bundle(self.record, job)
            self.assertFalse((job / 'bundle').exists())


if __name__ == '__main__':
    unittest.main()
