"""Actual local pose-reader thread with isolated files; no renderer/model/GPU."""
import contextlib
import errno
import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from studio_robotics_display import LocalDisplayInputs,PoseSnapshotReader
from display_worker import DisplayEnded
from display_pose import unpack_pose


class LocalPoseReadTest(unittest.TestCase):
    def setUp(self):
        root=Path(__file__).resolve().parents[2]/'tmp/robotics/tests/pose-read'
        root.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=root);self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)
        recipe=self.root/'recipe.json';recipe.write_text('{}')
        self.identity=dict(workspace='manipulation',pid=42,owner='fixture',epoch=1,model='fixture',environment='contract',
            recipe_path=str(recipe),pose_path=str(self.root/'pose.bin'),interest_path=str(self.root/'view-interest'))
        self.contract=dict(sha256='contract')
        self.pose_path=self.root/'pose.bin';self.pose_path.write_bytes(self.packet(2))
        with patch.dict(os.environ,DOROBOT_ROBOTICS_DATA_ROOT=str(self.root)):
            self.inputs=LocalDisplayInputs(dict(identity=self.identity,pid=42,slot=1,size=[320,240]))
        self.trace=SimpleNamespace(phase=Mock());self.thread=None
        self.addCleanup(self.stop)

    def packet(self,serial,identity=None):
        header=dict(identity=identity or self.identity,serial=serial,links=[],objects=[],sequence=serial,
            sim_time=serial*.02,marker=None,joints={},follow_anchor=None)
        data=json.dumps(header).encode('utf-8')
        return struct.pack('<I',len(data))+data

    def stop(self):
        self.inputs.finish(DisplayEnded('cpu-fixture-stop'))
        if self.thread:
            self.thread.join(1);self.assertFalse(self.thread.is_alive())

    def start(self):
        self.thread=threading.Thread(target=self.inputs.pose_reader,
            args=(self.identity,self.contract,'unused',self.trace))
        self.thread.start()

    def permission(self,winerror=None):
        error=PermissionError(errno.EACCES,'isolated pose refusal',str(self.pose_path))
        if winerror is not None:error.winerror=winerror
        return error

    @unittest.skipUnless(os.name=='nt','Windows read-sharing recovery')
    def test_transient_read_refusals_retain_last_pose_and_recover_also_without_a_first_frame(self):
        for previous in [None,unpack_pose(self.packet(1),self.identity,self.contract)]:
            with self.subTest(previous=previous is not None):
                self.inputs.pose=previous;actual=Path.read_bytes;calls=0;logs=io.StringIO()
                def read(path):
                    nonlocal calls
                    if path==self.pose_path:
                        calls+=1
                        if calls<=3:
                            self.assertIs(self.inputs.pose,previous)
                            raise self.permission(32 if calls==2 else None)
                    return actual(path)
                with patch.object(Path,'read_bytes',read),contextlib.redirect_stderr(logs):
                    self.start()
                    with self.inputs.condition:
                        self.assertTrue(self.inputs.condition.wait_for(lambda:self.inputs.pose is not previous or self.inputs.stop.is_set(),2))
                    self.assertFalse(self.inputs.stop.is_set())
                    self.assertEqual(self.inputs.pose[0]['serial'],2)
                    self.stop()
                self.assertIn('pose_read_retrying',logs.getvalue());self.assertIn('pose_read_recovered',logs.getvalue())
                self.inputs.stop.clear();self.inputs.end=None

    @unittest.skipUnless(os.name=='nt','Windows read-sharing recovery')
    def test_persistent_refusal_is_bounded_and_reports_the_real_path_and_error_fields(self):
        previous=unpack_pose(self.packet(1),self.identity,self.contract);self.inputs.pose=previous
        logs=io.StringIO()
        with patch.object(Path,'read_bytes',side_effect=self.permission()) as read,contextlib.redirect_stderr(logs):
            self.start();self.thread.join(1)
        self.assertFalse(self.thread.is_alive());self.assertTrue(self.inputs.stop.is_set())
        self.assertIs(self.inputs.pose,previous);self.assertIsInstance(self.inputs.end,PermissionError)
        self.assertLessEqual(read.call_count,25)
        records=[json.loads(line.split(' ',1)[1])for line in logs.getvalue().splitlines()]
        self.assertEqual([r['kind'] for r in records],['pose_read_retrying','pose_read_failed'])
        self.assertEqual(records[-1]['filename'],str(self.pose_path));self.assertEqual(records[-1]['errno'],errno.EACCES)
        self.assertIn('winerror',records[-1]);self.assertGreater(records[-1]['timestamp_unix_ms'],0)

    def test_malformed_pose_and_wrong_identity_are_still_rejected_without_read_retries(self):
        for payload,kind in [(b'bad',Exception),(self.packet(2,dict(self.identity,epoch=2)),DisplayEnded)]:
            with self.subTest(kind=kind):
                self.pose_path.write_bytes(payload)
                with patch.object(Path,'read_bytes',wraps=self.pose_path.read_bytes) as read:
                    self.start();self.thread.join(1)
                self.assertFalse(self.thread.is_alive());self.assertIsInstance(self.inputs.end,kind)
                self.assertIsNone(self.inputs.pose);self.assertEqual(read.call_count,1)
                self.inputs.stop.clear();self.inputs.end=None

    @unittest.skipUnless(os.name=='nt','Windows read-sharing recovery')
    def test_stop_during_retry_exits_normally_without_overwriting_stop_reason(self):
        def read(path):
            self.inputs.finish(DisplayEnded('normal-stop'))
            raise self.permission()
        with patch.object(Path,'read_bytes',read),contextlib.redirect_stderr(io.StringIO()):
            self.start();self.thread.join(1)
        self.assertFalse(self.thread.is_alive());self.assertIsInstance(self.inputs.end,DisplayEnded)
        self.assertEqual(str(self.inputs.end),'normal-stop')

    def test_unclassified_permission_failure_is_not_swallowed(self):
        reader=PoseSnapshotReader(self.pose_path)
        with patch.object(Path,'read_bytes',side_effect=self.permission(87)) as read:
            with self.assertRaises(PermissionError):reader.read()
        self.assertEqual(read.call_count,1)


if __name__=='__main__':unittest.main()
