"""Build the 23-hinge profile in independent, pinned Zealot and Nexus trees."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

import zealot_stack as base

SOURCE = Path(__file__).resolve().with_name('zealot-walk23')
DATA = base.ROOT / 'data/zealot_walk23'
STAMP = base.STACK / 'walk23-build.json'
NAMES = {kind: 'dorobot_walk23_' + kind for kind in ('worker', 'train', 'eval')}
NATIVE_ASSETS = ('profile.json', 'g1-23-import.json', 'g1-23-zealot.xml', 'source-foot-spheres.json',
                 'torque-contract.json', 'walk23-reference.json')


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def source_digest(path):
    return hashlib.sha256(Path(path).read_bytes().replace(b'\r\n', b'\n')).hexdigest()


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def source_lock():
    spec = base.specification()
    patches = [base.SPEC.parent / item['file'] for item in spec['patches']]
    native = [*SOURCE.glob('*.rs'), *SOURCE.glob('patches/*.patch')]
    files = {p.relative_to(base.ROOT).as_posix(): source_digest(p)
             for p in [base.SPEC, *patches, *native, Path(__file__)]}
    expected = json.loads((DATA / 'profile.json').read_bytes())['inputs']
    if any(sha(DATA / k) != value for k, value in expected.items()):
        raise ValueError('Walk23 physical asset differs from the frozen profile')
    assets = {name: sha(DATA / name) for name in NATIVE_ASSETS}
    return dict(repos={r['directory']: r['commit'] for r in spec['repos']},
                files=files, assets=assets, features=spec['features'])


def paths(lock):
    core = digest([lock['repos']['nexus'], source_digest(SOURCE / 'patches/nexus-host.patch')])
    return (base.STACK / ('walk23-zealot-' + digest(lock)[:12]),
            base.STACK / ('walk23-nexus-' + core[:12]))


def executable(kind):
    return base.TARGET / 'release' / (NAMES[kind] + ('.exe' if os.name == 'nt' else ''))


def runtime_environment(seed, evaluation=True):
    if type(seed) != int or not 0 <= seed <= 2**32 - 1:
        raise ValueError('Walk23 requires an unsigned 32-bit scenario seed')
    if not evaluation and seed != 231129:
        raise ValueError('This native training profile fixes seed 231129')
    env = {k:v for k,v in base.build_environment().items()
           if not k.startswith(('DOROBOT_', 'BIPED_', 'NEXUS_', 'KHAL_', 'CUDA_OXIDE_'))}
    profile = json.loads((DATA / 'profile.json').read_bytes())
    env.update(profile['profile'])
    env.update(BIPED_DRIVE_SEED=str(seed), BIPED_MJCF=str(DATA / 'g1-23-zealot.xml'),
               WALK_PACKAGE_ID=profile['checkpoint_tag'])
    if evaluation:
        env['DOROBOT_23_HELDOUT'] = '1'
    return env


def tree_state(path):
    patch = subprocess.check_output(['git', 'diff', '--no-ext-diff', '--binary', 'HEAD'], cwd=path)
    names = subprocess.check_output(['git', 'ls-files', '--others', '--exclude-standard', '-z'], cwd=path)
    return dict(commit=base.run(['git','rev-parse','HEAD'], cwd=path, capture=True),
                patch=hashlib.sha256(patch).hexdigest(),
                generated={s.decode():sha(path / s.decode()) for s in names.split(b'\0') if s})


def prepare_one(kind, target, lock, core_dir):
    record = target.with_suffix('.tree.json')
    if target.exists():
        if not record.is_file() or tree_state(target) != json.loads(record.read_bytes()):
            raise ValueError(f'Walk23 source tree changed outside the preparation step: {target}')
        return
    base.run(['git', 'clone', '--local', '--no-checkout', str(base.STACK / kind), str(target)], capture=True)
    base.run(['git','config','core.autocrlf','false'], cwd=target)
    base.run(['git','checkout','--detach',lock['repos'][kind]], cwd=target, capture=True)
    for patch in base.specification()['patches']:
        if patch['directory'] == kind:
            base.run(['git','apply','--whitespace=nowarn', str(base.SPEC.parent / patch['file'])], cwd=target, capture=True)
    patch = 'zealot-task.patch' if kind == 'zealot' else 'nexus-host.patch'
    base.run(['git','apply','--whitespace=nowarn',str(SOURCE / 'patches' / patch)], cwd=target, capture=True)
    if kind == 'zealot':
        manifest = target / 'Cargo.toml'
        text = manifest.read_text(encoding='utf-8')
        if text.count('../walk23-nexus/') != 1:
            raise ValueError('Isolated native dependency path is ambiguous')
        manifest.write_bytes(text.replace('../walk23-nexus/', '../'+core_dir.name+'/').encode())
        for p in SOURCE.glob('*.rs'):
            dest = (target / 'src/bin' / (NAMES[p.stem]+'.rs') if p.stem in ('eval','worker')
                    else target / 'src/biped' / p.name)
            shutil.copyfile(p, dest)
        for name in NATIVE_ASSETS:
            shutil.copyfile(DATA / name, target / 'src/biped' / name)
    record.write_text(json.dumps(tree_state(target), indent=2)+'\n', encoding='utf-8')


def current():
    try:
        value = json.loads(STAMP.read_bytes())
        lock = source_lock()
        trees = paths(lock)
        return (lock == value['source'] and all(tree_state(tree) == value['trees'][tree.name] for tree in trees)
                and set(value['artifacts']) == set(NAMES)
                and all(sha(executable(k)) == h for k,h in value['artifacts'].items())
                and value['shared'] == base.source_identity())
    except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError):
        return False


def setup(*, sources_only=False):
    from manage import lock as process_lock
    with process_lock('zealot-setup'):
        base.prepare_sources()
        source = source_lock()
        repo, core = paths(source)
        prepare_one('nexus', core, source, core)
        prepare_one('zealot', repo, source, core)
        if sources_only:
            return source
        if current():
            return json.loads(STAMP.read_bytes())
        from rust_toolchain import ensure_rust_toolchain
        ensure_rust_toolchain(base.ROOT, shader_crate=base.STACK/'nexus/crates/nexus_rbd_shaders3d')
        env = runtime_environment(231129, evaluation=False)
        cmd = [shutil.which('mise'), 'exec', '--', 'cargo', 'build', '--release', '--locked',
               '--manifest-path', str(repo/'Cargo.toml'), '--features', ' '.join(source['features'])]
        for name in NAMES.values():
            cmd.extend(['--bin', name])
        log = base.WORK / 'walk23-build.log'
        print(f'Building 23-hinge native profile. {log}', flush=True)
        started = time.monotonic()
        with log.open('wb') as f:
            result = subprocess.run(cmd, cwd=repo, env=env, stdout=f, stderr=subprocess.STDOUT)
        if result.returncode:
            raise RuntimeError(log.read_text(encoding='utf-8', errors='replace')[-5000:])
        value = dict(schema='dorobot.zealot-walk23-build.v2', source=source,
                     trees={p.name:tree_state(p) for p in (repo, core)}, shared=base.source_identity(),
                     artifacts={k:sha(executable(k)) for k in NAMES},
                     build_seconds=time.monotonic()-started)
        pending = STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(value, indent=2)+'\n', encoding='utf-8')
        pending.replace(STAMP)
        return value
