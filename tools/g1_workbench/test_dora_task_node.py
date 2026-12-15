"""Adapter boundaries without running a Dora daemon or robot runtime."""
import json
from pathlib import Path
import tempfile
import unittest
import shlex
from unittest.mock import Mock
from dora_task_node import Adapter,RuntimeClient,ROOT,decode_payload


class DoraAdapter(unittest.TestCase):
    def setUp(self):
        directory=ROOT/'tmp/g1-workbench/tests';directory.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=directory)
        self.client=Mock();self.client.call.return_value={'message':'accepted'}
        self.adapter=Adapter(self.client,Path(self.temp.name)/'audit.jsonl')

    def tearDown(self):self.temp.cleanup()

    def request(self,op,args=None):return {'request_id':'r1','operation':op,'arguments':args or {}}

    def test_catalog_filters_runtime_state_and_only_reads(self):
        self.client.call.return_value={'native_operations':[{'id':'pause'}],'modules':[{'id':'walk','manifest':{'title':'Walking'}}],
            'module_session':{'phase':'loading'},'module_operation':{'kind':'load','phase':'running'},'native_operation':{'id':'move','phase':'completed'},'private':'excluded'}
        result=self.adapter.handle(self.request('catalog'))
        self.assertEqual(result['result'],{'native_operations':[{'id':'pause'}],'modules':[{'id':'walk','manifest':{'title':'Walking'}}],
            'module_session':{'phase':'loading'},'module_operation':{'kind':'load','phase':'running'},'native_operation':{'id':'move','phase':'completed'}})
        self.client.call.assert_called_once_with('state')

    def test_unknown_and_package_mutation_operations_are_idle_without_http(self):
        for op in ('invented','module/import','module/remove','module/configure','shutdown','control'):
            with self.subTest(op=op):
                response=self.adapter.handle(self.request(op,{'path':'anything'}))
                self.assertEqual(response['status'],'idle');self.assertFalse(response['result']['executed'])
        self.client.call.assert_not_called()
        self.assertEqual(len(self.adapter.audit.read_text(encoding='utf-8').splitlines()),12)

    def test_supported_mutation_passes_arguments_without_reinterpreting(self):
        arguments={'operation':'pause','arguments':{}}
        self.assertEqual(self.adapter.handle(self.request('native/execute',arguments),'r1')['status'],'ok')
        self.client.call.assert_called_once_with('native/execute',arguments)
        for operation in ('module/load','module/run','module/pause','module/unload'):
            self.client.reset_mock()
            self.assertEqual(self.adapter.handle(self.request(operation,{'id':'walk'}))['status'],'ok')
            self.client.call.assert_called_once_with(operation,{'id':'walk'})

    def test_generated_graph_preserves_windows_paths_and_has_three_nodes(self):
        try:import yaml
        except ImportError:self.skipTest('Optional Dora YAML dependency not installed')
        from dora_probe import generate
        out=Path(self.temp.name)/'directory with spaces'
        graph=generate(out,'http://127.0.0.1:4781/api',True)
        nodes=yaml.safe_load(graph.read_text(encoding='utf-8'))['nodes']
        self.assertEqual([node['id'] for node in nodes],['request','adapter','verifier'])
        arguments=shlex.split(nodes[0]['args'])
        self.assertEqual(arguments[-1],str(out))
        self.assertTrue(Path(arguments[0]).is_file())
        self.assertEqual(len(json.loads((out/'requests.json').read_text(encoding='utf-8'))),10)

    def test_unicode_request_and_audit_roundtrip(self):
        request={'request_id':'请求-中文','operation':'未知操作','arguments':{'任务':'右臂抓取'}}
        response=self.adapter.handle(request,'请求-中文')
        self.assertEqual(response['status'],'idle')
        lines=[json.loads(line) for line in self.adapter.audit.read_text(encoding='utf-8').splitlines()]
        self.assertEqual(lines[0]['request'],request)
        self.assertEqual(lines[1]['response']['request_id'],'请求-中文')

    def test_invalid_request_and_metadata_never_execute(self):
        for request,metadata in [(self.request('module/run'), 'different'),
            ({'request_id':'r1','operation':'module/run','arguments':[]},None),
            ({'request_id':3,'operation':'catalog'},None),
            (self.request('module/run',{'value':float('nan')}),None)]:
            self.assertEqual(self.adapter.handle(request,metadata)['status'],'error')
        self.client.call.assert_not_called()

    def test_runtime_failure_is_recorded_as_error_without_retry(self):
        self.client.call.side_effect=TimeoutError('response not received; outcome unknown')
        result=self.adapter.handle(self.request('module/run',{'id':'walk'}))
        self.assertEqual(result['status'],'error');self.assertIn('unknown',result['error'])
        self.assertEqual(self.client.call.call_count,1)

    def test_url_cannot_target_external_hosts_credentials_or_paths(self):
        for url in ('https://127.0.0.1:4781/api','http://example.com/api','http://user@localhost/api','http://localhost/other','http://localhost/api?x=1'):
            with self.subTest(url=url),self.assertRaises(ValueError):RuntimeClient(url)
        RuntimeClient('http://127.0.0.1:4781/api')

    def test_arrow_payload_shape_and_correlation(self):
        try:import pyarrow as pa
        except ImportError:self.skipTest('Optional Dora pyarrow dependency not installed')
        for array in (pa.array([]),pa.array(['{}','{}']),pa.array([None],type=pa.string()),pa.array([1]),pa.array(['{"x":NaN}'])):
            with self.assertRaises(ValueError):decode_payload(array)
        response=self.adapter.process(pa.array([json.dumps(self.request('unknown'))]),{'request_id':'r1'})
        self.assertEqual(response['request_id'],'r1');self.assertEqual(response['status'],'idle')


if __name__=='__main__':unittest.main()
