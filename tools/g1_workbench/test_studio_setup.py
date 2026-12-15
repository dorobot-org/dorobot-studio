"""Portable model import preserves payloads and never follows archive pointers."""
import json
import contextlib
import io
from pathlib import Path
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'tools'))
from studio_robotics_setup import copy_native_model,import_rl_sources
import studio_robotics_setup as setup
import native_simulation


class ModelSetup(unittest.TestCase):
    def test_canonical_models_status_does_not_need_runtime_python_or_install(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            project=Path(directory)
            manifest=project/'data/robotics_examples/manifest.json'
            manifest.parent.mkdir(parents=True)
            manifest.write_text(json.dumps(dict(schema='dorobot.studio-robotics-examples.v1',
                distribution=dict(provider='huggingface',repo_id='public-owner/studio-examples',revision='a'*40),
                examples=[dict(id='fixture-model',files={'policy.safetensors':dict(bytes=1,sha256='a'*64)})])),encoding='utf-8')
            captured=io.StringIO()
            with patch.object(setup,'PROJECT',project),patch.object(setup,'PYTHON',project/'absent-python'),patch.object(setup.sys,'argv',['setup','models','--status']),patch.object(setup.subprocess,'run',side_effect=AssertionError('Unexpected runtime/install process')),contextlib.redirect_stdout(captured):
                setup.main()
            result=json.loads(captured.getvalue());self.assertFalse(result['ready'])
            self.assertEqual(result['distribution']['provider'],'huggingface')


class NativeImport(unittest.TestCase):
    def test_explicit_weight_and_adjacent_json_are_copied_byte_for_byte(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            source=Path(directory)/'source';source.mkdir();target=Path(directory)/'destination'
            weight=source/'policy.safetensors';metadata=source/'policy.json'
            weight.write_bytes(b'isolated-copy-fixture');metadata.write_bytes(b'{"contract":"fixture"}\n')
            records,result=copy_native_model(weight,target,dict(contract='fixture'))
            self.assertEqual(result,target/weight.name)
            self.assertEqual(result.read_bytes(),weight.read_bytes())
            self.assertEqual((target/metadata.name).read_bytes(),metadata.read_bytes())
            self.assertEqual(set(records),{'policy.safetensors','policy.json'})

    def test_external_archive_pointer_is_rejected_without_reading_it(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            source=Path(directory)/'source';source.mkdir();target=Path(directory)/'destination'
            weight=source/'policy.safetensors';weight.write_bytes(b'fixture')
            (source/'policy.json').write_text('{}',encoding='utf-8')
            with self.assertRaisesRegex(ValueError,'portable model bundle'):
                copy_native_model(weight,target,dict(training_archive=str(Path(directory)/'never-created-archive')))
            self.assertFalse(target.exists())

    def test_locked_git_objects_ignore_dirty_source_and_are_independent(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            source_root=Path(directory)/'source';source=source_root/'.cache/zealot-stack/fixture'
            source.mkdir(parents=True);target_root=Path(directory)/'studio';target_root.mkdir()
            def git(*arguments,cwd=source):
                return subprocess.check_output(['git',*arguments],cwd=cwd,text=True,encoding='utf-8',stderr=subprocess.DEVNULL).strip()
            git('init');git('remote','add','origin','https://github.com/fixture/source.git')
            (source/'owned.rs').write_text('committed source\n',encoding='utf-8')
            git('add','owned.rs');git('-c','user.name=Fixture','-c','user.email=fixture@example.invalid','commit','-m','isolated fixture')
            commit=git('rev-parse','HEAD');(source/'owned.rs').write_text('uncommitted modification\n',encoding='utf-8')
            spec=dict(repos=[dict(directory='fixture',url='https://github.com/fixture/source.git',commit=commit)])
            with patch.object(setup,'PROJECT',target_root),patch('zealot_stack.specification',return_value=spec):
                receipt=import_rl_sources(source_root)
            target=target_root/'.cache/zealot-stack/fixture'
            self.assertEqual((target/'owned.rs').read_text(), 'committed source\n')
            self.assertEqual((source/'owned.rs').read_text(), 'uncommitted modification\n')
            self.assertFalse((target/'.git/objects/info/alternates').exists())
            self.assertTrue(receipt['repos']['fixture']['source_dirty'])
            self.assertEqual(git('remote','get-url','origin',cwd=target),spec['repos'][0]['url'])
            for path in (target/'.git/objects').rglob('*'):
                if path.is_file():self.assertEqual(path.stat().st_nlink,1)

    def test_git_alternates_are_rejected_before_cloning(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            source_root=Path(directory)/'source';source=source_root/'.cache/zealot-stack/fixture'
            (source/'.git/objects/info').mkdir(parents=True)
            (source/'.git/objects/info/alternates').write_text('never-follow-this-path',encoding='utf-8')
            target_root=Path(directory)/'studio';target_root.mkdir()
            spec=dict(repos=[dict(directory='fixture',url='https://github.com/fixture/source.git',commit='0'*40)])
            with patch.object(setup,'PROJECT',target_root),patch('zealot_stack.specification',return_value=spec):
                with self.assertRaisesRegex(ValueError,'without alternates'):import_rl_sources(source_root)
            self.assertFalse((target_root/'.cache/zealot-stack/fixture').exists())


class NativeInputClosure(unittest.TestCase):
    def test_vendor_shader_and_license_bytes_invalidate_native_build_identity(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            root=Path(directory);crate=root/'crates/nexus-sim-runtime'
            files=('mise.toml','tools/g1_workbench/rust_toolchain.py','crates/nexus-sim-runtime/Cargo.toml',
                'crates/nexus-sim-runtime/Cargo.lock','crates/nexus-sim-runtime/src/main.rs',
                'crates/nexus-editor-grid/Cargo.toml','vendor/kiss3d/LICENSE',
                'vendor/kiss3d/src/shader.wgsl')
            for name in files:
                path=root/name;path.parent.mkdir(parents=True,exist_ok=True);path.write_bytes(b'isolated-source-fixture')
            with patch.object(native_simulation,'ROOT',root),patch.object(native_simulation,'CRATE',crate),patch.object(native_simulation,'__file__',str(root/'tools/g1_workbench/native_simulation.py')):
                original=native_simulation.fingerprint()
                (root/'vendor/kiss3d/LICENSE').write_bytes(b'changed license fixture')
                license_changed=native_simulation.fingerprint();self.assertNotEqual(original,license_changed)
                (root/'vendor/kiss3d/src/shader.wgsl').write_bytes(b'changed shader fixture')
                self.assertNotEqual(license_changed,native_simulation.fingerprint())

    def test_vendor_root_reparse_is_rejected_without_traversal(self):
        scratch=ROOT/'tmp/robotics/tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            crate=Path(directory)/'crate'
            with patch.object(native_simulation,'ROOT',crate),patch.object(Path,'is_junction',lambda path:path==crate/'vendor/kiss3d'):
                with self.assertRaisesRegex(ValueError,'Linked native vendor root'):native_simulation.fingerprint()


class AssetEnvironment(unittest.TestCase):
    def invoke(self, arguments):
        with patch.object(sys,'argv',['studio_robotics_setup.py',*arguments]),patch.object(setup.shutil,'which',return_value='mise'):
            setup.main()

    def test_assets_only_setup_installs_exact_asset_requirements_in_separate_venv(self):
        with patch.object(Path,'is_file',return_value=False),patch.object(setup,'environment',return_value={}),patch.object(setup.subprocess,'run') as run:
            self.invoke(['setup','--assets-only'])
        self.assertEqual(run.call_args_list[0].args[0],[sys.executable,'-m','venv',str(setup.ASSET_ENVIRONMENT)])
        command=run.call_args_list[1].args[0]
        self.assertEqual(command[0],str(setup.ASSET_PYTHON))
        self.assertIn(str(setup.ASSET_REQUIREMENTS),command)
        self.assertIn('--only-binary=cadquery-ocp,cadquery-ocp-proxy,vtk',command)
        self.assertNotIn(str(setup.PYTHON),command)

    def test_assets_routes_to_asset_python_without_install_or_runtime_venv(self):
        with patch('studio_asset_download.download_assets',return_value={'ready':True}),patch.object(Path,'is_file',lambda path:path==setup.ASSET_PYTHON),patch.object(setup,'environment',return_value={}),patch.object(setup.subprocess,'run') as run:
            self.invoke(['assets'])
        run.assert_called_once()
        command=run.call_args.args[0]
        self.assertEqual(command,[str(setup.ASSET_PYTHON),str(Path(setup.__file__)),'assets'])
        self.assertNotIn('pip',command)

    def test_missing_assets_environment_does_not_install_implicitly(self):
        with patch('studio_asset_download.download_assets',return_value={'ready':True}),patch.object(Path,'is_file',return_value=False),patch.object(setup.subprocess,'run') as run:
            with self.assertRaisesRegex(RuntimeError,'setup --assets-only'):
                self.invoke(['assets'])
        run.assert_not_called()

    def test_asset_status_is_offline_and_does_not_require_asset_environment(self):
        with patch('studio_asset_download.asset_status',return_value={'ready':False}) as status, \
             patch('studio_asset_download.download_assets') as download, \
             patch.object(setup,'check_asset_platform') as platform,patch.object(setup,'check_asset_dependencies') as dependencies, \
             patch.object(setup.subprocess,'run') as run,patch('builtins.print') as output:
            self.invoke(['assets','--status'])
        status.assert_called_once_with(setup.PROJECT)
        self.assertEqual(json.loads(output.call_args.args[0]),{'ready':False})
        download.assert_not_called();platform.assert_not_called();dependencies.assert_not_called();run.assert_not_called()

    def test_asset_download_only_does_not_require_cad_or_a_venv(self):
        with patch('studio_asset_download.download_assets',return_value={'ready':True}) as download, \
             patch.object(setup,'check_asset_platform') as platform,patch.object(setup,'check_asset_dependencies') as dependencies, \
             patch.object(setup.subprocess,'run') as run,patch('builtins.print') as output:
            self.invoke(['assets','--download-only'])
        download.assert_called_once_with(setup.PROJECT)
        self.assertEqual(json.loads(output.call_args.args[0]),{'ready':True})
        platform.assert_not_called();dependencies.assert_not_called();run.assert_not_called()

    def test_windows_checks_process_wheel_platform_not_host_architecture(self):
        with patch.object(sys,'platform','win32'),patch.object(setup.sysconfig,'get_platform',return_value='win-amd64'):
            setup.check_asset_platform()  # Also valid when the Windows host is ARM.
        for process in ('win-arm64','win32'):
            with self.subTest(process=process),patch.object(sys,'platform','win32'),patch.object(setup.sysconfig,'get_platform',return_value=process):
                with self.assertRaisesRegex(ValueError,'x64 Python'):
                    setup.check_asset_platform()

    def test_wrong_or_missing_asset_dependency_requires_explicit_setup(self):
        from importlib.metadata import PackageNotFoundError
        for result in ('wrong-version',PackageNotFoundError('cadquery-ocp')):
            options={'side_effect':result} if isinstance(result,Exception) else {'return_value':result}
            with self.subTest(result=result),patch('importlib.metadata.version',**options):
                with self.assertRaisesRegex(RuntimeError,'setup --assets-only'):
                    setup.check_asset_dependencies()

    def test_default_runtime_setup_keeps_its_original_requirements(self):
        with patch.object(Path,'is_file',return_value=True),patch.object(setup,'environment',return_value={}),patch.object(setup.subprocess,'run') as run:
            self.invoke(['setup'])
        command=run.call_args.args[0]
        self.assertEqual(command[0],str(setup.PYTHON))
        self.assertTrue(command[-1].endswith('requirements-runtime.txt'))
        self.assertNotIn(str(setup.ASSET_REQUIREMENTS),command)


class AgentEnvironment(unittest.TestCase):
    def invoke(self,arguments):
        with patch.object(sys,'argv',['studio_robotics_setup.py',*arguments]),patch.object(setup.shutil,'which',return_value='mise'):
            setup.main()

    def test_agent_setup_only_installs_agent_requirements_without_building_or_starting(self):
        with patch.object(Path,'is_file',return_value=True),patch.object(setup,'environment',return_value={}),patch.object(setup.subprocess,'run') as run:
            self.invoke(['setup','--agent'])
        run.assert_called_once()
        command=run.call_args.args[0]
        self.assertEqual(command[0],str(setup.PYTHON))
        self.assertIn('--only-binary=:all:',command)
        self.assertEqual(command[-1],str(setup.AGENT_REQUIREMENTS))

    def test_agent_native_build_does_not_require_python_or_build_simulator(self):
        with patch.object(Path,'is_file',lambda path:path==setup.AGENT_CRATE/'Cargo.lock'),patch.object(setup,'environment',return_value={}),patch.object(setup.subprocess,'run') as run:
            self.invoke(['native','--agent'])
        run.assert_called_once()
        command=run.call_args.args[0]
        self.assertEqual(command[:7],['mise','exec','--','cargo','build','--locked','--release'])
        self.assertIn(str(setup.AGENT_CRATE/'Cargo.toml'),command)
        self.assertIn(str(setup.AGENT_TARGET),command)

    def test_agent_rejects_unrelated_wheel_and_simulation_options_before_work(self):
        for arguments in (['setup','--agent','--wheel','cuda'],['native','--agent','--rl','stand'],['native','--agent','--contact']):
            with self.subTest(arguments=arguments),patch.object(setup.subprocess,'run') as run:
                with self.assertRaises(ValueError):self.invoke(arguments)
                run.assert_not_called()

    def test_absent_agent_dependencies_report_explicit_setup_without_installing(self):
        with patch.object(Path,'is_file',return_value=False),patch.object(setup.shutil,'which',return_value=None),patch.object(setup.subprocess,'run') as run,patch.object(setup.subprocess,'check_output') as output:
            status=setup.agent_status()
        self.assertFalse(status['ready'])
        self.assertIn('mise run robotics:setup --agent',status['actions'])
        self.assertIn('mise run robotics:native --agent',status['actions'])
        run.assert_not_called();output.assert_not_called()


if __name__=='__main__':unittest.main()
