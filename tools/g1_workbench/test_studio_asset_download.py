"""Offline streams and isolated resource fixtures; no real HF requests or servers."""
import copy
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from local_paths import io_path
from studio_asset_download import asset_status, download_assets
from studio_model_download import _HttpsRedirect
from urllib.request import Request

ROOT = Path(__file__).resolve().parents[2]
RELATIVE = 'data/g1_workbench/meshes/fixture.STL'


class Response(io.BytesIO):
    def __init__(self, data, *, url='https://cdn-lfs.hf.co/public-file', length=None):
        super().__init__(data)
        self.status = 200
        self.url = url
        self.headers = {} if length is None else {'Content-Length': str(length)}

    def geturl(self):
        return self.url


class PublicAssetDownload(unittest.TestCase):
    def setUp(self):
        scratch = io_path(ROOT / 'tmp/asset-download-tests')
        scratch.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.payload = b'isolated runtime mesh fixture'
        self.manifest = dict(schema='dorobot.studio-robotics-assets.v1',
            distribution=dict(provider='huggingface', repo_id='public-owner/studio-examples', revision='a' * 40),
            files=[dict(path=RELATIVE, remote_path='assets/' + RELATIVE, bytes=len(self.payload),
                        sha256=hashlib.sha256(self.payload).hexdigest())])
        self.save()

    def save(self):
        path = io_path(self.root / 'data/robotics_assets/manifest.json')
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(self.manifest), encoding='utf-8')

    def target(self):
        return io_path(self.root / RELATIVE)

    def stages(self):
        return list(io_path(self.root / '.cache/robotics-asset-download').glob('.asset-download-*'))

    def opening(self, request, *, timeout):
        self.assertEqual(timeout, 30)
        self.assertNotIn('Authorization', request.headers)
        self.assertNotIn('Cookie', request.headers)
        self.assertEqual(request.full_url, 'https://huggingface.co/public-owner/studio-examples/resolve/'
                         + 'a' * 40 + '/assets/' + RELATIVE)
        return Response(self.payload, length=len(self.payload))

    def test_exact_pinned_bytes_and_offline_reuse(self):
        self.assertFalse(asset_status(self.root)['ready'])
        result = download_assets(self.root, opener=self.opening)
        self.assertTrue(result['ready'])
        self.assertEqual(result['downloaded'], [RELATIVE])
        self.assertEqual(self.target().read_bytes(), self.payload)
        fail = Mock(side_effect=AssertionError('Unexpected network'))
        self.assertEqual(download_assets(self.root, opener=fail)['reused'], [RELATIVE])
        fail.assert_not_called()
        self.assertFalse(self.stages())

    def test_invalid_revision_path_checksums_and_duplicates_never_download(self):
        original = copy.deepcopy(self.manifest)
        mutations = [lambda m: m['distribution'].update(revision='main'),
                     lambda m: m['distribution'].update(revision=None),
                     lambda m: m['distribution'].update(repo_id='https://user:secret@host/repo'),
                     lambda m: m['files'][0].update(bytes=True),
                     lambda m: m['files'][0].update(sha256='f' * 63),
                     lambda m: m['files'][0].update(remote_path='README.md'),
                     lambda m: m['files'].append(copy.deepcopy(m['files'][0]))]
        for name in ('../outside.STL', '/absolute.STL', 'C:/outside.STL', 'data/g1_workbench/meshes/back\\slash.STL',
                     'tools/worker.py', 'data/g1_workbench/materials/settings.json', 'data/g1_workbench/meshes/trailing..STL.',
                     'data/g1_workbench/meshes/CON.STL'):
            mutations.append(lambda m, name=name: m['files'][0].update(path=name, remote_path='assets/' + name))
        for mutate in mutations:
            self.manifest = copy.deepcopy(original)
            mutate(self.manifest)
            self.save()
            opener = Mock()
            with self.assertRaises(ValueError):
                download_assets(self.root, opener=opener)
            opener.assert_not_called()
        self.assertFalse(self.target().exists())

    def test_size_hash_and_interruption_leave_no_published_or_staged_files(self):
        class Interrupted(Response):
            def read(self, *_):
                raise OSError('isolated interrupted stream')
        for response, error in ((Response(self.payload + b'!'), ValueError),
                                (Response(b'x' * len(self.payload)), ValueError),
                                (Response(self.payload[:-1]), ValueError),
                                (Response(self.payload, length=len(self.payload) + 1), ValueError),
                                (Interrupted(self.payload), OSError)):
            with self.subTest(response=type(response).__name__):
                with self.assertRaises(error):
                    download_assets(self.root, opener=lambda *a, **k: response)
                self.assertFalse(self.target().exists())
                self.assertFalse(self.stages())

    def test_existing_conflict_is_preserved_before_any_network(self):
        self.target().parent.mkdir(parents=True)
        self.target().write_bytes(b'user file')
        opener = Mock()
        with self.assertRaisesRegex(ValueError, 'preserving'):
            download_assets(self.root, opener=opener)
        opener.assert_not_called()
        self.assertEqual(self.target().read_bytes(), b'user file')

    def test_concurrent_file_is_never_replaced(self):
        def opening(*a, **k):
            self.target().write_bytes(b'concurrent user file')
            return Response(self.payload)
        with self.assertRaisesRegex(ValueError, 'refusing to replace'):
            download_assets(self.root, opener=opening)
        self.assertEqual(self.target().read_bytes(), b'concurrent user file')
        self.assertFalse(self.stages())

    def test_links_are_rejected_before_network(self):
        opener = Mock()
        with patch.object(Path, 'is_junction', autospec=True, side_effect=lambda p: p.name == 'meshes'):
            with self.assertRaisesRegex(ValueError, 'Linked'):
                download_assets(self.root, opener=opener)
        opener.assert_not_called()

    def test_non_https_and_credentials_are_rejected(self):
        for url in ('http://example.invalid/file', 'https://user:secret@example.invalid/file'):
            with self.assertRaisesRegex(ValueError, 'HTTPS'):
                download_assets(self.root, opener=lambda *a, **k: Response(self.payload, url=url))
            with self.assertRaisesRegex(ValueError, 'HTTPS'):
                _HttpsRedirect().redirect_request(Request('https://huggingface.co/file'), None, 302, '', {}, url)
        self.assertFalse(self.target().exists())

    def test_offline_status_works_without_site_packages(self):
        code = "import sys;sys.path.insert(0,sys.argv[1]);from studio_asset_download import asset_status;assert not asset_status(sys.argv[2])['ready']"
        subprocess.run([sys.executable, '-S', '-c', code, str(ROOT / 'tools/g1_workbench'), str(self.root)],
                       check=True, capture_output=True, text=True, timeout=20)
        cli = subprocess.run([sys.executable, '-S', str(ROOT / 'tools/g1_workbench/studio_asset_download.py'),
                              '--project', str(self.root), '--status'], check=True, capture_output=True, text=True, timeout=20)
        self.assertFalse(json.loads(cli.stdout)['ready'])

    def test_existing_legacy_mounts_need_no_cad_or_network(self):
        import studio_bracket_prepare as bracket
        item = dict(relative=RELATIVE, bytes=len(self.payload), sha256=hashlib.sha256(self.payload).hexdigest())
        source = dict(item, relative='data/g1_workbench/sources/fixture.step')
        self.target().parent.mkdir(parents=True)
        self.target().write_bytes(self.payload)
        with patch.object(bracket, '_FILES', [item]), patch.object(bracket, '_SOURCE', source), \
                patch.object(bracket, 'version', side_effect=AssertionError('Unexpected CAD dependency')):
            opener = Mock(side_effect=AssertionError('Unexpected network'))
            self.assertTrue(bracket.prepare_bracket(self.root, opener=opener)['ready'])
            opener.assert_not_called()

    def test_legacy_conflict_and_wrong_cad_version_fail_before_network(self):
        import studio_bracket_prepare as bracket
        item = dict(relative=RELATIVE, bytes=len(self.payload), sha256=hashlib.sha256(self.payload).hexdigest())
        source = dict(item, relative='data/g1_workbench/sources/fixture.step')
        with patch.object(bracket, '_FILES', [item]), patch.object(bracket, '_SOURCE', source), \
                patch.object(bracket, 'version', return_value='wrong-version'):
            opener = Mock()
            with self.assertRaisesRegex(ValueError, 'isolated cadquery-ocp'):
                bracket.prepare_bracket(self.root, opener=opener)
            self.target().parent.mkdir(parents=True)
            self.target().write_bytes(b'private user file')
            with self.assertRaisesRegex(ValueError, 'preserving'):
                bracket.prepare_bracket(self.root, opener=opener)
            self.assertEqual(self.target().read_bytes(), b'private user file')
            opener.assert_not_called()


if __name__ == '__main__':
    unittest.main()
