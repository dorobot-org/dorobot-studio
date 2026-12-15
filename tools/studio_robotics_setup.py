"""Finite setup and portable import for Studio's own robotics runtime.

Run through the project's mise tasks. This entry never starts a GUI, HTTP server
or background runtime. Studio alone owns the persistent stdio worker lifecycle.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import sysconfig
import time
import uuid

PROJECT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(PROJECT/'tools/g1_workbench'))
ENVIRONMENT=PROJECT/'.venv-robotics'
PYTHON=ENVIRONMENT/('Scripts/python.exe' if os.name=='nt' else 'bin/python')
ASSET_ENVIRONMENT=PROJECT/'.venv-robot-assets'
ASSET_PYTHON=ASSET_ENVIRONMENT/('Scripts/python.exe' if os.name=='nt' else 'bin/python')
ASSET_REQUIREMENTS=PROJECT/'tools/g1_workbench/requirements-robot-assets.txt'
BRACKET_ENVIRONMENT=PROJECT/'.venv-legacy-bracket'
BRACKET_PYTHON=BRACKET_ENVIRONMENT/('Scripts/python.exe' if os.name=='nt' else 'bin/python')
BRACKET_REQUIREMENTS=PROJECT/'tools/g1_workbench/requirements-legacy-bracket.txt'
AGENT_REQUIREMENTS=PROJECT/'tools/g1_workbench/requirements-agent.txt'
AGENT_CRATE=PROJECT/'crates/dorobot-octos-runtime'
AGENT_TARGET=PROJECT/'target/octos'
AGENT_BINARY=AGENT_TARGET/'release'/('dorobot-octos-runtime.exe' if os.name=='nt' else 'dorobot-octos-runtime')
DATA=Path(os.environ.get('DOROBOT_ROBOTICS_DATA_ROOT',PROJECT/'workbench-data/robotics')).resolve()
EXCLUDED={'target','__pycache__','.cache','.git','.venv','.venv-robotics','tmp'}


def sha(path):
    from studio_dataset_pipeline import _io_path
    with _io_path(path).open('rb') as stream:return hashlib.file_digest(stream,'sha256').hexdigest()


def import_target(path):
    """Validate the actual destination before using its long-path IO spelling."""
    from studio_dataset_pipeline import _io_path
    from local_paths import _comparison_path
    path=_io_path(path);root=_io_path(PROJECT).resolve(strict=True)
    resolved=path.resolve()
    if not _comparison_path(resolved).is_relative_to(_comparison_path(root)):
        raise ValueError('Import destination must stay inside this Studio project')
    cursor=path
    while cursor!=root and cursor.parent!=cursor:
        if cursor.is_symlink() or cursor.is_junction():raise ValueError('Linked import destination: '+str(cursor))
        cursor=cursor.parent
    return resolved


def entries(root):
    """Do not follow directory links or consume unrelated source caches."""
    from studio_dataset_pipeline import _io_path
    root=_io_path(root).resolve(strict=True)
    for current,directories,files in os.walk(root,followlinks=False):
        directory=Path(current)
        for name in list(directories):
            child=directory/name
            if name in EXCLUDED:directories.remove(name);continue
            if child.is_symlink() or child.is_junction():raise ValueError('Linked import directory: '+str(child))
        for name in sorted(files):
            path=directory/name
            if path.is_symlink() or path.is_junction() or not path.resolve().is_relative_to(root):
                raise ValueError('Linked or escaping import file: '+str(path))
            yield path,path.relative_to(root)


def copy_verified(source,target):
    from studio_dataset_pipeline import _io_path
    source=_io_path(source).resolve(strict=True);target=import_target(target)
    records={}
    for path,relative in entries(_io_path(source)):
        destination=import_target(target/relative);digest=sha(path)
        if destination.exists():
            if not destination.is_file() or sha(destination)!=digest:raise ValueError('Refusing to overwrite different import payload: '+str(destination))
        else:
            destination.parent.mkdir(parents=True,exist_ok=True)
            with destination.open('xb') as output,path.open('rb') as incoming:shutil.copyfileobj(incoming,output)
        if sha(destination)!=digest:raise ValueError('Copied import checksum mismatch')
        records[relative.as_posix()]=dict(sha256=digest,bytes=destination.stat().st_size)
    return records


def write(path,value):
    path=import_target(path);path.parent.mkdir(parents=True,exist_ok=True)
    with path.open('x',encoding='utf-8') as stream:json.dump(value,stream,indent=2,ensure_ascii=False,allow_nan=False)


def copy_native_model(source,target,manifest):
    """Only the explicitly selected weight and its adjacent contract are read."""
    from studio_dataset_pipeline import _io_path
    from local_paths import _comparison_path
    source=_io_path(source).resolve(strict=True)
    if not source.is_file():raise ValueError('Native model import requires the selected weight file')
    metadata=source.with_suffix('.json')
    if not metadata.is_file() or metadata.stat().st_size>2*1024*1024:raise ValueError('Native model needs an adjacent small JSON contract')
    if manifest.get('training_archive'):
        raise ValueError('Native metadata references an external training_archive. Import an explicitly prepared portable model bundle; this single-file import will not read or silently depend on the old archive')
    target=import_target(target)
    target.mkdir(parents=True,exist_ok=True);records={}
    for incoming in (source,metadata):
        if incoming.is_symlink() or incoming.is_junction():raise ValueError('Linked native model payload is unsupported')
        destination=import_target(target/incoming.name);digest=sha(incoming)
        if destination.exists() and sha(destination)!=digest:raise ValueError('Refusing different native model import payload')
        if not destination.exists():
            with incoming.open('rb') as stream,destination.open('xb') as output:shutil.copyfileobj(stream,output)
        if sha(destination)!=digest:raise ValueError('Copied native model checksum mismatch')
        records[incoming.name]=dict(bytes=destination.stat().st_size,sha256=digest)
    return records,_comparison_path(target/source.name)


def copy_bundle(source,target):
    # Export bundles declare their immutable closure, including selected model
    # files stored under historical .cache-relative paths. Copy only this list.
    from pathlib import PurePosixPath
    from studio_dataset_pipeline import _io_path
    source=_io_path(source).resolve(strict=True);target=import_target(target)
    def safe_file(root,name):
        relative=PurePosixPath(name);root=_io_path(root).resolve()
        if relative.is_absolute() or '..' in relative.parts or '\\' in name or ':' in name:
            raise ValueError('Bundle paths must be relative portable names')
        path=root.joinpath(*relative.parts)
        if not path.resolve().is_relative_to(root):raise ValueError('Bundle path escapes root')
        cursor=path
        while cursor!=root:
            if cursor.is_symlink() or cursor.is_junction():raise ValueError('Linked bundle payload')
            cursor=cursor.parent
        return path
    def check_file(path,expected):
        if not path.is_file() or path.stat().st_size!=expected['bytes'] or sha(path)!=expected['sha256']:
            raise ValueError('Bundle payload checksum mismatch: '+str(path))
    manifest=json.loads(safe_file(source,'bundle-manifest.json').read_text(encoding='utf-8'))
    records={}
    for name,expected in manifest['files'].items():
        incoming=safe_file(source,name);check_file(incoming,expected)
        destination=safe_file(target,name)
        if destination.exists():check_file(destination,expected)
        else:
            destination.parent.mkdir(parents=True,exist_ok=True)
            with incoming.open('rb') as stream,destination.open('xb') as output:shutil.copyfileobj(stream,output)
            check_file(destination,expected)
        records[name]=expected
    name='bundle-manifest.json';destination=safe_file(target,name)
    if destination.exists() and sha(destination)!=sha(source/name):raise ValueError('Different bundle manifest already exists')
    if not destination.exists():
        with (source/name).open('rb') as stream,destination.open('xb') as output:shutil.copyfileobj(stream,output)
    records[name]=dict(sha256=sha(destination),bytes=destination.stat().st_size)
    return records


def import_rl_sources(source_root):
    """Clone only locked Git objects; never copy a previous patched worktree."""
    from zealot_stack import specification,SPEC
    from studio_dataset_pipeline import _io_path
    from local_paths import _comparison_path
    source_root=_io_path(source_root).resolve(strict=True)
    destination_root=import_target(PROJECT/'.cache/zealot-stack');destination_root.mkdir(parents=True,exist_ok=True)
    def reject_links(path,root):
        path=_io_path(path);root=_io_path(root)
        if not _comparison_path(path.resolve()).is_relative_to(_comparison_path(root.resolve())):raise ValueError('Git source escapes its explicit root')
        while path!=root:
            if path.is_symlink() or path.is_junction():raise ValueError('Linked Git source is unsupported: '+str(path))
            path=path.parent
    def git(arguments,cwd=None):
        env=environment();env.update(GIT_NO_LAZY_FETCH='1',GIT_TERMINAL_PROMPT='0')
        # Git for Windows expects DOS/UNC argv paths; its own long-path handling
        # then supplies the IO prefix. This does not shorten or change targets.
        arguments=[str(_comparison_path(Path(value))) if isinstance(value,str) and value.startswith('\\\\?\\') else value for value in arguments]
        return subprocess.check_output(['git','-c','core.longpaths=true',*arguments],cwd=_comparison_path(cwd) if cwd else None,env=env,text=True,encoding='utf-8').strip()
    records={}
    for repo in specification()['repos']:
        source=source_root/'.cache/zealot-stack'/repo['directory'];reject_links(source,source_root)
        if not source.is_dir():raise ValueError('Explicit pinned source is absent: '+str(source))
        repository=source/'.git';reject_links(repository,source_root)
        if not repository.is_dir() or (repository/'objects/info/alternates').exists():
            raise ValueError('Pinned import requires independent Git objects without alternates')
        common=Path(git(['rev-parse','--git-common-dir'],source))
        if not common.is_absolute():common=source/common
        if common.resolve()!=repository.resolve():raise ValueError('Shared Git object directories are unsupported')
        actual=git(['rev-parse','HEAD'],source)
        if actual!=repo['commit'] or git(['remote','get-url','origin'],source)!=repo['url']:
            raise ValueError('Explicit source differs from canonical pinned commit/origin')
        git(['cat-file','-e',repo['commit']+'^{commit}'],source)
        target=destination_root/repo['directory']
        if target.exists():
            reject_links(target,PROJECT)
            if (target/'.git/objects/info/alternates').exists():raise ValueError('Owned Git source has alternates')
            if git(['rev-parse','HEAD'],target)!=repo['commit'] or git(['remote','get-url','origin'],target)!=repo['url']:
                raise ValueError('Preserving existing source that differs from canonical lock: '+str(target))
        else:
            git(['clone','--local','--no-hardlinks','--no-checkout',str(source),str(target)])
            git(['config','core.autocrlf','false'],target)
            git(['remote','set-url','origin',repo['url']],target)
            git(['checkout','--detach',repo['commit']],target)
            if (target/'.git/objects/info/alternates').exists():raise ValueError('Imported Git objects unexpectedly use alternates')
        records[repo['directory']]=dict(source=str(source),origin=repo['url'],commit=actual,
            target=str(target),worktree_changes_copied=False,hardlinks=False,
            source_dirty=bool(git(['status','--porcelain'],source)))
    return dict(source_root=str(source_root),lock_sha256=sha(SPEC),repos=records,
        patches='Applied by canonical Studio zealot_stack.prepare_sources, not imported from source worktrees')


def import_local(args):
    from studio_dataset_pipeline import _io_path
    from local_paths import same_real_path
    if getattr(args,'rl_sources',False) and not args.source_root:raise ValueError('--rl-sources requires an explicit --source-root')
    receipt=dict(schema='dorobot.studio-portable-import.v1',id=uuid.uuid4().hex,created=time.time(),copies={})
    if args.source_root:
        source=_io_path(args.source_root).resolve(strict=True)
        if same_real_path(source,_io_path(PROJECT)):raise ValueError('Source and destination project must differ')
        # Only immutable prepared assets and the presentation extension are
        # imported from an explicitly selected portable project layout.
        for relative in ('.cache/robot-profiles/g1-23dof','.cache/robot-profiles/g1-23dof-custom',
                         '.cache/native-presentation/'+sys.platform):
            folder=source/relative
            if folder.is_dir():receipt['copies'][relative]=copy_verified(folder,PROJECT/relative)
        backbone=Path('.cache/torch/checkpoints/resnet18-f37072fd.pth')
        incoming=source/backbone
        if incoming.is_file():
            digest=sha(incoming)
            if not digest.startswith('f37072fd'):raise ValueError('Explicit ImageNet ResNet18 source checkpoint checksum mismatch')
            destination=import_target(PROJECT/backbone);destination.parent.mkdir(parents=True,exist_ok=True)
            if destination.exists() and sha(destination)!=digest:raise ValueError('Refusing to overwrite a different ImageNet backbone')
            if not destination.exists():
                with incoming.open('rb') as stream,destination.open('xb') as output:shutil.copyfileobj(stream,output)
            if sha(destination)!=digest:raise ValueError('Copied ImageNet backbone checksum mismatch')
            receipt['copies'][backbone.as_posix()]=dict(sha256=digest,bytes=destination.stat().st_size)
        if args.build_tools:
            # Explicit finite build bootstrap, never a normal-runtime lookup.
            # Only pinned compiler files and Cargo dependency downloads are
            # copied; no build target, application cache or user data is read.
            for relative in ('.cache/rust-sim-tools/bin','.cache/rust-gpu/codegen/0_10_0',
                             '.cache/cargo-rust-sim/registry/cache','.cache/cargo-rust-sim/registry/index',
                             '.cache/cargo-rust-sim/git'):
                receipt['copies'][relative]=copy_verified(source/relative,PROJECT/relative)
        if getattr(args,'rl_sources',False):receipt['rl_sources']=import_rl_sources(source)
    if args.model:
        model=_io_path(args.model).resolve(strict=True)
        from studio_models import identify
        provider,manifest=identify(model)
        if provider=='native' and manifest.get('training_archive'):
            raise ValueError('Native metadata references training_archive outside a verified portable binding. Use an explicitly prepared portable model bundle; the importer will not follow old project paths')
        identity=sha(model/'act-contract.json') if provider=='act' else hashlib.sha256(json.dumps(manifest,sort_keys=True,separators=(',',':')).encode()).hexdigest()
        target=DATA/'imports/models'/identity
        if provider=='native' and model.is_file():
            records,model_path=copy_native_model(model,target,manifest)
            model_path=_io_path(model_path)
            receipt['copies'][str(target.relative_to(PROJECT))]=records
        else:
            receipt['copies'][str(target.relative_to(PROJECT))]=copy_verified(model,target);model_path=_io_path(target)
        receipt['model']=dict(provider=provider,path=str(model_path),identity=identity,diagnostic_only=manifest.get('diagnostic_only',False),
                              sampling_scope=manifest.get('sampling_scope'),training_step=manifest.get('training_step'),language_conditioned=manifest.get('language_conditioned'))
    if args.bundle:
        source=_io_path(args.bundle).resolve(strict=True)
        identity=sha(source/'bundle-manifest.json');target=DATA/'bundles'/identity[:12]
        receipt['copies'][str(target.relative_to(PROJECT))]=copy_bundle(source,target)
        receipt['dataset']=dict(path=str(_io_path(target)),identity=identity)
    if not receipt['copies']:raise ValueError('Select --source-root, --model or --bundle for explicit portable import')
    write(DATA/'imports/receipts'/(receipt['id']+'.json'),receipt)
    print(json.dumps(dict(receipt_path=str(_io_path(DATA/'imports/receipts'/(receipt['id']+'.json'))),
        imported_collections=list(receipt['copies']),model=receipt.get('model'),dataset=receipt.get('dataset'),
        native_portable=False),indent=2,ensure_ascii=False))


def environment(*,toolchain=False):
    result=os.environ.copy();temporary=PROJECT/'tmp/robotics/environment';temporary.mkdir(parents=True,exist_ok=True)
    result.update(TEMP=str(temporary),TMP=str(temporary),TMPDIR=str(temporary),PIP_CACHE_DIR=str(PROJECT/'.cache/pip'),
                  HF_HOME=str(PROJECT/'.cache/huggingface'),UV_CACHE_DIR=str(PROJECT/'.cache/uv'),PYTHONUNBUFFERED='1')
    # cargo-gpu uses a fixed Known Folder cache on Windows. Isolate setup's
    # folder inside the project only when building native Rust toolchains.
    if os.name=='nt' and toolchain:
        if not result.get('MISE_DATA_DIR'):
            resolved=subprocess.check_output(['mise','where','rust'],cwd=PROJECT,text=True).strip()
            result['MISE_DATA_DIR']=str(Path(resolved).parents[2])
        local=PROJECT/'.cache/robotics-setup-localappdata';local.mkdir(parents=True,exist_ok=True)
        result['LOCALAPPDATA']=str(local)
    result.pop('PYTHONHOME',None);result.pop('PYTHONPATH',None)
    return result


def check_asset_platform():
    # sysconfig describes the Python process, unlike platform.machine(), which
    # can describe an ARM host running an emulated x64 Python on Windows.
    if sys.platform=='win32' and sysconfig.get_platform().lower()!='win-amd64':
        raise ValueError('Robot asset CAD wheels require x64 Python on Windows; native Windows ARM and 32-bit Python wheels are unavailable')


def setup_asset_environment():
    check_asset_platform()
    if not ASSET_PYTHON.is_file():
        subprocess.run([sys.executable,'-m','venv',str(ASSET_ENVIRONMENT)],check=True,cwd=PROJECT,env=environment())
    subprocess.run([str(ASSET_PYTHON),'-m','pip','install','--disable-pip-version-check',
        '--only-binary=cadquery-ocp,cadquery-ocp-proxy,vtk','-r',str(ASSET_REQUIREMENTS)],
        check=True,cwd=PROJECT,env=environment())


def setup_bracket_environment():
    """Keep the original bracket tessellator separate from modern robot CAD."""
    check_asset_platform()
    if not BRACKET_PYTHON.is_file():
        subprocess.run([sys.executable,'-m','venv',str(BRACKET_ENVIRONMENT)],
                       check=True,cwd=PROJECT,env=environment())
    subprocess.run([str(BRACKET_PYTHON),'-m','pip','install','--disable-pip-version-check',
                    '--only-binary=:all:','-r',str(BRACKET_REQUIREMENTS)],
                   check=True,cwd=PROJECT,env=environment())


def check_asset_dependencies():
    from importlib.metadata import PackageNotFoundError,version
    try:
        for line in ASSET_REQUIREMENTS.read_text(encoding='utf-8').splitlines():
            pin=line.split('#',1)[0].strip()
            if not pin:continue
            name,expected=pin.split('==')
            if version(name)!=expected:raise ValueError('Different asset dependency: '+name)
    except (PackageNotFoundError,ValueError) as error:
        raise RuntimeError('Run mise run robotics:setup --assets-only to prepare the isolated asset dependencies') from error


def setup_agent_environment():
    if sys.platform=='win32' and sysconfig.get_platform().lower()!='win-amd64':
        raise ValueError('Dora 1.0.1 wheels require x64 Python on Windows')
    if sys.platform=='darwin' and sysconfig.get_platform().lower().endswith('x86_64'):
        raise ValueError('Dora 1.0.1 has no macOS Intel wheel; that agent target requires a source build which this setup has not validated. Other Studio features are unaffected')
    if not PYTHON.is_file():
        subprocess.run([sys.executable,'-m','venv',str(ENVIRONMENT)],check=True,cwd=PROJECT,env=environment())
    subprocess.run([str(PYTHON),'-m','pip','install','--disable-pip-version-check',
        '--only-binary=:all:','-r',str(AGENT_REQUIREMENTS)],check=True,cwd=PROJECT,env=environment())


def build_agent():
    if not (AGENT_CRATE/'Cargo.lock').is_file():
        raise RuntimeError('Octos runtime Cargo.lock is missing; restore the checked-in locked agent source before building')
    subprocess.run(['mise','exec','--','cargo','build','--locked','--release',
        '--manifest-path',str(AGENT_CRATE/'Cargo.toml'),'--target-dir',str(AGENT_TARGET)],
        check=True,cwd=PROJECT,env=environment(toolchain=True))


def agent_status():
    result=dict(ready=False,python_dependencies={},dora_cli=None,sidecar=str(AGENT_BINARY),
        sidecar_available=AGENT_BINARY.is_file(),actions=[])
    expected={}
    for line in AGENT_REQUIREMENTS.read_text(encoding='utf-8').splitlines():
        pin=line.split('#',1)[0].strip()
        if pin:
            name,version=pin.split('==');expected[name]=version
    if PYTHON.is_file():
        code="""import importlib.metadata as m,json
versions={}
for name in NAMES:
    try:versions[name]=m.version(name)
    except m.PackageNotFoundError:versions[name]=None
print(json.dumps(versions))
""".replace('NAMES',repr(list(expected)))
        try:
            result['python_dependencies']=json.loads(subprocess.check_output([str(PYTHON),'-c',code],cwd=PROJECT,env=environment(),text=True))
        except (subprocess.SubprocessError,ValueError,OSError) as error:
            result['dependency_error']=str(error)
    dependencies_ready=result['python_dependencies']==expected
    if not dependencies_ready:result['actions'].append('mise run robotics:setup --agent')
    dora=shutil.which('dora')
    if dora:
        try:
            result['dora_cli']=subprocess.check_output([dora,'--version'],cwd=PROJECT,env=environment(),text=True).strip()
        except (subprocess.SubprocessError,OSError) as error:result['dora_cli_error']=str(error)
    cli_ready=result['dora_cli']=='dora-cli 1.0.1'
    if not cli_ready:result['actions'].append('mise install github:dora-rs/dora@1.0.1')
    if not result['sidecar_available']:result['actions'].append('mise run robotics:native --agent')
    result['ready']=dependencies_ready and cli_ready and result['sidecar_available']
    return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    commands=parser.add_subparsers(dest='command',required=True)
    setup=commands.add_parser('setup')
    setup_mode=setup.add_mutually_exclusive_group()
    setup_mode.add_argument('--training',action='store_true')
    setup_mode.add_argument('--assets-only',action='store_true')
    setup_mode.add_argument('--agent',action='store_true')
    setup.add_argument('--wheel',choices=('auto','cpu','cuda'),default='auto')
    commands.add_parser('status')
    models=commands.add_parser('models',help='Public HF example weights: pinned revision/SHA256; pending until configured',
        description='Prepare public Hugging Face example weights locked to a full commit and SHA256. Publication stays pending until repo_id/revision are configured; verified local files are reused offline.')
    models.add_argument('--only',help='Only prepare this example model ID')
    models.add_argument('--status',action='store_true',help='Read-only distribution and local checksum status; no network')
    assets=commands.add_parser('assets')
    assets.add_argument('--download-only',action='store_true',help='Download pinned public runtime resources without CAD or native builds')
    assets.add_argument('--status',action='store_true',help='Check pinned runtime resource files offline')
    native=commands.add_parser('native');native.add_argument('--rl',choices=('stand','walk','straight','all'),
        help='Prepare selected RL worker, evaluation and training artifacts');native.add_argument('--contact',action='store_true');native.add_argument('--agent',action='store_true')
    imported=commands.add_parser('import');imported.add_argument('--source-root',type=Path);imported.add_argument('--model',type=Path);imported.add_argument('--bundle',type=Path);imported.add_argument('--build-tools',action='store_true');imported.add_argument('--rl-sources',action='store_true')
    probe=commands.add_parser('probe');probe.add_argument('--native',action='store_true')
    args=parser.parse_args()
    if not shutil.which('mise'):raise RuntimeError('mise is required for Studio robotics setup')
    if args.command=='models':
        from studio_model_download import download_models,model_status
        print(json.dumps((model_status if args.status else download_models)(PROJECT,only=args.only),indent=2));return
    if args.command=='setup':
        if args.agent:
            if args.wheel!='auto':raise ValueError('--wheel applies to training, not agent setup')
            setup_agent_environment();return
        if args.assets_only:
            if args.wheel!='auto':raise ValueError('--wheel applies to training, not assets-only setup')
            setup_asset_environment();setup_bracket_environment();return
        if not PYTHON.is_file():subprocess.run([sys.executable,'-m','venv',str(ENVIRONMENT)],check=True,cwd=PROJECT,env=environment())
        if args.training and args.wheel!='auto':
            if sys.platform=='darwin' and args.wheel=='cuda':raise ValueError('CUDA wheels are not available for macOS')
            suffix='+cu128' if args.wheel=='cuda' else '+cpu'
            index='https://download.pytorch.org/whl/'+('cu128' if args.wheel=='cuda' else 'cpu')
            subprocess.run([str(PYTHON),'-m','pip','install','--disable-pip-version-check',
                'torch==2.9.1'+suffix,'torchvision==0.24.1'+suffix,'--index-url',index],check=True,cwd=PROJECT,env=environment())
        requirements=PROJECT/'tools/g1_workbench'/('requirements.txt' if args.training else 'requirements-runtime.txt')
        subprocess.run([str(PYTHON),'-m','pip','install','--disable-pip-version-check','-r',str(requirements)],check=True,cwd=PROJECT,env=environment())
        if args.training:subprocess.run([str(PYTHON),'-c',"import torch; print({'torch':torch.__version__,'cuda_runtime':torch.version.cuda,'cuda_available':torch.cuda.is_available()})"],check=True,cwd=PROJECT,env=environment())
        return
    if args.command=='status':
        from studio_model_download import model_status
        status=DATA/'worker-status.json'
        print(json.dumps(dict(runtime_version='studio-robotics-v1',python=str(PYTHON),python_available=PYTHON.is_file(),project_root=str(PROJECT),data_root=str(DATA),
            worker=json.loads(status.read_text(encoding='utf-8')) if status.is_file() else dict(phase='not_started'),agent=agent_status(),models=model_status(PROJECT)),indent=2));return
    if args.command=='import':
        if not PYTHON.is_file():raise RuntimeError('Run mise run robotics:setup first')
        if Path(sys.executable).resolve()!=PYTHON.resolve():
            subprocess.run([str(PYTHON),str(Path(__file__)),*sys.argv[1:]],check=True,cwd=PROJECT,env=environment());return
        import_local(args);return
    if args.command=='assets':
        from studio_asset_download import asset_status,download_assets
        if args.status:
            print(json.dumps(asset_status(PROJECT),indent=2));return
        downloaded=download_assets(PROJECT)
        if args.download_only:
            print(json.dumps(downloaded,indent=2));return
        check_asset_platform()
        if not ASSET_PYTHON.is_file():raise RuntimeError('Run mise run robotics:setup --assets-only first')
        if Path(sys.executable).resolve()!=ASSET_PYTHON.resolve():
            subprocess.run([str(ASSET_PYTHON),str(Path(__file__)),*sys.argv[1:]],check=True,cwd=PROJECT,env=environment());return
        check_asset_dependencies()
        if BRACKET_PYTHON.is_file():
            subprocess.run([str(BRACKET_PYTHON),str(PROJECT/'tools/g1_workbench/studio_bracket_prepare.py')],
                           check=True,cwd=PROJECT,env=environment())
        else:
            from studio_bracket_prepare import prepare_bracket
            prepare_bracket(PROJECT)
        from assets import prepare
        prepare()
        from prepare_g1_23_custom import prepare as custom
        custom();return
    if args.command=='native' and args.agent:
        if args.rl or args.contact:raise ValueError('--agent cannot be combined with --rl or --contact')
        build_agent();return
    if not PYTHON.is_file():raise RuntimeError('Run mise run robotics:setup first')
    if Path(sys.executable).resolve()!=PYTHON.resolve():
        subprocess.run([str(PYTHON),str(Path(__file__)),*sys.argv[1:]],check=True,cwd=PROJECT,env=environment(toolchain=args.command=='native'));return
    if args.command=='native':
        from native_simulation import ensure_built
        from physics_contract import CONTACT_VARIANT
        ensure_built()
        if args.contact:ensure_built(variant=CONTACT_VARIANT)
        from presentation_native import ensure_built as presentation
        presentation()
        if args.rl:
            from native_ppo_profiles import STAND23,WALK23,STRAIGHT23,binding
            profiles={'stand':STAND23,'walk':WALK23,'straight':STRAIGHT23}
            # Walk's learner has a separate v3 build; each existing training
            # setup also prepares its worker/eval stack. Stand/straight reuse
            # their stack setup through the same maintained training binding.
            for name in profiles if args.rl=='all' else (args.rl,):binding(profiles[name]).core('training').setup()
        return
    if args.command=='probe':
        from studio_models import identify
        import compileall
        if not compileall.compile_file(str(PROJECT/'tools/studio_robotics_worker.py'),quiet=1):raise RuntimeError('Worker syntax check failed')
        from physics_contract import physics_contract
        from g1_23_model import custom_model
        model=custom_model()
        result=dict(model_sha256=model.digest,physics_contract=physics_contract(),native_requested=args.native)
        if args.native:
            from simulation import Simulation
            from environment_catalog import load_environment
            sim=Simulation(robot_model=model,environment=load_environment('g1-nearbench-blocks'))
            try:sim.prepare();sim.step(.02);result['state']=sim.state()
            finally:sim.close()
        print(json.dumps(result,indent=2,ensure_ascii=False))


if __name__=='__main__':main()
