"""Offline streams and isolated files only; no HTTP server or real HF request."""
import copy
import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock,patch

from local_paths import io_path
from studio_model_download import download_models,model_status,_HttpsRedirect
from urllib.request import Request

ROOT=Path(__file__).resolve().parents[2]


class Response(io.BytesIO):
    def __init__(self,data,*,url='https://cdn-lfs.hf.co/public-file',length=None):
        super().__init__(data);self.status=200;self.url=url
        self.headers={} if length is None else {'Content-Length':str(length)}
    def geturl(self):return self.url


class PublicModelDownload(unittest.TestCase):
    def setUp(self):
        scratch=io_path(ROOT/'tmp/model-download-tests');scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)
        base=self.root
        def cleanup():
            target=io_path(base)
            if target.exists():
                self.assertFalse(target.is_symlink() or target.is_junction())
                self.assertTrue(target.resolve().is_relative_to(scratch.resolve()))
                shutil.rmtree(target)
        self.addCleanup(cleanup)
        self.payload=b'isolated safetensors byte fixture'
        self.manifest=dict(schema='dorobot.studio-robotics-examples.v1',distribution=dict(provider='huggingface',repo_id='public-owner/studio-examples',revision='a'*40),
            examples=[dict(id='fixture-model',files={'policy.safetensors':dict(bytes=len(self.payload),sha256=hashlib.sha256(self.payload).hexdigest())})])
        self.save()

    def save(self):
        path=io_path(self.root/'data/robotics_examples/manifest.json');path.parent.mkdir(parents=True,exist_ok=True)
        path.write_text(json.dumps(self.manifest),encoding='utf-8')

    def target(self):return io_path(self.root/'data/robotics_examples/fixture-model/policy.safetensors')

    def stages(self):return list(io_path(self.root/'.cache/robotics-model-download').glob('.model-download-*'))

    def open(self,request,*,timeout):
        self.assertEqual(timeout,30);self.assertNotIn('Authorization',request.headers)
        self.assertEqual(request.full_url,'https://huggingface.co/public-owner/studio-examples/resolve/'+'a'*40+'/fixture-model/policy.safetensors')
        return Response(self.payload,length=len(self.payload))

    def test_pinned_stream_publishes_exact_bytes_and_reuse_has_no_network(self):
        result=download_models(self.root,opener=self.open)
        self.assertTrue(result['ready']);self.assertEqual(self.target().read_bytes(),self.payload)
        self.assertEqual(len(result['downloaded']),1)
        fail=Mock(side_effect=AssertionError('Unexpected network'))
        self.assertEqual(len(download_models(self.root,opener=fail)['reused']),1);fail.assert_not_called()
        self.assertFalse(self.stages())
        self.assertFalse(list(self.target().parent.glob('.model-download-*')))

    def test_pending_distribution_reports_progress_and_never_downloads(self):
        self.manifest['distribution'].update(repo_id=None,revision=None);self.save()
        opener=Mock();self.assertEqual(model_status(self.root)['distribution']['status'],'pending')
        with self.assertRaisesRegex(ValueError,'in progress'):download_models(self.root,opener=opener)
        opener.assert_not_called();self.assertFalse(self.target().exists())
        self.target().parent.mkdir();self.target().write_bytes(self.payload)
        self.assertTrue(download_models(self.root,opener=opener)['ready']);opener.assert_not_called()

    def test_floating_revisions_and_unsafe_paths_are_rejected_before_network(self):
        original=copy.deepcopy(self.manifest)
        for revision in ('main','v1','refs/pr/1','a'*39,'a'*41):
            with self.subTest(revision=revision):
                self.manifest=copy.deepcopy(original);self.manifest['distribution']['revision']=revision;self.save()
                with self.assertRaisesRegex(ValueError,'40-hex'):download_models(self.root,opener=Mock())
        for name in ('../outside.safetensors','/absolute.safetensors','C:/outside.safetensors','folder\\outside.safetensors'):
            with self.subTest(name=name):
                self.manifest=copy.deepcopy(original);self.manifest['examples'][0]['files']={name:original['examples'][0]['files']['policy.safetensors']};self.save()
                with self.assertRaises(ValueError):download_models(self.root,opener=Mock())

    def test_size_hash_and_interrupted_stream_fail_without_publishing(self):
        class Interrupted(Response):
            def read(self,*_):raise OSError('isolated interrupted stream')
        for response,error in ((Response(self.payload+b'!'),ValueError),(Response(b'x'*len(self.payload)),ValueError),
                               (Response(self.payload[:-1]),ValueError),(Interrupted(self.payload),OSError),
                               (Response(self.payload,length=len(self.payload)+1),ValueError)):
            with self.subTest(response=type(response).__name__):
                with self.assertRaises(error):download_models(self.root,opener=lambda *a,**k:response)
                self.assertFalse(self.target().exists())
                self.assertFalse(self.stages())

    def test_conflicting_existing_file_is_preserved_without_network(self):
        self.target().parent.mkdir();self.target().write_bytes(b'user file')
        opener=Mock(side_effect=AssertionError('Network before conflict check'))
        with self.assertRaisesRegex(ValueError,'preserving'):download_models(self.root,opener=opener)
        self.assertEqual(self.target().read_bytes(),b'user file');opener.assert_not_called()

    def test_atomic_publication_never_replaces_a_file_created_during_download(self):
        def opening(*a,**k):
            self.target().write_bytes(b'concurrent user file')
            return Response(self.payload)
        with self.assertRaisesRegex(ValueError,'refusing to replace'):download_models(self.root,opener=opening)
        self.assertEqual(self.target().read_bytes(),b'concurrent user file')

    def test_non_https_response_and_redirect_are_rejected(self):
        with self.assertRaisesRegex(ValueError,'HTTPS'):
            download_models(self.root,opener=lambda *a,**k:Response(self.payload,url='http://example.invalid/file'))
        self.assertFalse(self.target().exists())
        with self.assertRaisesRegex(ValueError,'HTTPS'):
            _HttpsRedirect().redirect_request(Request('https://huggingface.co/file'),None,302,'',{},'http://example.invalid/file')

    def test_only_selection_and_unknown_model(self):
        other=copy.deepcopy(self.manifest['examples'][0]);other['id']='other-model';self.manifest['examples'].append(other);self.save()
        result=download_models(self.root,only='fixture-model',opener=self.open)
        self.assertTrue(result['ready']);self.assertFalse(io_path(self.root/'data/robotics_examples/other-model/policy.safetensors').exists())
        with self.assertRaisesRegex(ValueError,'Unknown'):download_models(self.root,only='unknown',opener=Mock())

    def test_reparse_destination_is_rejected_before_io(self):
        opener=Mock()
        with patch.object(Path,'is_junction',autospec=True,side_effect=lambda p:p.name=='fixture-model'):
            with self.assertRaisesRegex(ValueError,'Linked model path'):download_models(self.root,opener=opener)
        opener.assert_not_called();self.assertFalse(self.target().exists())

    def test_canonical_models_status_does_not_need_runtime_python_or_install(self):
        spec=importlib.util.spec_from_file_location('download_setup',ROOT/'tools/studio_robotics_setup.py')
        setup=importlib.util.module_from_spec(spec);spec.loader.exec_module(setup)
        captured=io.StringIO()
        with patch.object(setup,'PROJECT',self.root),patch.object(setup,'PYTHON',self.root/'absent-python'),patch.object(setup.sys,'argv',['setup','models','--status']),patch.object(setup.subprocess,'run',side_effect=AssertionError('Unexpected runtime/install process')),contextlib.redirect_stdout(captured):
            setup.main()
        result=json.loads(captured.getvalue());self.assertFalse(result['ready'])
        self.assertEqual(result['distribution']['provider'],'huggingface')

    def test_long_paths_use_existing_helpers_and_clean_the_stage(self):
        self.root=self.root/('long-'+'a'*110)/('long-'+'b'*110)
        self.assertGreater(len(str(self.root)),300);io_path(self.root).mkdir(parents=True)
        self.save();self.assertTrue(download_models(self.root,opener=self.open)['ready'])
        self.assertEqual(self.target().read_bytes(),self.payload)

    def test_stdlib_only_status_without_site_packages_or_numpy(self):
        code="import sys;sys.path.insert(0,sys.argv[1]);from studio_model_download import model_status;assert model_status(sys.argv[2])['distribution']['provider']=='huggingface'"
        subprocess.run([sys.executable,'-S','-c',code,str(ROOT/'tools/g1_workbench'),str(self.root)],check=True,capture_output=True,text=True,timeout=20)


if __name__=='__main__':unittest.main()
