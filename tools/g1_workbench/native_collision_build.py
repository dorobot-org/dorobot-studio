"""Build and attest the explicit contact variant without modifying Cargo's upstream checkout."""
import hashlib
import json
import os
import platform
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

from artifact_staging import publish_staging_directory
from native_build_lock import lock
from physics_contract import CONTACT_PATCH, CONTACT_VARIANT
from rust_toolchain import CARGO_GPU_VERSION, SHADER_RUST_VERSION, ensure_rust_toolchain, rust_build_env

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / 'crates/nexus-sim-runtime'
GRID = ROOT / 'crates/nexus-editor-grid'
CACHE = ROOT / '.cache/nexus-contact'
TARGET = ROOT / 'target/rust-sim-contact'
VARIANT = CONTACT_VARIANT
SOURCE_LOCK = CRATE / 'contact-source.json'
CARGO_LOCK = CRATE / 'Cargo.contact.lock'
SHADER_LOCK = CRATE / 'Cargo.contact-shaders.lock'
OUTPUT = ROOT / '.cache/native-simulation' / sys.platform / VARIANT
EXE = OUTPUT / ('nexus-sim-runtime.exe' if os.name == 'nt' else 'nexus-sim-runtime')
STAMP = OUTPUT / 'build.json'


def sha(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def source_lock():
    spec = json.loads(SOURCE_LOCK.read_text(encoding='utf-8'))
    if spec['variant'] != VARIANT or spec['collision']['sha256'] != CONTACT_PATCH:
        raise ValueError('Collision build identity differs from its pinned source lock')
    for name in ('collision', 'readback'):
        if sha(ROOT / spec[name]['path']) != spec[name]['sha256']:
            raise ValueError(f'Changed {name} patch')
    if sha(SHADER_LOCK) != spec['shader_workspace_lock_sha256']:
        raise ValueError('Shader workspace lock differs from the declared source recipe')
    return spec


def required_physics_build():
    return {'variant': VARIANT, 'collision_patch_sha256': CONTACT_PATCH}


def vendor_files():
    """Include the shared renderer closure without following filesystem links."""
    root = ROOT/'vendor/kiss3d'
    if root.is_symlink() or root.is_junction():
        raise ValueError('Linked contact vendor root')
    files = []
    for current, directories, names in os.walk(root, followlinks=False):
        folder = Path(current)
        for name in [*directories, *names]:
            path = folder/name
            if path.is_symlink() or path.is_junction():
                raise ValueError('Linked contact vendor input')
        files.extend(folder/name for name in names)
    if not files:
        raise FileNotFoundError(root)
    return sorted(files)


def fingerprint():
    spec = source_lock()
    files = [SOURCE_LOCK, CARGO_LOCK, SHADER_LOCK, CRATE/'Cargo.toml', GRID/'Cargo.toml',
             ROOT/'mise.toml', Path(__file__), Path(__file__).with_name('rust_toolchain.py'),
             Path(__file__).with_name('native_build_lock.py'),
             *(ROOT / spec[k]['path'] for k in ('collision','readback')),
             *sorted((CRATE/'src').rglob('*')), *sorted((GRID/'src').rglob('*')), *vendor_files()]
    digest = hashlib.sha256(f'{sys.platform}:{platform.machine()}'.encode())
    for path in files:
        if path.is_file():
            digest.update(path.relative_to(ROOT).as_posix().encode() + b'\0')
            digest.update(bytes.fromhex(sha(path)))
    return digest.hexdigest()


def current():
    try:
        record = json.loads(STAMP.read_text(encoding='utf-8'))
        return (record['source_fingerprint'] == fingerprint() and record['variant'] == VARIANT
                and record['executable_sha256'] == sha(EXE) and record['attestation']['accepted'] == 148
                and record['matches_qualified_module_bytes'] is True)
    except (OSError, KeyError, ValueError):
        return False


def git(directory, *args):
    return subprocess.check_output(['git','-C',str(directory),*map(str,args)],text=True).strip()


def verified_tree(directory, spec):
    if git(directory,'rev-parse','HEAD') != spec['revision'] or git(directory,'rev-parse','HEAD^{tree}') != spec['base_tree']:
        raise ValueError('Nexus checkout differs from the pinned commit')
    if git(directory,'write-tree') != spec['patched_tree'] or git(directory,'diff-files','--name-only'):
        raise ValueError('Patched Nexus Git tree differs from the qualified sources')


def prepare_kernel(spec, env):
    directory = CACHE / ('src-' + spec['patched_tree'][:12] + '-' + spec['shader_workspace_lock_sha256'][:12])
    if directory.exists():
        verified_tree(directory, spec)
        if sha(directory/'Cargo.lock')!=spec['shader_workspace_lock_sha256']:
            raise ValueError('Cached shader workspace lock changed')
        return directory
    # Read-only object source when an earlier standard build already fetched this revision.
    upstream = spec['upstream']
    for repository in sorted((Path(env['CARGO_HOME'])/'git/db').glob('nexus-*')):
        proc = subprocess.run(['git','-C',str(repository),'cat-file','-e',spec['revision']+'^{commit}'],
                              stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        if proc.returncode == 0:
            upstream = str(repository.resolve())
            break
    CACHE.mkdir(parents=True, exist_ok=True)
    with publish_staging_directory(CACHE, prefix='source-') as stage:
        git(stage,'init','--quiet')
        git(stage,'config','core.autocrlf','false')
        git(stage,'config','core.longpaths','true')
        git(stage,'fetch','--quiet','--depth=1','--no-tags',upstream,spec['revision'])
        git(stage,'checkout','--quiet','--detach',spec['revision'])
        for name in ('collision','readback'):
            git(stage,'apply','--index','--whitespace=nowarn',ROOT / spec[name]['path'])
        verified_tree(stage, spec)
        shutil.copyfile(SHADER_LOCK,stage/'Cargo.lock')
        stage.rename(directory)
    return directory


def stage_host(kernel, source_id, spec):
    directory = CACHE / ('host-' + source_id[:16])
    relative = os.path.relpath(kernel, directory/CRATE.name).replace(os.sep,'/')
    manifest = (CRATE/'Cargo.toml').read_text(encoding='utf-8')
    vendor_declaration = 'kiss3d = { path = "../../vendor/kiss3d" }'
    if manifest.count(vendor_declaration) != 1:
        raise ValueError('Cannot bind the shared pinned renderer')
    manifest = manifest.replace(vendor_declaration, 'kiss3d = { path = "../vendor/kiss3d" }')
    grid_manifest = (GRID/'Cargo.toml').read_text(encoding='utf-8').replace(
        vendor_declaration, 'kiss3d = { path = "../vendor/kiss3d" }')
    vendors = vendor_files()
    declarations = tomllib.loads(manifest)['dependencies']
    compiled_marker = ('pub const BUILD: Option<(&str, &str)> = Some(('
                       + json.dumps(VARIANT) + ', ' + json.dumps(spec['collision']['sha256']) + '));\n').encode()
    for name in ('nexus3d','nexus_viewer3d'):
        dep=declarations[name]
        if dep['git'] != spec['upstream'] or dep['rev'] != spec['revision']:
            raise ValueError('Main runtime dependency differs from explicit source lock: '+name)
        old = f'{name} = {{ git = "{dep["git"]}", rev = "{dep["rev"]}"'
        if manifest.count(old) != 1:
            raise ValueError('Cannot bind the pinned dependency '+name)
        manifest = manifest.replace(old, f'{name} = {{ path = "{relative}/crates/{name}"')
    if not directory.exists():
        with publish_staging_directory(CACHE, prefix='host-') as stage:
            for original in (CRATE, GRID):
                dest = stage / original.name
                shutil.copytree(original/'src',dest/'src')
                shutil.copyfile(original/'Cargo.toml',dest/'Cargo.toml')
            for original in vendors:
                destination = stage/'vendor/kiss3d'/original.relative_to(ROOT/'vendor/kiss3d')
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(original, destination)
            host = stage / CRATE.name
            (host/'src/compiled_physics.rs').write_bytes(compiled_marker)
            (host/'Cargo.toml').write_text(manifest,encoding='utf-8',newline='\n')
            (stage/GRID.name/'Cargo.toml').write_text(grid_manifest,encoding='utf-8',newline='\n')
            shutil.copyfile(CARGO_LOCK,host/'Cargo.lock')
            stage.rename(directory)
    host=directory/CRATE.name
    if (sha(host/'Cargo.lock') != sha(CARGO_LOCK) or (host/'Cargo.toml').read_text(encoding='utf-8')!=manifest
            or (directory/GRID.name/'Cargo.toml').read_text(encoding='utf-8')!=grid_manifest):
        raise ValueError('Staged contact manifests differ from the locked build')
    for original in (CRATE,GRID):
        copied=directory/original.name/'src'
        expected={p.relative_to(original/'src'):sha(p) for p in (original/'src').rglob('*') if p.is_file()}
        if original == CRATE:
            expected[Path('compiled_physics.rs')]=hashlib.sha256(compiled_marker).hexdigest()
        actual={p.relative_to(copied):sha(p) for p in copied.rglob('*') if p.is_file()}
        if actual!=expected:
            raise ValueError('Cached host sources changed for '+original.name)
    copied_vendor = directory/'vendor/kiss3d'
    expected = {path.relative_to(ROOT/'vendor/kiss3d'):sha(path) for path in vendors}
    actual = {path.relative_to(copied_vendor):sha(path) for path in copied_vendor.rglob('*') if path.is_file()}
    if actual != expected:
        raise ValueError('Cached contact renderer sources changed')
    return host


def check_resolved_packages(metadata, kernel, spec):
    packages=metadata['packages']
    nexus=[p for p in packages if p['name'] in {
        'nexus3d','nexus_viewer3d','nexus_rbd3d','nexus_rbd_shaders3d','nexus_mpm3d','nexus_mpm_shaders3d'}]
    if len(nexus)!=6 or any(p['source'] is not None or
            Path(p['manifest_path']).resolve() != (kernel/'crates'/p['name']/'Cargo.toml').resolve() for p in nexus):
        raise ValueError('Six Nexus crates must resolve from the same patched tree')
    hull, = [p for p in packages if p['name']=='parry3d-f64']
    if hull['version']!=spec['host_hull']['version']:
        raise ValueError('Unexpected host hull implementation')
    for p in nexus:
        uses_hull=any(d['name']=='parry3d-f64' for d in p['dependencies'])
        if uses_hull != (p['name']=='nexus_rbd3d'):
            raise ValueError('The f64 hull dependency must be host-only')
    naga, = [p for p in packages if p['name']=='naga']
    if naga['version']!=spec['naga']:
        raise ValueError('Offline validation must use the locked wgpu Naga')
    return {p['name']:p['id'] for p in nexus}


def build_locked(environment=None):
    with lock('native-contact-build'):
        if current():
            return
        spec=source_lock()
        initial=fingerprint()
        env=rust_build_env(ROOT,environment)
        kernel=prepare_kernel(spec,env)
        host=stage_host(kernel,initial,spec)
        ensure_rust_toolchain(ROOT, host)
        env['CARGO_TARGET_DIR']=str(TARGET)
        cargo=['mise','exec','--','cargo']
        # KhalBuilder invokes cargo-gpu itself, without an inner --locked option.
        # Resolve its workspace under --locked first and verify the exact bytes again after compilation.
        subprocess.run(cargo+['tree','--locked','--manifest-path',str(kernel/'Cargo.toml'),
                              '-p','nexus_rbd_shaders3d','-p','nexus_mpm_shaders3d'],
                       cwd=ROOT,env=env,stdout=subprocess.DEVNULL,check=True)
        flags=['--locked','--manifest-path',str(host/'Cargo.toml')]
        platform_features=['--features','metal'] if sys.platform=='darwin' else []
        meta=json.loads(subprocess.check_output(cargo+['metadata','--format-version','1',*flags,*platform_features],cwd=ROOT,env=env))
        packages=check_resolved_packages(meta,kernel,spec)
        log=CACHE/'cargo-build.jsonl'
        print('Building the contact variant with the locked project dependencies.',flush=True)
        with log.open('wb') as out:
            subprocess.run(cargo+['build','--release','--message-format=json-render-diagnostics',*flags,*platform_features],
                           cwd=ROOT,env=env,stdout=out,check=True)
        built=None;shaders=None
        with log.open(encoding='utf-8') as records:
            for line in records:
                event=json.loads(line)
                if event['reason']=='build-script-executed' and event['package_id']==packages['nexus_rbd3d']:
                    shaders=Path(event['out_dir'])/'shaders-spirv'
                if event['reason']=='compiler-artifact' and event['target']['name']=='nexus-sim-runtime' and event.get('executable'):
                    built=Path(event['executable'])
        if built is None or shaders is None:
            raise RuntimeError('Cargo did not identify both the runtime executable and its RBD shader directory')
        attestation=json.loads(subprocess.check_output([str(built),'--attest-rbd',str(shaders),str(CARGO_LOCK)],timeout=120))
        count=spec['expected_rbd_modules']
        if attestation != {'accepted':count,'embedded_byte_equal':True,'cargo_lock_byte_equal':True,
                           'physics_build':required_physics_build()}:
            raise ValueError('Final runtime failed its locked Naga/embedded module attestation')
        verified_tree(kernel,spec)
        if sha(kernel/'Cargo.lock')!=sha(SHADER_LOCK):
            raise RuntimeError('Inner shader build changed the frozen workspace lock')
        if fingerprint()!=initial:
            raise RuntimeError('Project inputs changed during the contact build')
        modules={p.name:sha(p) for p in sorted(shaders.glob('*.spv'))}
        if len(modules)!=count:
            raise ValueError('Unexpected RBD shader inventory')
        module_set=hashlib.sha256(json.dumps(modules,sort_keys=True,separators=(',',':')).encode()).hexdigest()
        codegen=ROOT/'.cache/rust-gpu/codegen'/CARGO_GPU_VERSION.replace('.','_')
        backend,=[p for p in codegen.glob('*rustc_codegen_spirv.*') if p.suffix in ('.so','.dll','.dylib')]
        cargo_gpu=ROOT/'.cache/rust-sim-tools/bin'/('cargo-gpu.exe' if os.name=='nt' else 'cargo-gpu')
        record=dict(variant=VARIANT,source_fingerprint=initial,revision=spec['revision'],
            patched_tree=spec['patched_tree'],collision_patch_sha256=spec['collision']['sha256'],
            readback_patch_sha256=spec['readback']['sha256'],host_lock_sha256=sha(CARGO_LOCK),
            shader_workspace_lock_sha256=sha(SHADER_LOCK),module_set_sha256=module_set,
            matches_qualified_module_bytes=module_set==spec['qualified_rbd_module_set_sha256'],
            shader_toolchain=dict(cargo_gpu_version=CARGO_GPU_VERSION,cargo_gpu_sha256=sha(cargo_gpu),
                codegen_backend_sha256=sha(backend),codegen_lock_sha256=sha(codegen/'Cargo.lock'),
                rustc=subprocess.check_output(['mise','exec',f'rust@{SHADER_RUST_VERSION}','--','rustc','-vV'],cwd=ROOT,env=env,text=True).strip()),
            naga=spec['naga'],attestation=attestation,shader_modules=modules,
            shader_manifest_sha256=sha(shaders/'manifest.json'),executable_sha256=sha(built))
        if not record['matches_qualified_module_bytes']:
            evidence=CACHE/f'module-difference-{module_set}.json'
            evidence.write_text(json.dumps(record,sort_keys=True,indent=2),encoding='utf-8')
            raise RuntimeError(f'RBD shader bytes differ from the qualified collision variant; see {evidence}')
        OUTPUT.mkdir(parents=True,exist_ok=True)
        pending=EXE.with_suffix('.pending');shutil.copyfile(built,pending)
        if os.name!='nt':shutil.copymode(built,pending)
        pending.replace(EXE)
        pending=STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(record,sort_keys=True,indent=2)+'\n',encoding='utf-8')
        pending.replace(STAMP)
