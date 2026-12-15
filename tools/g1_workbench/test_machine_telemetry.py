"""Finite telemetry checks using isolated fixtures; no model or service starts."""
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from machine_telemetry import MachineTelemetry, NativeMetrics, NvidiaMetrics, machine_telemetry, unavailable


class Provider:
    def __init__(self, value=None, error=None):self.value=value;self.error=error
    def sample(self):
        if self.error:raise self.error
        return self.value


class TelemetryTests(unittest.TestCase):
    def setUp(self):
        root=Path(__file__).resolve().parents[2]/'tmp/g1-workbench/tests/machine-telemetry'
        root.mkdir(parents=True,exist_ok=True)
        self.temporary=tempfile.TemporaryDirectory(dir=root);self.addCleanup(self.temporary.cleanup)
        self.output=Path(self.temporary.name)

    def sampler(self, **options):
        return MachineTelemetry(dict(output=str(self.output),kind='vla_train',id='test-job'),native=Provider(dict(cpu=unavailable('unsupported'))),gpu=Provider(unavailable('No GPU')),**options)

    def records(self, sampler):return [json.loads(line) for line in sampler.path.read_text(encoding='utf-8').splitlines()]

    def test_progress_checkpoint_and_flushed_record_survive_before_exit(self):
        (self.output/'progress.json').write_text(json.dumps(dict(step=4,lifetime_step=104,phase='training',epoch=1)),encoding='utf-8')
        checkpoint=dict(directory=str(self.output/'policy'),training_step=104)
        (self.output/'checkpoint.json').write_text(json.dumps(checkpoint),encoding='utf-8')
        sampler=self.sampler();sampler.path.parent.mkdir()
        with sampler.path.open('x',encoding='utf-8') as stream:
            sampler.stream=stream
            with patch('machine_telemetry.os.fsync') as sync:record=sampler.sample_once();sync.assert_called_once()
            disk=self.records(sampler)[0]
            self.assertEqual(disk['progress']['value']['lifetime_step'],104)
            self.assertEqual(disk['checkpoint']['value'],checkpoint)
            self.assertEqual(disk['job_id'],'test-job')
            self.assertIsNone(disk['system']['cpu']['value'])
            self.assertEqual(record['schema'],'dorobot.machine-telemetry.v1')

    def test_provider_and_partial_json_errors_do_not_abort_sampling(self):
        sampler=self.sampler();sampler.native=Provider(error=OSError('denied'))
        (self.output/'progress.json').write_text('{',encoding='utf-8')
        sampler.path.parent.mkdir()
        with sampler.path.open('x',encoding='utf-8') as stream:
            sampler.stream=stream;record=sampler.sample_once()
        self.assertIsNone(record['system']['value']);self.assertIn('denied',record['system']['reason'])
        self.assertIsNone(record['progress']['value']);self.assertIn('JSONDecodeError',record['progress']['reason'])

    def test_context_joins_and_keeps_training_exception(self):
        sampler=self.sampler()
        with self.assertRaisesRegex(RuntimeError,'training failed'):
            with sampler:
                deadline=time.monotonic()+2
                while not sampler.path.exists() and time.monotonic()<deadline:time.sleep(.01)
                raise RuntimeError('training failed')
        self.assertFalse(sampler.thread.is_alive())
        self.assertEqual(self.records(sampler)[-1]['event'],'session_end')

    def test_join_is_bounded_if_provider_is_hung(self):
        release=threading.Event();entered=threading.Event()
        class Hung:
            def sample(self):entered.set();release.wait(6);return unavailable('fixture')
        sampler=self.sampler();sampler.native=Hung()
        try:
            sampler.__enter__();self.assertTrue(entered.wait(1))
            start=time.monotonic();sampler.__exit__(None,None,None)
            self.assertLess(time.monotonic()-start,3.5)
        finally:
            release.set();sampler.thread.join(2)

    def test_write_failure_only_reports_telemetry_error(self):
        with patch.object(Path,'mkdir',side_effect=OSError('read only')):
            with self.sampler() as sampler:pass
        self.assertIn('read only',sampler.errors[0])

    def test_byte_limit_stops_this_session_without_touching_old_files(self):
        old=self.output/'retained.jsonl';old.write_text('prior evidence',encoding='utf-8')
        sampler=self.sampler();sampler.max_bytes=4096;sampler.native=Provider('x'*5000)
        with sampler:
            sampler.thread.join(2)
        self.assertFalse(sampler.thread.is_alive())
        self.assertEqual(self.records(sampler)[-1]['event'],'session_limit')
        self.assertEqual(old.read_text(encoding='utf-8'),'prior evidence')

    def test_missing_declared_provider_has_no_fake_values(self):
        with patch.dict('sys.modules',{'psutil':None}):
            record=NativeMetrics(1).sample()
        self.assertTrue(all(item['value'] is None and item['reason'] for item in record.values()))

    def test_darwin_uses_cross_platform_counters_despite_missing_sensors(self):
        import psutil
        with patch('machine_telemetry.sys.platform','darwin'), patch.object(psutil,'sensors_temperatures',None,create=True), patch.object(psutil,'sensors_fans',None,create=True):
            record=NativeMetrics(__import__('os').getpid()).sample()
        self.assertGreater(record['memory']['total_bytes'],0)
        self.assertGreater(record['process_tree']['rss']['value'],0)
        self.assertIsNone(record['temperature']['value'])
        self.assertIsNone(record['fans']['value'])

    def test_nvidia_na_fan_and_timeout_are_explicit(self):
        gpu=NvidiaMetrics();gpu.executable='fixture-nvidia-smi'
        class Result:stdout='0, Laptop, 621.01, 0, 0, 123, 24000, 23877, 35, 10, [N/A]\n'
        with patch('machine_telemetry.subprocess.run',return_value=Result()) as run:
            record=gpu.sample()[0]
        self.assertEqual(record['utilization']['value'],0)
        self.assertIsNone(record['fan']['value']);self.assertIn('[N/A]',record['fan']['reason'])
        self.assertEqual(run.call_args.kwargs['timeout'],2)
        with patch('machine_telemetry.subprocess.run',side_effect=TimeoutError('query timeout')):
            sampler=self.sampler();sampler.gpu=gpu;sampler.path.parent.mkdir()
            with sampler.path.open('x',encoding='utf-8') as stream:
                sampler.stream=stream;self.assertIn('query timeout',sampler.sample_once()['gpus']['reason'])

    def test_invalid_config_is_best_effort(self):
        with machine_telemetry(dict(output=str(self.output),machine_telemetry_interval_seconds='invalid')):pass


if __name__=='__main__':unittest.main()
