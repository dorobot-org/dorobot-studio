"""Strict immutable-metadata publication and runtime wire equivalence."""
from dataclasses import replace
import json
from pathlib import Path
import threading
import types
import unittest
import tempfile
from unittest.mock import patch

from assets import ROOT
from metadata_inventory import MetadataInventory,InventorySnapshot,freeze
import publication_encoding as encoding


def snapshot_for(raw=None):
    raw=raw or dict(tasks=[dict(id='t',title='夹爪😀',notes='quote" slash\\ newline\n',nullable=None)],
                   episodes=[dict(id='e',values=[1,2.5,True,None])],jobs=[dict(id='j',progress=dict(step=123))])
    values={key:freeze(raw[key]) for key in encoding.METADATA_KEYS}
    return InventorySnapshot(**values,_encoded_metadata=encoding.encode_metadata_members(values),ready=True)


def live_state(snapshot):
    return dict(sim_time=1.23,tasks=snapshot.tasks,episodes=snapshot.episodes,jobs=snapshot.jobs,
                active=dict(target=[.1,.2,.3],running=False),text='实时\n反馈',nullable=None)


class EncodingTests(unittest.TestCase):
    def setUp(self):
        scratch=ROOT/'tmp/tests/publication-encoding';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)
    def test_round_trip_matches_original_strict_encoder_and_reuses_all_three_members(self):
        snapshot=snapshot_for();state=live_state(snapshot)
        original=encoding.strict_json_bytes
        def guarded(value):
            if any(value is getattr(snapshot,key) for key in encoding.METADATA_KEYS):
                raise AssertionError('Immutable member was re-encoded on publisher')
            return original(value)
        expected=json.loads(original(state))
        with patch.object(encoding,'strict_json_bytes',side_effect=guarded):
            wire=encoding.encode_published_state(state,snapshot)
        self.assertEqual(json.loads(wire),expected)
        self.assertIn('夹爪😀'.encode(),wire)
        self.assertNotIn('_encoded_metadata',json.loads(wire))

    def test_mutated_or_equal_copy_collection_is_encoded_live_without_stale_reuse(self):
        snapshot=snapshot_for();state=live_state(snapshot)
        state['tasks']=[dict(id='new',title='Changed')]
        state['jobs']=tuple(list(snapshot.jobs))
        self.assertIsNot(state['jobs'],snapshot.jobs)
        expected=encoding.strict_json_bytes(state)
        self.assertEqual(json.loads(encoding.encode_published_state(state,snapshot)),json.loads(expected))
        self.assertEqual(json.loads(encoding.encode_published_state(state,snapshot))['tasks'][0]['id'],'new')

    def test_missing_wrong_format_malformed_and_stale_caches_fall_back_safely(self):
        snapshot=snapshot_for()
        alternatives=[replace(snapshot,_encoded_metadata=None),replace(snapshot,_encoded_metadata=object()),
            replace(snapshot,_encoded_metadata=replace(snapshot._encoded_metadata,format='other-format')),
            replace(snapshot,_encoded_metadata=encoding.EncodedMetadata(members=())),
            replace(snapshot,tasks=freeze([dict(id='new')]))]
        for value in alternatives:
            with self.subTest(cache=value._encoded_metadata):
                state=live_state(value)
                self.assertEqual(json.loads(encoding.encode_published_state(state,value)),json.loads(encoding.strict_json_bytes(state)))
        self.assertEqual(json.loads(encoding.encode_published_state({1:'integer key',None:'null key'},snapshot)),
                         json.loads(encoding.strict_json_bytes({1:'integer key',None:'null key'})))

    def test_live_nan_and_bad_values_still_raise_under_a_valid_cache(self):
        snapshot=snapshot_for()
        for bad in (float('nan'),float('inf'),float('-inf'),object()):
            state=live_state(snapshot);state['live_bad']=bad
            with self.subTest(bad=bad),self.assertRaises((ValueError,TypeError)):
                encoding.encode_published_state(state,snapshot)

    def test_successful_read_with_nonfinite_metadata_retains_previous_raw_and_encoded(self):
        invalid=threading.Event()
        def reader(_):
            return dict(tasks=[dict(id='bad' if invalid.is_set() else 'good')],episodes=[],
                        jobs=[dict(loss=float('nan'))] if invalid.is_set() else [])
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(inventory.wait_ready(1));before=inventory.get_snapshot()
            invalid.set();generation=inventory.request_refresh()
            with inventory._condition:
                self.assertTrue(inventory._condition.wait_for(lambda:inventory._snapshot.error is not None,1))
            failed=inventory.get_snapshot()
            self.assertIs(failed.tasks,before.tasks);self.assertIs(failed.episodes,before.episodes)
            self.assertIs(failed.jobs,before.jobs);self.assertIs(failed._encoded_metadata,before._encoded_metadata)
            self.assertEqual(failed.generation,before.generation);self.assertIn('ValueError',failed.error)
            self.assertEqual(json.loads(encoding.encode_published_state(live_state(failed),failed))['tasks'][0]['id'],'good')
            with patch('builtins.open',side_effect=AssertionError('get_snapshot cannot read disk')):
                self.assertIs(inventory.get_snapshot(),failed)
            invalid.clear();inventory.request_refresh();self.assertTrue(inventory.wait_ready(1,generation=generation))
            self.assertIsNone(inventory.get_snapshot().error)
        finally:self.assertTrue(inventory.close())


class RuntimePublicationTests(unittest.TestCase):
    def test_published_module_inventory_never_reads_registry_on_control_thread(self):
        runtime,snapshot=self.make_runtime()
        from dataclasses import replace
        snapshot=replace(snapshot,modules=freeze([dict(id='cached',enabled=True)]))
        runtime.inventory.get_snapshot=lambda:snapshot
        runtime.modules.registry.list=lambda:(_ for _ in ()).throw(AssertionError('Registry I/O on control thread'))
        with patch('native_actions.catalogue',return_value=[]):runtime.publish()
        self.assertEqual(runtime.snapshot['modules'][0]['id'],'cached')

    def make_runtime(self):
        from runtime import Runtime
        owner=types.SimpleNamespace(state=lambda:dict(sim_time=1.23,observation=[0.]*16,joint_positions=[0.]*33))
        runtime=Runtime.__new__(Runtime)
        runtime.modules=types.SimpleNamespace(view=None,registry=types.SimpleNamespace(list=lambda:[]),state=lambda:dict(phase='idle'),operation=None)
        runtime.observer=None;runtime.sim=owner;runtime.identity=dict(instance='test-only')
        snapshot=snapshot_for();runtime.inventory=types.SimpleNamespace(get_snapshot=lambda:snapshot)
        runtime.store=types.SimpleNamespace(active=None);runtime.running=False;runtime.collection=False
        runtime.task_id='t';runtime.agent=None;runtime.lease=None;runtime.policy=None;runtime.replay=None
        runtime.error=None;runtime.native_result=None;runtime.lock=threading.Lock()
        runtime.overview_state=lambda:dict(view='overview');runtime.overview_bounds=lambda state:dict(min=[0,0,0],max=[1,1,1])
        return runtime,snapshot

    def test_runtime_publish_preserves_object_state_and_equivalent_api_wire(self):
        runtime,snapshot=self.make_runtime()
        with patch('native_actions.catalogue',return_value=[dict(id='pause',available=True)]):runtime.publish()
        self.assertIs(runtime.snapshot['tasks'],snapshot.tasks)
        self.assertIs(runtime.snapshot['episodes'],snapshot.episodes);self.assertIs(runtime.snapshot['jobs'],snapshot.jobs)
        self.assertEqual(json.loads(runtime.snapshot_wire),json.loads(encoding.strict_json_bytes(runtime.snapshot)))
        self.assertNotIn('_encoded_metadata',runtime.snapshot)
        before=runtime.snapshot_wire
        runtime.sim.state=lambda:dict(sim_time=float('nan'))
        with patch('native_actions.catalogue',return_value=[]),self.assertRaises(ValueError):runtime.publish()
        self.assertIs(runtime.snapshot_wire,before,'Failed live encoding must not replace the last valid public snapshot')


if __name__=='__main__':unittest.main()
