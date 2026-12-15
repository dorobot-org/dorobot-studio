"""Publication-only tests on dedicated synthetic fixtures; no real gate activation."""
from copy import deepcopy
import ctypes
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[1]
sys.path.insert(0,str(ROOT/'tools/g1_workbench'))
import ur3_hand_e_teacher_gate as gate
from ur3_hand_e_model import canonical
from task_workflows import UR3_BLOCK_POSITIONS
from local_paths import io_path


def digest(data):return hashlib.sha256(data).hexdigest()


RUNTIME=b'''class Runtime:
    def create_scene(self, document):
        return document
    def agent_step(self):
        return "original control"
    def run(self):
        module_period = None
        rates = None
        self.sim.step(module_period() if module_period else .02, **({'action_rates': rates} if rates else {}))
'''


class TeacherPublication(unittest.TestCase):
    def setUp(self):
        base=ROOT/'tmp/ur3-publication-cpu';base.mkdir(exist_ok=True)
        self.area=tempfile.TemporaryDirectory(dir=io_path(base));self.addCleanup(self.area.cleanup)
        self.root=Path(self.area.name).resolve();self.cache=self.root/'.cache/robot-profiles/dual-ur3-hand-e'
        self.cache.mkdir(parents=True);self.receipt=self.cache/'teacher-qualification.json'
        self.packages=self.cache/'teacher-qualifications'
        self.runtime=self.root/gate.RUNTIME_SOURCE;self.runtime.parent.mkdir(parents=True)
        self.runtime.write_bytes(RUNTIME)
        self.sources={}
        for name in gate.CONTROL_SOURCES:
            target=self.root/name;target.parent.mkdir(parents=True,exist_ok=True)
            data=('Explicit synthetic CPU control fixture: '+name).encode();target.write_bytes(data)
            self.sources[name]=digest(data)
        self.sources[gate.RUNTIME_SOURCE]=digest(RUNTIME)
        self.physics={}
        for name,data in (('.cache/native-simulation/win32/cpu-fixture/runtime.exe',b'Never executable: CPU fixture'),
                          ('.cache/native-simulation/win32/cpu-fixture/build.json',b'{"synthetic":true}')):
            target=self.root/name;target.parent.mkdir(parents=True,exist_ok=True);target.write_bytes(data)
            self.physics[name]=digest(data);self.sources[name]=digest(data)
        operation=dict(environment_contract=dict(id=gate.ENVIRONMENT_ID,sha256='a'*64),
                       physics_contract=dict(schema='explicit-synthetic-CPU-fixture'))
        self.binding=dict(model_sha256=gate.MODEL_SHA256,assembly_sha256=gate.ASSEMBLY_SHA256,
            operation_sha256=digest(canonical(operation)),**operation)
        self.payloads={}
        def add(name,data):
            self.payloads[name]=data if isinstance(data,bytes) else canonical(data)+b'\n'
            return name
        runner=b'"""Synthetic CPU fixture; never ran a physical robot."""\n'
        runner_source='tmp/physical-fixture/runner.py';self.sources[runner_source]=digest(runner)
        plan=dict(source_files=self.sources,positions_m=[list(p) for p in UR3_BLOCK_POSITIONS],
            frozen_task=dict(robot_contract=dict(model_sha256=gate.MODEL_SHA256),operation_contract=operation,**operation))
        plan_file=add('history/frozen-plan.json',plan)
        runner_file=add('history/runner.py',runner)
        runtime_file=add('history/runtime.py',RUNTIME)
        new_runner=add('publication/runner.py',b'publication-only synthetic fixture')
        new_gate=add('publication/gate.py',b'publication-only validator fixture')
        amendment=add('publication/amendment.json',dict(schema='dorobot.ur3-teacher-self-contained-publication-amendment.v1',
            original_script_sha256=digest(runner),executed_plan_sha256=digest(self.payloads[plan_file]),
            amended_script_sha256=digest(self.payloads[new_runner]),amended_gate_sha256=digest(self.payloads[new_gate])))
        cases=[]
        for index,position in enumerate(UR3_BLOCK_POSITIONS):
            assessment=dict(protocol='dorobot.ur3-hand-e-block.endpoint-score.v1',done=True,success=True,
                lift_verified=True,released=True,body_stable=True,
                geometry_quality=dict(schema='dorobot.ur3-hand-e-block.geometry.v1',quality_valid=True,
                    violation_latched=False,max_observed_penetration_m=.0007),
                lift_evidence=dict(high_endpoints=30,bilateral_endpoints=30,minimum_rise_m=.08),
                placement_endpoints=25,held_seconds=.5,placement_error_xy_m=.0002,support_gap_m=0.,
                tcp_retreat_m=.1,settle_displacement_m=.00001)
            result=add(f'cases/{index}/result.json',dict(passed=True,position_index=index,teacher_used=True,
                learned_policy_used=False,object_commands_during_episode=0,episode_boundary_resets=1,
                actual_initial_position_m=list(position),source_group=f'ur3-hande-block-left-anchor-{index}',
                controls=530,sim_time=10.6,terminal=dict(evaluation=assessment)))
            supervisor=add(f'cases/{index}/supervisor.json',dict(exit_code=0,timed_out=False,owned_processes_alive=[],cleanup_errors=[]))
            cases.append(dict(position_index=index,result_file=result,supervisor_file=supervisor))
        self.manifest=dict(schema=gate.SCHEMA,platform=sys.platform,teacher_id=gate.UR3_BLOCK_TEACHER,
            model_sha256=gate.MODEL_SHA256,assembly_sha256=gate.ASSEMBLY_SHA256,environment_id=gate.ENVIRONMENT_ID,
            positions_m=[list(p) for p in UR3_BLOCK_POSITIONS],position_jitter_m=0.,yaw_jitter_rad=0.,
            continuous_domain_qualified=False,asset_binding=self.binding,
            control_sources={name:self.sources[name] for name in gate.CONTROL_SOURCES},physics_build_files=self.physics,
            runtime_control=dict(source_file=gate.RUNTIME_SOURCE,snapshot_file=runtime_file,
                                 regions=gate.runtime_control_regions(self.runtime)),
            history=dict(frozen_plan_file=plan_file,runner_source_file=runner_source,runner_snapshot_file=runner_file),
            publication=dict(amendment_file=amendment,runner_snapshot_file=new_runner,gate_snapshot_file=new_gate),
            cases=cases,files={name:digest(data) for name,data in self.payloads.items()})
        self.patch=patch.multiple(gate,ROOT=self.root,CACHE=self.cache,RECEIPT=self.receipt,PACKAGES=self.packages,
                                  LEGACY_RECEIPT=self.root/'data/teacher-qualification.json')
        self.patch.start();self.addCleanup(self.patch.stop)
        self.asset_patch=patch.object(gate,'_current_binding',return_value=deepcopy(self.binding))
        self.asset_patch.start();self.addCleanup(self.asset_patch.stop)
        gate._verified.cache_clear()

    def publish(self):return gate.publish_bundle(deepcopy(self.manifest),deepcopy(self.payloads))

    def test_complete_content_addressed_bundle_and_no_overwrite(self):
        result=self.publish();directory=Path(result['directory'])
        self.assertEqual(gate._sha(directory/'manifest.json'),result['pointer']['package_sha256'])
        self.assertEqual(gate.qualification(),self.manifest)
        before=self.receipt.read_bytes()
        with self.assertRaises(FileExistsError):self.publish()
        self.assertEqual(self.receipt.read_bytes(),before)
        self.assertEqual(list(self.cache.glob('*.pending')),[])

    def test_atomic_pointer_reader_only_sees_absent_or_complete_json(self):
        target=self.cache/'atomic-reader.json';value=dict(payload='x'*200000)
        stage_ready=threading.Event();release=threading.Event();observed=threading.Event();stop=threading.Event()
        failures=[];parsed=[];flushed=[];original_rename=os.rename;original_link=os.link;original_fsync=os.fsync
        def commit(source,destination,*args,**kwargs):
            if Path(destination)==target:
                self.assertFalse(target.exists());self.assertTrue(flushed)
                self.assertEqual(json.loads(Path(source).read_text(encoding='utf-8')),value)
                stage_ready.set();self.assertTrue(release.wait(5))
            operation=original_rename if os.name=='nt' else original_link
            return operation(source,destination,*args,**kwargs)
        def fsync(descriptor):flushed.append(True);return original_fsync(descriptor)
        def reader():
            while not stop.is_set():
                try:
                    parsed.append(json.loads(target.read_text(encoding='utf-8')));observed.set()
                except FileNotFoundError:pass
                except Exception as error:failures.append(str(error));observed.set()
                stop.wait(.001)
        def writer():
            try:gate.atomic_create_json(target,value)
            except Exception as error:failures.append(str(error));stage_ready.set()
        operation='rename' if os.name=='nt' else 'link'
        thread=threading.Thread(target=reader);producer=threading.Thread(target=writer)
        with patch.object(gate.os,operation,side_effect=commit),patch.object(gate.os,'fsync',side_effect=fsync):
            thread.start();producer.start()
            try:
                self.assertTrue(stage_ready.wait(5));self.assertFalse(target.exists());release.set()
                producer.join(5);self.assertFalse(producer.is_alive());self.assertTrue(observed.wait(5))
            finally:release.set();stop.set();producer.join(5);thread.join(5)
        self.assertEqual(failures,[]);self.assertTrue(parsed);self.assertTrue(all(item==value for item in parsed))

    def test_failed_fsync_leaves_no_pointer_or_partial_file(self):
        target=self.cache/'fsync-failure.json'
        with patch.object(gate.os,'fsync',side_effect=OSError('injected fixture fsync error')):
            with self.assertRaisesRegex(OSError,'fixture'):gate.atomic_create_json(target,dict(complete=True))
        self.assertFalse(target.exists());self.assertEqual(list(self.cache.glob('*.pending')),[])

    def test_existing_pointer_and_legacy_receipt_are_never_replaced(self):
        self.receipt.write_bytes(b'original immutable bytes')
        with self.assertRaises(FileExistsError):gate.atomic_create_json(self.receipt,dict(replacement=True))
        self.assertEqual(self.receipt.read_bytes(),b'original immutable bytes')
        self.receipt.unlink()  # explicitly created isolated fixture only
        gate.LEGACY_RECEIPT.parent.mkdir(parents=True);gate.LEGACY_RECEIPT.write_bytes(b'legacy fixture')
        with self.assertRaises(FileExistsError):self.publish()
        self.assertFalse(self.receipt.exists());self.assertEqual(gate.LEGACY_RECEIPT.read_bytes(),b'legacy fixture')

    def test_package_tamper_is_rejected(self):
        result=self.publish();path=Path(result['directory'])/'cases/0/result.json'
        path.write_bytes(path.read_bytes()+b' ');gate._verified.cache_clear()
        with self.assertRaisesRegex(ValueError,'evidence changed'):gate.qualification()

    def test_cleanup_of_isolated_tmp_does_not_invalidate_runtime_gate(self):
        temporary=self.root/'tmp';temporary.mkdir();(temporary/'runner.py').write_bytes(b'old temporary fixture')
        self.publish()
        self.assertTrue(temporary.resolve(strict=True).is_relative_to(self.root))
        self.assertFalse(temporary.is_symlink() or temporary.is_junction())
        shutil.rmtree(temporary)  # explicitly created fixture, never the real project tmp
        gate._verified.cache_clear()
        self.assertEqual(gate.qualification(),self.manifest)

    def test_runtime_metadata_amendment_preserves_gate_but_control_change_is_rejected(self):
        self.publish();original=self.runtime.read_bytes()
        self.runtime.write_bytes(original+b'\n# New operation/token receipt metadata only\nmetadata_schema = "v2"\n')
        gate._verified.cache_clear();self.assertEqual(gate.qualification(),self.manifest)
        self.runtime.write_bytes(self.runtime.read_bytes().replace(b'original control',b'changed control'))
        gate._verified.cache_clear()
        with self.assertRaisesRegex(ValueError,'physical control changed'):gate.qualification()

    @unittest.skipUnless(os.name=='nt','Windows ACL inheritance check')
    def test_pointer_and_package_keep_ordinary_acl_inheritance(self):
        from ctypes import wintypes
        result=self.publish()
        api=ctypes.WinDLL('advapi32',use_last_error=True)
        api.GetFileSecurityW.argtypes=[wintypes.LPCWSTR,wintypes.DWORD,wintypes.LPVOID,wintypes.DWORD,ctypes.POINTER(wintypes.DWORD)]
        api.GetSecurityDescriptorControl.argtypes=[wintypes.LPVOID,ctypes.POINTER(wintypes.WORD),ctypes.POINTER(wintypes.DWORD)]
        for path in (self.receipt,Path(result['directory']),Path(result['directory'])/'manifest.json'):
            required=wintypes.DWORD();api.GetFileSecurityW(str(path),4,None,0,ctypes.byref(required))
            buffer=ctypes.create_string_buffer(required.value)
            self.assertTrue(api.GetFileSecurityW(str(path),4,buffer,len(buffer),ctypes.byref(required)))
            control=wintypes.WORD();revision=wintypes.DWORD()
            self.assertTrue(api.GetSecurityDescriptorControl(buffer,ctypes.byref(control),ctypes.byref(revision)))
            self.assertFalse(control.value&0x1000,str(path))  # SE_DACL_PROTECTED



    def replacement(self):
        value=deepcopy(self.manifest);value['finite_test_revision']=2
        return value,deepcopy(self.payloads)

    def test_explicit_cas_preserves_previous_pointer_bytes_and_bundle(self):
        old=self.publish();before=self.receipt.read_bytes();expected=digest(before)
        old_inventory={name:path.read_bytes() for name,path in gate._inventory(Path(old['directory'])).items()}
        manifest,payloads=self.replacement()
        new=gate.publish_bundle(manifest,payloads,expected_previous_pointer_sha256=expected)
        self.assertNotEqual(old['pointer'],new['pointer'])
        self.assertEqual((self.cache/'teacher-pointer-history'/(expected+'.json')).read_bytes(),before)
        self.assertEqual(old_inventory,{name:path.read_bytes() for name,path in gate._inventory(Path(old['directory'])).items()})
        self.assertEqual(gate.qualification(),manifest)
        self.assertFalse((self.cache/'.teacher-publication.lock').exists())

    def test_stale_cas_rejects_before_package_or_pointer_mutation(self):
        self.publish();before=self.receipt.read_bytes();packages=set(self.packages.iterdir())
        manifest,payloads=self.replacement()
        with self.assertRaisesRegex(ValueError,'Stale expected'):
            gate.publish_bundle(manifest,payloads,expected_previous_pointer_sha256='0'*64)
        self.assertEqual(self.receipt.read_bytes(),before)
        self.assertEqual(set(self.packages.iterdir()),packages)
        self.assertFalse((self.cache/'.teacher-publication.lock').exists())

    def test_failed_atomic_replacement_keeps_old_active_complete_pointer(self):
        self.publish();before=self.receipt.read_bytes();manifest,payloads=self.replacement()
        with patch.object(gate.os,'replace',side_effect=OSError('fixture atomic replace failure')):
            with self.assertRaisesRegex(OSError,'fixture atomic'):
                gate.publish_bundle(manifest,payloads,expected_previous_pointer_sha256=digest(before))
        self.assertEqual(self.receipt.read_bytes(),before)
        self.assertEqual(gate.qualification(),self.manifest)
        self.assertEqual(list(self.cache.glob('*.pending')),[])
        self.assertFalse((self.cache/'.teacher-publication.lock').exists())
        for directory in self.packages.iterdir():gate.verify_bundle(directory)

    def test_invalid_new_proof_never_switches_active_pointer(self):
        self.publish();before=self.receipt.read_bytes();manifest,payloads=self.replacement()
        case=json.loads(payloads['cases/4/result.json']);case['passed']=False
        payloads['cases/4/result.json']=canonical(case)+b'\n'
        manifest['files']['cases/4/result.json']=digest(payloads['cases/4/result.json'])
        with self.assertRaises(ValueError):
            gate.publish_bundle(manifest,payloads,expected_previous_pointer_sha256=digest(before))
        self.assertEqual(self.receipt.read_bytes(),before)
        self.assertEqual(len(list(self.packages.iterdir())),1)
        self.assertEqual(list(self.packages.glob('.teacher-qualification-stage-*')),[])

    def test_fresh_schema_has_full_sources_and_no_publication_amendment(self):
        from scene_profiles import observation_contract
        self.manifest['schema']=gate.FRESH_SCHEMA
        self.manifest.pop('publication')
        self.payloads={name:data for name,data in self.payloads.items() if not name.startswith('publication/')}
        profile=observation_contract('nexus-balanced-rgbd-v3')
        plan=json.loads(self.payloads['history/frozen-plan.json']);plan['frozen_task']['observation_profile']=profile
        for name in gate.SENSOR_SOURCES:
            path=self.root/name;path.parent.mkdir(parents=True,exist_ok=True)
            data=('Synthetic CPU sensor source: '+name).encode();path.write_bytes(data);self.sources[name]=digest(data)
        plan['source_files']=self.sources
        self.payloads['history/frozen-plan.json']=canonical(plan)+b'\n'
        self.manifest['observation_profile']=profile
        self.manifest['sensor_sources']={name:self.sources[name] for name in gate.SENSOR_SOURCES}
        for index in range(5):
            for label in ('home','hold','released'):
                self.payloads[f'cases/{index}/{label}-state.json']=canonical(dict(observation_profile=profile))+b'\n'
                for camera in ('head','left_wrist','right_wrist'):
                    for suffix in ('-rgb.png','-depth.npy'):
                        self.payloads[f'cases/{index}/{label}-{camera}{suffix}']=b'Explicit synthetic CPU publication fixture'
        snapshots={}
        runner=self.manifest['history']['runner_source_file']
        for name in self.sources:
            data=self.payloads['history/runner.py'] if name==runner else (self.root/name).read_bytes()
            target='sources/'+name;self.payloads[target]=data;snapshots[name]=target
        summary='history/matrix-result.json'
        self.payloads[summary]=canonical(dict(passed=True,cases=[dict(position_index=i,passed=True) for i in range(5)]))+b'\n'
        self.manifest['history'].update(source_snapshots=snapshots,matrix_result_file=summary)
        self.manifest['files']={name:digest(data) for name,data in self.payloads.items()}
        result=self.publish();self.assertEqual(gate.verify_bundle(result['directory']),self.manifest)
        broken=deepcopy(self.manifest);broken['history']['source_snapshots'].pop(runner)
        with self.assertRaises(ValueError):gate.publish_bundle(broken,self.payloads,expected_previous_pointer_sha256=digest(self.receipt.read_bytes()))
        self.assertEqual(gate.qualification(),self.manifest)
        sensor=self.root/gate.SENSOR_SOURCES[0];sensor.write_bytes(sensor.read_bytes()+b'changed')
        with self.assertRaisesRegex(ValueError,'sensor rendering source changed'):gate.qualification()


if __name__=='__main__':unittest.main()
