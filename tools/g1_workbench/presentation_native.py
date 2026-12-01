"""Project-local build/loading of the pinned native presentation adapter."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import sysconfig

ROOT=Path(__file__).resolve().parents[2]
CRATE=ROOT/'crates/nexus-presentation'
TARGET=ROOT/'target/presentation'
OUTPUT=ROOT/'.cache/native-presentation'/sys.platform
EXTENSION=OUTPUT/('nexus_presentation'+sysconfig.get_config_var('EXT_SUFFIX'))
STAMP=OUTPUT/'build.json'
FEATURES=('gpu-display',) if sys.platform in ('win32','darwin') else ()


def source_files():
    vendor=CRATE/'vendor/kiss3d'
    return [CRATE/'Cargo.toml',CRATE/'Cargo.lock',CRATE/'build.rs',
            ROOT/'crates/nexus-editor-grid/Cargo.toml',*sorted((ROOT/'crates/nexus-editor-grid/src').rglob('*')),
            *sorted((CRATE/'src').rglob('*.rs')),*sorted((CRATE/'src').rglob('*.wgsl')),
            *sorted(path for path in vendor.rglob('*') if path.is_file())]


def fingerprint():
    digest=hashlib.sha256()
    digest.update(f'{sys.implementation.cache_tag}:{sys.platform}:{platform.machine()}:{FEATURES}'.encode())
    for path in source_files():
        digest.update(path.relative_to(ROOT).as_posix().encode());digest.update(path.read_bytes())
    return digest.hexdigest()


def current():
    try:
        record=json.loads(STAMP.read_text())
        return EXTENSION.is_file() and record.get('profile')=='release' and record['source_sha256']==fingerprint()
    except (OSError,ValueError,KeyError):return False


def ensure_built(python=None,environment=None):
    from manage import lock
    with lock('native-presentation-build'):
        _ensure_built(python,environment)


def _ensure_built(python=None,environment=None):
    if current():return
    source=fingerprint()
    mise=shutil.which('mise')
    if not mise:raise RuntimeError('mise is required to build the native presentation adapter')
    work=ROOT/'tmp/g1-workbench/native-presentation';work.mkdir(parents=True,exist_ok=True)
    env=dict(os.environ if environment is None else environment)
    # mise's Rust installation can resolve cargo through the caller's managed
    # CARGO_HOME. Replacing that location also hides its installed shims.
    env.setdefault('CARGO_HOME',str(ROOT/'.cache/cargo-presentation'))
    env.update(CARGO_TARGET_DIR=str(TARGET),
        PYO3_PYTHON=str(python or sys.executable),TMP=str(work),TEMP=str(work),TMPDIR=str(work))
    print('Building the pinned native presentation adapter (first setup may take a few minutes).',flush=True)
    options=['--features',','.join(FEATURES)] if FEATURES else []
    subprocess.run([mise,'exec','--','cargo','build','--release','--locked',*options,'--manifest-path',str(CRATE/'Cargo.toml'),'--target-dir',str(TARGET)],cwd=ROOT,env=env,check=True)
    if fingerprint()!=source:
        raise RuntimeError('Native presentation source changed during compilation; rerun the canonical startup entry')
    name='nexus_presentation.dll' if os.name=='nt' else ('libnexus_presentation.dylib' if sys.platform=='darwin' else 'libnexus_presentation.so')
    artifact=TARGET/'release'/name;OUTPUT.mkdir(parents=True,exist_ok=True)
    pending=EXTENSION.with_suffix(EXTENSION.suffix+'.pending');shutil.copyfile(artifact,pending);pending.replace(EXTENSION)
    metadata=dict(profile='release',features=FEATURES,source_sha256=source,artifact_sha256=hashlib.sha256(EXTENSION.read_bytes()).hexdigest())
    pending=STAMP.with_suffix('.pending');pending.write_text(json.dumps(metadata,indent=2),encoding='utf-8');pending.replace(STAMP)


def load():
    if not current():raise RuntimeError('Native presentation is missing or stale; use mise run g1:setup or the canonical G1 startup entry')
    name='nexus_presentation'
    if name not in sys.modules:
        spec=importlib.util.spec_from_file_location(name,EXTENSION)
        if spec is None or spec.loader is None:raise RuntimeError('Unable to load the native presentation adapter')
        module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module);sys.modules[name]=module
    return sys.modules[name]


if __name__=='__main__':ensure_built()
