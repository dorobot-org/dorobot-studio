"""Bounded background metadata publication must never wait on the physics owner."""
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from assets import ROOT
from metadata_inventory import MetadataInventory,read_metadata,PERMISSION_MAX_ATTEMPTS,PERMISSION_RETRY_SECONDS
from jobs import Jobs,read_job_history


class Inventory(unittest.TestCase):
    def test_row_denials_are_cached_until_explicit_retry_and_keep_only_read_only_history(self):
        from metadata_inventory import CatalogueReads
        scan=CatalogueReads();calls=[];denied=set()
        def read(key):
            calls.append(key)
            if key in denied:
                err=PermissionError(13,'Fixture denied','fixture/'+key)
                if key=='known':err.winerror=5
                raise err
            return [{'id':key,'status':'available','enabled':True}]
        def refresh(retry=False):
            scan.begin(retry_denied=retry)
            return [scan.rows('models',key,lambda:read(key),identifier=key,fallback={'id':key})[0] for key in ('good','known','never')]
        denied.add('never');refresh()
        denied.add('known')
        for _ in range(3):
            good,old,new=refresh();self.assertTrue(good['enabled']);self.assertTrue(old['stale'])
            self.assertFalse(old['enabled']);self.assertFalse(new['stale']);self.assertFalse(new['compatible'])
            self.assertEqual([i['code'] for i in scan.issues],['access_denied','access_denied'])
        self.assertEqual((calls.count('known'),calls.count('never')),(2,1))
        denied.clear();self.assertTrue(all(v['enabled'] for v in refresh(True)))
        self.assertEqual((calls.count('known'),calls.count('never')),(3,2))

    def test_share_and_lock_violations_retry_only_the_affected_row(self):
        from metadata_inventory import CatalogueReads
        for code in (32,33):
            scan=CatalogueReads();calls=[]
            def read():
                calls.append(1)
                if len(calls)==1:
                    error=PermissionError('test share violation');error.winerror=code;raise error
                return [{'id':'fixed'}]
            self.assertEqual(scan.rows('models','fixture/a',read),[{'id':'fixed'}]);self.assertEqual(len(calls),2)

    def test_rl_and_showcase_skip_manipulation_data_and_bad_legacy_job_leaves_local_ready(self):
        from metadata_inventory import CatalogueReads
        from business_workspaces import read_workspace_metadata
        from unittest.mock import Mock
        import data_releases
        for base in (self.root,self.root/'old'):
            folder=base/'jobs'/'item';folder.mkdir(parents=True);(folder/'job.json').write_text(json.dumps({'id':'item','kind':'locomotion_test','status':'completed'}))
        (self.root/'old'/'jobs'/'bad').mkdir()
        (self.root/'old'/'jobs'/'bad'/'job.json').write_text('{invalid')
        scan=CatalogueReads()
        with patch.object(data_releases.DataWorkspace,'metadata_snapshot',side_effect=AssertionError('irrelevant release read')),patch('robot_profiles.catalogue',side_effect=AssertionError('irrelevant robot read')),patch('workflow_resources.binding',return_value=Mock(promotion=lambda:{'available':True})):
            value=read_workspace_metadata(self.root,'rl',self.root/'old',scan=scan)
            self.assertEqual([j['id'] for j in value['jobs']],['item']);self.assertEqual(value['issues'][0]['resource_id'],'bad')
            with patch('metadata_inventory.os.scandir',side_effect=AssertionError('showcase scanned data')):
                self.assertEqual(read_workspace_metadata(self.root,'showcase',scan=CatalogueReads())['jobs'],[])

    def test_bad_dataset_and_episode_do_not_replace_healthy_tasks_or_enable_durable_release(self):
        from metadata_inventory import CatalogueReads
        from data_releases import DataWorkspace
        from business_workspaces import read_workspace_metadata
        path=self.root/'datasets';path.mkdir();(path/'broken.json').write_text('{}')
        (self.root/'tasks'/'good.json').write_text('{"id":"good","title":"readable"}')
        ep=self.root/'episodes'/'bad';ep.mkdir();(ep/'episode.json').write_text('{"id":"bad"}')
        scan=CatalogueReads()
        with patch('robot_profiles.catalogue',return_value=[]):
            value=read_workspace_metadata(self.root,'manipulation',scan=scan)
        self.assertEqual(value['tasks'][0]['id'],'good')
        self.assertEqual(value['episodes'][0]['status'],'unavailable');self.assertEqual(value['workflow']['datasets'][0]['status'],'unavailable')
        with self.assertRaises(ValueError):DataWorkspace(self.root).release('broken')
        with patch('data_releases._review_entries',side_effect=PermissionError('review denied')):
            with self.assertRaisesRegex(PermissionError,'review denied'):
                DataWorkspace(self.root).freeze_release_request({'task_id':'good'})

    def test_unreadable_registry_entry_is_not_reopened_by_model_listing_or_executed_from_cached_metadata(self):
        from task_packages import ModuleRegistry
        from workflow_resources import registered_models
        from metadata_inventory import CatalogueReads
        reg=ModuleRegistry(self.root/'modules')
        folder=reg.root/'denied';folder.mkdir()
        scan=CatalogueReads()
        with patch.object(reg,'_entry',side_effect=PermissionError(13,'Fixture denied',str(folder/'manifest.json'))) as entry,patch('workflow_resources._registered_model',side_effect=AssertionError('duplicate read')):
            for _ in range(3):
                scan.begin();self.assertFalse(reg.list(scan)[0]['enabled']);self.assertEqual(registered_models(self.root,scan)[0]['status'],'unavailable')
            self.assertEqual(entry.call_count,1)
            with self.assertRaises(PermissionError):reg.resolve('denied')
            self.assertEqual(entry.call_count,2)
            scan.begin(published=(folder,));reg.list(scan);self.assertEqual(entry.call_count,3)

    def test_unreconciled_job_and_batch_do_not_hide_valid_rows_or_dispatch_work(self):
        from batch_jobs import BatchQueue
        for name in ('good','bad'):
            job=self.root/'jobs'/name;job.mkdir();(job/'job.json').write_text(json.dumps({'id':name,'status':'completed'}) if name=='good' else '{')
            batch=self.root/'batches'/name;batch.mkdir(parents=True)
            (batch/'batch.json').write_text(json.dumps({'id':name,'schema':'dorobot.experiment-batch.v1','status':'draft','entries':[]}) if name=='good' else '{')
        jobs=Jobs(self.root/'jobs');queue=BatchQueue(self.root/'batches',jobs,self.root)
        from metadata_inventory import CatalogueReads
        rows=read_job_history(self.root/'jobs',scan=CatalogueReads());self.assertEqual({r['id']:r['status'] for r in rows},{'good':'completed','bad':'unavailable'})
        self.assertEqual({r['id']:r['status'] for r in queue.snapshot()['batches']},{'good':'draft','bad':'unavailable'})
        with self.assertRaisesRegex(ValueError,'reconciled'):jobs.start('locomotion_test',{},self.root)
        with self.assertRaisesRegex(ValueError,'reconciled'):queue.command('good','start')
        self.assertIsNone(jobs.process)

    def test_rl_scene_catalog_never_opens_other_scopes_and_denied_workstation_stays_visible(self):
        from scene_runtime import Scenes
        from types import SimpleNamespace
        from environment_catalog import load_environment
        from metadata_inventory import CatalogueReads
        from workcell_catalog import catalogue,resolve
        calls=[]
        def environment(identifier):
            calls.append(identifier);self.assertEqual(identifier,'flat');return load_environment(identifier)
        with patch('environment_catalog.load_environment',environment),patch('scene_runtime.load_environment',environment):
            scenes=Scenes(SimpleNamespace(root=self.root,workspace='rl'))
            self.assertEqual([r['id'] for r in scenes.catalog],['flat'])
            (self.root/'scene-preference.json').write_text('{"id":"workcell-screw"}')
            with self.assertRaisesRegex(ValueError,'another root'):Scenes(SimpleNamespace(root=self.root,workspace='rl'))
        self.assertEqual(set(calls),{'flat'})
        attempts=[];scan=CatalogueReads()
        def station(identifier):
            if identifier=='screw':
                attempts.append(identifier);raise PermissionError(13,'Fixture denied','fixture/screw.json')
            return resolve(identifier)
        with patch('workcell_catalog.resolve',station):
            for _ in range(2):
                scan.begin();rows=catalogue(scan)
                self.assertEqual(len(rows),4);bad=next(r for r in rows if r['id']=='screw')
                self.assertFalse(bad['available']);self.assertEqual(bad['issue']['code'],'access_denied')
        self.assertEqual(attempts,['screw'])

    def test_workflow_guidance_displays_partial_issue_without_superseding_a_real_operation_error(self):
        from workflow_runtime import Workflows
        from types import SimpleNamespace
        work=Workflows.__new__(Workflows)
        issue={'collection':'registered_models','resource_id':'unknown','message':'fixture/manifest.json: access denied'}
        work.runtime=SimpleNamespace(workspace='rl',sim=SimpleNamespace(environment_contract=None),
            inventory=SimpleNamespace(get_snapshot=lambda:SimpleNamespace(issues=[issue],error=None)))
        work.resources=lambda:{}
        work.batches=SimpleNamespace(snapshot=lambda:dict(batches=[],active_batch_id=None,worker_limit=1))
        work.browser=SimpleNamespace(state=lambda:None);work.current_operation=lambda:None
        work.selected_model=None;work.pending_model=None;work.error=None
        value=work.snapshot([],[])
        self.assertIn(issue['message'],value['error']);self.assertEqual(value['resource_issues'],[issue])
        self.assertTrue(value['templates'])
        work.current_operation=lambda:{'phase':'failed','error':'operation failed'}
        value=work.snapshot([],[]);self.assertIsNone(value['error']);self.assertEqual(value['operation']['error'],'operation failed')

    def episode_fixture(self):
        folder=self.root/'episodes'/'fixture';folder.mkdir()
        path=folder/'episode.json'
        path.write_text(json.dumps(dict(id='fixture',task={'id':'task'},status='saved',nested={'items':[1,2]})))
        return path

    def episode_metadata(self,scan):
        with patch('metadata_inventory.read_job_history',return_value=[]),patch('workflow_resources.read_resources',return_value={}):
            return read_metadata(self.root,role='manipulation',scan=scan)

    def test_episode_history_reuses_only_isolated_copies_and_publication_stays_immutable(self):
        from metadata_inventory import CatalogueReads,freeze
        path=self.episode_fixture();scan=CatalogueReads()
        raw=self.episode_metadata(scan)
        file_row=scan.previous['episodes',str(path)][0]
        collection_row=scan.previous['episodes',str(path.parent.parent)][0]
        self.assertIs(file_row,collection_row)
        self.assertIsNot(raw['episodes'][0],file_row)
        frozen=freeze(raw['episodes'])
        raw['episodes'][0]['nested']['items'].append(3)
        self.assertEqual(file_row['nested']['items'],[1,2])
        self.assertEqual(frozen[0]['nested']['items'],(1,2))
        with self.assertRaises(TypeError):frozen[0]['nested']['changed']=True
        self.assertEqual(json.loads(json.dumps(frozen))[0]['nested']['items'],[1,2])

    def test_episode_file_and_directory_stale_fallbacks_cannot_mutate_retained_history(self):
        from metadata_inventory import CatalogueReads
        path=self.episode_fixture();scan=CatalogueReads();self.episode_metadata(scan)
        path.write_text('{invalid')
        stale=self.episode_metadata(scan)['episodes'][0]
        self.assertEqual(stale['status'],'unavailable');self.assertTrue(stale['stale'])
        self.assertFalse(stale['available']);self.assertIn('reason',stale)
        stale['nested']['items'].append(99)
        self.assertEqual(scan.previous['episodes',str(path)][0]['nested']['items'],[1,2])
        self.assertEqual(scan.previous['episodes',str(path.parent.parent)][0]['nested']['items'],[1,2])
        children=scan.children
        def denied(directory,**kwargs):
            if directory==path.parent.parent:raise PermissionError(13,'fixture directory denied',str(directory))
            return children(directory,**kwargs)
        with patch.object(scan,'children',side_effect=denied):
            collection_stale=self.episode_metadata(scan)['episodes'][0]
        self.assertTrue(collection_stale['stale']);self.assertFalse(collection_stale['enabled'])
        collection_stale['nested']['items'].append(88)
        self.assertEqual(scan.previous['episodes',str(path.parent.parent)][0]['nested']['items'],[1,2])
        self.assertEqual(scan.previous['episodes',str(path)][0]['nested']['items'],[1,2])
        scan.begin(retry_denied=True);path.unlink()
        self.assertEqual(self.episode_metadata(scan)['episodes'],[])
        self.assertNotIn(('episodes',str(path)),scan.previous)

    def test_episode_memo_is_cleared_after_each_read_and_on_unhandled_reader_errors(self):
        from metadata_inventory import CatalogueReads
        path=self.episode_fixture();scan=CatalogueReads();collection=scan.collection;memos=[]
        def tracked(section,directory,read,**kwargs):
            if section=='episodes':memos.append(kwargs['_history_memo'])
            else:self.assertNotIn('_history_memo',kwargs)
            return collection(section,directory,read,**kwargs)
        with patch.object(scan,'collection',side_effect=tracked):
            self.episode_metadata(scan)
            self.assertEqual(memos[-1],{})
            changed=json.loads(path.read_text());changed['nested']['items']=[7]
            path.write_text(json.dumps(changed))
            self.assertEqual(self.episode_metadata(scan)['episodes'][0]['nested']['items'],[7])
            self.assertIsNot(memos[0],memos[1]);self.assertEqual(memos[1],{})
            (path.parent.parent/'z-interrupted').mkdir()
            read_text=Path.read_text
            def interrupted(current,*args,**kwargs):
                if current.parent.name=='z-interrupted':
                    self.assertTrue(memos[-1]);raise RuntimeError('fixture interrupted')
                return read_text(current,*args,**kwargs)
            with patch.object(Path,'read_text',interrupted),self.assertRaisesRegex(RuntimeError,'fixture interrupted'):
                self.episode_metadata(scan)
            self.assertEqual(memos[-1],{})
        self.assertEqual(scan.previous['episodes',str(path)][0]['nested']['items'],[7])

    def setUp(self):
        scratch=ROOT/'tmp/g1-workbench/metadata-inventory-tests';scratch.mkdir(parents=True,exist_ok=True)
        temporary=tempfile.TemporaryDirectory(dir=scratch);self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)
        for name in ('tasks','episodes','jobs'):(self.root/name).mkdir()

    def snapshot(self,name='original'):
        return dict(tasks=[dict(id=name,nested={'items':[1,2]})],episodes=[],jobs=[])

    def test_blocking_io_does_not_block_get_and_many_refreshes_coalesce(self):
        first=threading.Event();second=threading.Event();release_first=threading.Event();release_second=threading.Event();calls=[]
        def reader(root):
            calls.append(root)
            if len(calls)==1:first.set();release_first.wait(5)
            else:second.set();release_second.wait(5)
            return self.snapshot(str(len(calls)))
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(first.wait(1));received=threading.Event();result=[]
            def get():result.append(inventory.get_snapshot());received.set()
            owner=threading.Thread(target=get);owner.start()
            self.assertTrue(received.wait(1),'a live owner cannot wait for metadata filesystem I/O')
            owner.join();self.assertFalse(result[0].ready);self.assertFalse(release_first.is_set())
            generations=[inventory.request_refresh() for _ in range(50)]
            release_first.set();self.assertTrue(second.wait(1));self.assertEqual(len(calls),2)
            self.assertEqual(inventory.get_snapshot().generation,1)
            self.assertFalse(inventory.wait_ready(.01,generation=generations[-1]))
            release_second.set();self.assertTrue(inventory.wait_ready(1,generation=generations[-1]))
            self.assertEqual(inventory.get_snapshot().generation,generations[-1])
            self.assertTrue(inventory.close());self.assertEqual(len(calls),2)
        finally:release_first.set();release_second.set();inventory.close()

    def test_snapshots_are_deeply_immutable_and_json_serializable(self):
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=lambda _:self.snapshot())
        try:
            self.assertTrue(inventory.wait_ready(1));snapshot=inventory.get_snapshot()
            self.assertIs(snapshot,inventory.get_snapshot())
            self.assertEqual(json.loads(json.dumps(snapshot.tasks))[0]['nested']['items'],[1,2])
            with self.assertRaises(TypeError):snapshot.tasks[0]['id']='changed'
            with self.assertRaises(TypeError):snapshot.tasks[0]['nested'].update(items=[])
            with self.assertRaises(TypeError):snapshot.tasks[0]['nested']['items'][0]=9
        finally:self.assertTrue(inventory.close())

    def test_errors_are_visible_and_preserve_last_valid_history(self):
        fail=threading.Event();failed=threading.Event()
        def reader(_):
            if fail.is_set():failed.set();raise OSError('history cannot be read')
            return self.snapshot()
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(inventory.wait_ready(1));original=inventory.get_snapshot()
            fail.set();generation=inventory.request_refresh();self.assertTrue(failed.wait(1))
            self.assertFalse(inventory.wait_ready(.02,generation=generation))
            current=inventory.get_snapshot()
            self.assertEqual(current.tasks,original.tasks);self.assertTrue(current.ready)
            self.assertIn('history cannot be read',current.error);self.assertEqual(current.generation,original.generation)
            fail.clear();generation=inventory.request_refresh()
            self.assertTrue(inventory.wait_ready(1,generation=generation));self.assertIsNone(inventory.get_snapshot().error)
        finally:inventory.close()

    def test_close_is_bounded_when_reader_is_blocked_and_does_not_publish_late(self):
        entered=threading.Event();release=threading.Event()
        def reader(_):entered.set();release.wait(5);return self.snapshot()
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(entered.wait(1));before=inventory.get_snapshot()
            self.assertFalse(inventory.close(.01));self.assertIsNone(inventory.request_refresh())
            self.assertFalse(inventory.wait_ready(.01));self.assertIs(before,inventory.get_snapshot())
            release.set();self.assertTrue(inventory.close(1));self.assertIs(before,inventory.get_snapshot())
        finally:release.set();inventory.close()

    def test_one_permission_race_recovers_without_publishing_an_error(self):
        transient=threading.Event();failed=threading.Event();calls=[];owner=threading.get_ident()
        def reader(_):
            calls.append(threading.get_ident())
            if transient.is_set() and not failed.is_set():
                failed.set()
                conflict=PermissionError('episode.json temporarily being replaced');conflict.winerror=32
                raise conflict
            return self.snapshot('new' if transient.is_set() else 'original')
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(inventory.wait_ready(1));before=inventory.get_snapshot()
            transient.set();generation=inventory.request_refresh();self.assertTrue(failed.wait(1))
            self.assertIsNone(inventory.get_snapshot().error)
            self.assertTrue(inventory.wait_ready(1,generation=generation));after=inventory.get_snapshot()
            self.assertEqual(after.tasks[0]['id'],'new');self.assertIsNone(after.error)
            self.assertEqual(after.revision,before.revision+1);self.assertEqual(len(calls),3)
            self.assertTrue(all(tid!=owner for tid in calls))
        finally:inventory.close()

    def test_persistent_permission_error_has_a_short_budget_and_retains_old_snapshot(self):
        blocked=threading.Event();calls=[]
        def reader(_):
            calls.append(time.monotonic())
            if blocked.is_set():raise PermissionError('access remains denied')
            return self.snapshot()
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            self.assertTrue(inventory.wait_ready(1));before=inventory.get_snapshot();calls.clear()
            blocked.set();started=time.monotonic();generation=inventory.request_refresh()
            with inventory._condition:
                self.assertTrue(inventory._condition.wait_for(lambda:inventory._snapshot.error is not None,1))
            elapsed=time.monotonic()-started;after=inventory.get_snapshot()
            self.assertEqual(len(calls),1)
            self.assertLess(PERMISSION_RETRY_SECONDS,.3)
            self.assertLess(elapsed,.5,'finite thread scheduling margin; production retry deadline is 200 ms')
            self.assertEqual(after.tasks,before.tasks);self.assertEqual(after.generation,before.generation)
            self.assertEqual(after.updated_at,before.updated_at);self.assertIn('PermissionError',after.error)
            self.assertFalse(inventory.wait_ready(.01,generation=generation))
            self.assertFalse(inventory.wait_ready(.02,generation=inventory.request_refresh()))
            self.assertEqual(len(calls),1)
            blocked.clear();self.assertTrue(inventory.wait_ready(1,generation=inventory.request_refresh(retry_denied=True)))
        finally:inventory.close()

    def test_json_error_does_not_enter_permission_retry(self):
        calls=[]
        def reader(_):
            calls.append(1);raise json.JSONDecodeError('malformed durable metadata','bad',0)
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        try:
            with inventory._condition:
                self.assertTrue(inventory._condition.wait_for(lambda:inventory._snapshot.error is not None,1))
            self.assertEqual(len(calls),1);self.assertIn('JSONDecodeError',inventory.get_snapshot().error)
        finally:inventory.close()

    def test_slow_permission_failure_consumes_budget_without_an_extra_read(self):
        inventory=MetadataInventory.__new__(MetadataInventory)
        inventory._condition=threading.Condition();inventory._closed=False
        calls=[]
        def reader(_):calls.append(1);raise PermissionError('read exceeded its retry grace')
        inventory._reader=reader;inventory.root=self.root
        with patch('metadata_inventory.time.monotonic',side_effect=[0.,PERMISSION_RETRY_SECONDS+.001]):
            with self.assertRaises(PermissionError):inventory._read_with_permission_retry()
        self.assertEqual(len(calls),1)

    def test_close_interrupts_permission_backoff(self):
        entered=threading.Event();calls=[]
        def reader(_):
            calls.append(1);entered.set()
            conflict=PermissionError('short lock');conflict.winerror=33;raise conflict
        inventory=MetadataInventory(self.root,refresh_interval=3600,reader=reader)
        self.assertTrue(entered.wait(1));self.assertTrue(inventory.close(.1))
        self.assertEqual(len(calls),1);self.assertIsNone(inventory.get_snapshot().error)

    def test_real_reader_is_read_only_and_does_not_interrupt_running_jobs(self):
        (self.root/'tasks/old.json').write_text(json.dumps(dict(id='old',title='old',instruction='left task')))
        (self.root/'episodes/e').mkdir();(self.root/'episodes/e/episode.json').write_text(json.dumps(dict(id='e',task={'id':'old'},status='saved')))
        (self.root/'jobs/job').mkdir();(self.root/'jobs/job/job.json').write_text(json.dumps(dict(id='job',status='running')))
        (self.root/'jobs/job/progress.json').write_text(json.dumps(dict(step=5,total=10)))
        before={str(p.relative_to(self.root)):(p.read_bytes(),p.stat().st_mtime_ns) for p in self.root.rglob('*') if p.is_file()}
        # Installed native PPO qualification is unrelated to this fixture's
        # real task/episode/job readers and can run external source scans.
        with patch('dataset.Store.__init__',side_effect=AssertionError('read worker cannot create data directories')),patch(
                'native_ppo_profiles.Binding.promotion',return_value=dict(status='fixture',available=False,reason='Not evaluated in this metadata reader test',receipt_sha256=None)):
            inventory=MetadataInventory(self.root,refresh_interval=3600)
            try:
                self.assertTrue(inventory.wait_ready(1));value=inventory.get_snapshot()
                self.assertEqual(value.jobs[0]['status'],'running');self.assertEqual(value.jobs[0]['progress']['step'],5)
                self.assertEqual(value.tasks[0]['environment_contract']['id'],'flat')
                self.assertEqual(value.episodes[0]['id'],'e');self.assertEqual(value.episodes[0]['status'],'saved')
            finally:inventory.close()
        after={str(p.relative_to(self.root)):(p.read_bytes(),p.stat().st_mtime_ns) for p in self.root.rglob('*') if p.is_file()}
        self.assertEqual(before,after)

    def test_malformed_optional_job_report_is_visible_to_inventory_but_list_semantics_stay(self):
        (self.root/'jobs/job').mkdir();(self.root/'jobs/job/job.json').write_text('{"id":"job","status":"completed"}')
        (self.root/'jobs/job/progress.json').write_text('not json')
        self.assertEqual(read_job_history(self.root/'jobs'),[dict(id='job',status='completed')])
        with self.assertRaises(json.JSONDecodeError):read_metadata(self.root)
        inventory=MetadataInventory(self.root,refresh_interval=3600)
        try:
            self.assertFalse(inventory.wait_ready(.05));value=inventory.get_snapshot()
            self.assertFalse(value.ready);self.assertIn('JSONDecodeError',value.error)
        finally:inventory.close()

    def test_job_busy_polls_only_the_current_process_without_loading_history(self):
        jobs=Jobs.__new__(Jobs);jobs.process=object();calls=[]
        jobs.poll=lambda:calls.append('poll')
        with patch('jobs.read_job_history',side_effect=AssertionError('busy cannot scan historical files')):
            self.assertTrue(jobs.busy());jobs.process=None;self.assertFalse(jobs.busy())
        self.assertEqual(calls,['poll','poll'])


if __name__=='__main__':unittest.main()
