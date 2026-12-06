"""Publication/ACL checks use explicitly created, disposable project fixtures."""
import ctypes
import json
from contextlib import nullcontext
import os
from pathlib import Path
import shutil
import stat
import tempfile
import unittest
from unittest.mock import patch
import uuid

from artifact_staging import create_publish_stage,publish_staging_directory,_check_cleanup_scope
from assets import ROOT
from checkpoints import publish_checkpoint


def windows_acl(path):
    from ctypes import wintypes
    advapi32=ctypes.WinDLL('advapi32',use_last_error=True)
    kernel32=ctypes.WinDLL('kernel32',use_last_error=True)
    class ACL_SIZE_INFORMATION(ctypes.Structure):
        _fields_=[('AceCount',wintypes.DWORD),('AclBytesInUse',wintypes.DWORD),('AclBytesFree',wintypes.DWORD)]
    class ACE_HEADER(ctypes.Structure):
        _fields_=[('AceType',ctypes.c_ubyte),('AceFlags',ctypes.c_ubyte),('AceSize',wintypes.WORD)]
    advapi32.GetNamedSecurityInfoW.argtypes=[wintypes.LPCWSTR,wintypes.DWORD,wintypes.DWORD,ctypes.c_void_p,ctypes.c_void_p,ctypes.POINTER(ctypes.c_void_p),ctypes.c_void_p,ctypes.POINTER(ctypes.c_void_p)]
    advapi32.GetNamedSecurityInfoW.restype=wintypes.DWORD
    advapi32.GetSecurityDescriptorControl.argtypes=[ctypes.c_void_p,ctypes.POINTER(wintypes.WORD),ctypes.POINTER(wintypes.DWORD)]
    advapi32.GetSecurityDescriptorControl.restype=wintypes.BOOL
    advapi32.GetAclInformation.argtypes=[ctypes.c_void_p,ctypes.c_void_p,wintypes.DWORD,wintypes.DWORD]
    advapi32.GetAclInformation.restype=wintypes.BOOL
    advapi32.GetAce.argtypes=[ctypes.c_void_p,wintypes.DWORD,ctypes.POINTER(ctypes.c_void_p)]
    advapi32.GetAce.restype=wintypes.BOOL
    kernel32.LocalFree.argtypes=[ctypes.c_void_p]
    kernel32.LocalFree.restype=ctypes.c_void_p
    dacl=ctypes.c_void_p();sd=ctypes.c_void_p()
    status=advapi32.GetNamedSecurityInfoW(str(path),1,0x00000004,None,None,ctypes.byref(dacl),None,ctypes.byref(sd))
    if status!=0:raise ctypes.WinError(status)
    try:
        control=wintypes.WORD();revision=wintypes.DWORD()
        if not advapi32.GetSecurityDescriptorControl(sd,ctypes.byref(control),ctypes.byref(revision)):
            raise ctypes.WinError(ctypes.get_last_error())
        inherited=0
        if dacl.value:
            info=ACL_SIZE_INFORMATION()
            if not advapi32.GetAclInformation(dacl,ctypes.byref(info),ctypes.sizeof(info),2):
                raise ctypes.WinError(ctypes.get_last_error())
            for index in range(info.AceCount):
                ace=ctypes.c_void_p()
                if not advapi32.GetAce(dacl,index,ctypes.byref(ace)):
                    raise ctypes.WinError(ctypes.get_last_error())
                if ctypes.cast(ace,ctypes.POINTER(ACE_HEADER)).contents.AceFlags&0x10:inherited+=1
        return {'protected':bool(control.value&0x1000),'inherited':inherited}
    finally:
        if sd.value:kernel32.LocalFree(sd)


class ArtifactStages(unittest.TestCase):
    def setUp(self):
        self.base=ROOT/'tmp/profile-integration-qualification/stage-tests'
        self.base.mkdir(parents=True,exist_ok=True)
        # Do not use TemporaryDirectory for this parent: the test must observe
        # the project's normal inherited Windows permissions.
        self.root=self.base/uuid.uuid4().hex;self.root.mkdir(mode=0o777)
        self.addCleanup(self.cleanup)

    def cleanup(self):
        self.assertEqual(self.root.resolve().parent,self.base.resolve())
        self.assertFalse(self.root.is_symlink() or self.root.is_junction())
        shutil.rmtree(self.root)

    def test_stage_and_published_child_keep_parent_inheritance(self):
        with publish_staging_directory(self.root,prefix='.asset-') as stage:
            child=stage/'assembly';child.mkdir();(child/'marker.json').write_text('fixture')
            if os.name=='nt':
                for path in (stage,child,child/'marker.json'):
                    acl=windows_acl(path);self.assertFalse(acl['protected']);self.assertGreater(acl['inherited'],0)
            else:self.assertEqual(stat.S_IMODE(stage.stat().st_mode),0o700)
            published=self.root/'published';child.rename(published)
        self.assertEqual((published/'marker.json').read_text(),'fixture')
        self.assertFalse(stage.exists())
        if os.name=='nt':self.assertFalse(windows_acl(published)['protected'])

    @unittest.skipUnless(os.name=='nt','Windows mkdir(0700) protected DACL behavior')
    def test_python_private_temporary_directory_is_distinct_from_publish_stage(self):
        private=Path(tempfile.mkdtemp(dir=self.root))
        normal=create_publish_stage(self.root,prefix='.publish-')
        self.assertTrue(windows_acl(private)['protected'])
        self.assertFalse(windows_acl(normal)['protected'])

    def test_failure_context_cleans_only_its_own_stage(self):
        sibling=self.root/'user-marker';sibling.write_text('retain')
        with self.assertRaisesRegex(RuntimeError,'fixture failure'):
            with publish_staging_directory(self.root,prefix='.failed-') as stage:
                (stage/'partial').write_text('incomplete');raise RuntimeError('fixture failure')
        self.assertFalse(stage.exists());self.assertEqual(sibling.read_text(),'retain')

    def test_checkpoint_no_overwrite_and_failed_save_preserves_previous_pointer(self):
        def save(path):
            for name in ('config.json','model.safetensors','g1-contract.json','dataset-stats.json','trainer.pt'):
                (path/name).write_bytes(b'ACL fixture only, not trained weights')
        published=publish_checkpoint(self.root,'policy',save,training_step=2,final=True)
        pointer=(self.root/'checkpoint.json').read_bytes()
        if os.name=='nt':self.assertFalse(windows_acl(published)['protected'])
        with self.assertRaises(ValueError):publish_checkpoint(self.root,'policy',save,training_step=3,final=True)
        def fail(path):
            (path/'partial').write_text('retained failure');raise RuntimeError('incomplete fixture')
        with self.assertRaises(RuntimeError):publish_checkpoint(self.root,'checkpoints/step-000000003',fail,training_step=3,final=False)
        self.assertEqual((self.root/'checkpoint.json').read_bytes(),pointer)
        self.assertFalse((self.root/'checkpoints/step-000000003').exists())
        self.assertEqual(len(list((self.root/'checkpoints').glob('.step-000000003.incomplete-*'))),1)

    def test_permission_denial_is_not_retried_and_prefix_escape_is_rejected(self):
        with patch('artifact_staging.WINDOWS',True),patch.object(Path,'mkdir',side_effect=PermissionError('fixture denial')) as create:
            with self.assertRaises(PermissionError):create_publish_stage(self.root,prefix='.fixture-')
            self.assertEqual(create.call_count,1)
        for prefix in ('../escape','..\\escape','/root','\0'):
            with self.assertRaises(ValueError):create_publish_stage(self.root,prefix=prefix)
        # Pure scope checks; no real data or OS roots reach cleanup.
        with self.assertRaises(ValueError):_check_cleanup_scope(self.root,self.root)

    def test_cleanup_rejects_parent_resolution_drift_without_deleting(self):
        original_parent=self.root/'original';original_parent.mkdir()
        stage=original_parent/'.stage';stage.mkdir();(stage/'retained').write_text('fixture')
        redirected=self.root/'redirected';redirected.mkdir()
        original_resolve=Path.resolve
        def resolution(path,*args,**kwargs):
            if path==original_parent:return redirected
            if path==stage:return redirected/stage.name
            return original_resolve(path,*args,**kwargs)
        # Pure validation simulates both paths resolving through a substituted
        # parent. No link to real user data or destructive operation is used.
        with patch.object(Path,'resolve',resolution):
            with self.assertRaisesRegex(ValueError,'parent changed'):_check_cleanup_scope(stage,original_parent)
        self.assertEqual((stage/'retained').read_text(),'fixture');self.assertEqual(list(redirected.iterdir()),[])

    def test_custom_assembly_publishes_and_preserves_mismatched_existing_bytes(self):
        import hashlib
        import prepare_g1_23_custom as preparation
        declaration=self.root/'body.json';declaration.write_text('{}')
        design=self.root/'design.json';design.write_text('{}')
        output=self.root/'assets'
        payload=b'assembly permission fixture, not physical geometry'
        def build(directory,*args):
            directory.mkdir();(directory/'mesh.stl').write_bytes(payload)
            record={'files':{'mesh.stl':hashlib.sha256(payload).hexdigest()}}
            (directory/'assembly.json').write_text(json.dumps(record))
            return record
        with patch.object(preparation,'OUTPUT',output),patch.object(preparation,'BODY_DECLARATION',declaration),patch.object(preparation,'DESIGN',design),patch.object(preparation,'sources',return_value={}),patch.object(preparation,'build',side_effect=build),patch('prepare_g1_23_assets.geometry_ready',return_value=True),patch('manage.lock',side_effect=lambda *args:nullcontext()):
            preparation.prepare()
            pointer=(output/'current.json').read_bytes()
            target=output/json.loads(pointer)['assembly_sha256']
            self.assertEqual((target/'mesh.stl').read_bytes(),payload)
            if os.name=='nt':self.assertFalse(windows_acl(target)['protected'])
            (target/'mesh.stl').write_bytes(b'intentionally altered isolated fixture')
            with self.assertRaisesRegex(ValueError,'Changed previously prepared'):preparation.prepare()
            self.assertEqual((output/'current.json').read_bytes(),pointer)
            self.assertEqual((target/'mesh.stl').read_bytes(),b'intentionally altered isolated fixture')
            self.assertEqual(list(output.glob('.assembly-incomplete-*')),[])


if __name__=='__main__':unittest.main()
