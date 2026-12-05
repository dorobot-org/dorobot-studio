"""CPU browse scopes against real immutable release schemas; no simulator."""
import copy
import hashlib
from pathlib import Path
import threading
import unittest
from unittest.mock import Mock,patch

from data_releases import DataWorkspace
from studio_runtime import Owner,ref_key
import test_data_releases as release_fixtures


class DatasetBrowseScope(unittest.TestCase):
    def setUp(self):
        self.fixture=release_fixtures.DatasetReleases(methodName='runTest');self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.root=self.fixture.store.root
        self.selected=self.fixture.episodes[1]['id']
        self.fixture.build(episode_ids=[self.selected])
        self.owner=Owner.__new__(Owner);self.owner.cancel=threading.Event();self.owner.emit=Mock()

    def context(self,reference_id='first',**parameters):
        reference=dict(id=reference_id,version=1)
        dataset=dict(meta=dict(reference=reference),path=str(self.root),task=dict(id='reach',version=1))
        return dict(request=dict(operation='validate_dataset',dataset=reference,parameters=parameters),
                    resources=dict(datasets={ref_key(reference):dataset}))

    def snapshot(self):
        return {p.relative_to(self.root).as_posix():hashlib.sha256(p.read_bytes()).hexdigest()
                for p in self.root.rglob('*') if p.is_file()}

    def test_published_record_browses_only_frozen_member_with_frozen_review(self):
        release=self.fixture.workspace.release('first')
        self.fixture.workspace.review_episode(self.selected,dict(decision='rejected'))
        before=self.snapshot()
        success,result,_=self.owner.dataset_operation(self.context())
        self.assertTrue(success);self.assertEqual(result['release_id'],'first')
        self.assertEqual([entry['id'] for entry in result['episodes']],[self.selected])
        self.assertEqual(set(result['episode_sha256']),{self.selected})
        self.assertEqual(result['episodes'][0]['review'],release['episodes'][self.selected]['review'])
        self.assertEqual(result['episodes'][0]['frames'],release['episodes'][self.selected]['header']['frames'])
        self.assertEqual(result['episodes'][0]['review']['decision'],'accepted')
        self.assertEqual(result['episodes'][0]['path'],str(self.root/'episodes'/self.selected))
        self.assertEqual(before,self.snapshot());self.owner.emit.assert_not_called()

    def test_raw_capture_browses_all_even_when_exactly_one_release_exists(self):
        before=self.snapshot()
        success,result,_=self.owner.dataset_operation(self.context('raw-capture-job'))
        self.assertTrue(success);self.assertIsNone(result['release_id'])
        expected={episode['id'] for episode in self.fixture.episodes}
        self.assertEqual({entry['id'] for entry in result['episodes']},expected)
        self.assertEqual(set(result['episode_sha256']),expected)
        self.assertEqual(before,self.snapshot())

    def test_explicit_release_from_raw_record_still_uses_only_published_ids(self):
        success,result,_=self.owner.dataset_operation(self.context('raw-capture-job',release_id='first'))
        self.assertTrue(success);self.assertEqual(result['release_id'],'first')
        self.assertEqual([entry['id'] for entry in result['episodes']],[self.selected])

    def test_missing_released_raw_header_fails_explicitly_instead_of_omitting_id(self):
        # Remove only an episode header created by this isolated CPU fixture.
        header=self.root/'episodes'/self.selected/'episode.json';header.unlink()
        before=self.snapshot()
        with self.assertRaisesRegex(ValueError,'Published dataset episodes missing from raw captures: '+self.selected):
            self.owner.dataset_operation(self.context())
        self.assertEqual(before,self.snapshot());self.owner.emit.assert_not_called()

    def test_missing_validation_id_is_not_silently_filtered_out(self):
        report=self.fixture.workspace.validate_release('first')
        report['episode_sha256'].pop(self.selected)
        with patch.object(DataWorkspace,'validate_release',return_value=copy.deepcopy(report)):
            with self.assertRaisesRegex(ValueError,'validation evidence; missing: '+self.selected):
                self.owner.dataset_operation(self.context())
        self.owner.emit.assert_not_called()

    def test_payload_validation_failure_is_preserved_and_scope_does_not_expand(self):
        (self.root/'episodes'/self.selected/'000001-head.png').write_bytes(b'isolated corrupt payload')
        before=self.snapshot()
        success,result,_=self.owner.dataset_operation(self.context())
        self.assertFalse(success);self.assertFalse(result['valid']);self.assertTrue(result['errors'])
        self.assertEqual([entry['id'] for entry in result['episodes']],[self.selected])
        self.assertEqual(before,self.snapshot())


if __name__=='__main__':unittest.main()
