"""Pinned, project-local Zealot source/build setup; never starts a service.

The author's setup script is preserved. The workbench calls this implementation
through manage.py, on every platform, with no dependency on the GOSIM checkout.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
SPEC = Path(__file__).with_name('zealot-stack.json')
STACK = ROOT / '.cache/zealot-stack'
WORK = ROOT / 'tmp/zealot-backend'
TARGET = ROOT / 'target/zealot'
STAMP = STACK / 'build.json'


def specification():
    value = json.loads(SPEC.read_text(encoding='utf-8'))
    if value.get('schema') != 'dorobot.zealot-stack.v1':
        raise ValueError('Unsupported Zealot stack specification')
    names = set()
    for repo in value['repos']:
        name = repo['directory']
        if not re.fullmatch(r'[a-z][a-z0-9-]*', name) or name in names:
            raise ValueError('Invalid or duplicate Zealot checkout name')
        names.add(name)
        if not re.fullmatch(r'[0-9a-f]{40}', repo['commit']):
            raise ValueError('Zealot dependencies require full immutable commits')
        if not re.fullmatch(r'https://github.com/[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+\.git', repo['url']):
            raise ValueError('Zealot source URL must be a public GitHub HTTPS repository')
    return value


def run(command, *, cwd=ROOT, env=None, capture=False, timeout=180):
    result = subprocess.run(command, cwd=cwd, env=env, text=True,
                            encoding='utf-8', errors='replace',
                            stdout=subprocess.PIPE if capture else None,
                            stderr=subprocess.PIPE if capture else None,
                            timeout=timeout, check=False)
    if result.returncode:
        detail = (result.stderr or result.stdout or '')[-6000:]
        raise RuntimeError(f'Zealot command failed ({result.returncode}): {command[0]}\n{detail}')
    return result.stdout.strip() if capture else result


def build_environment():
    from rust_toolchain import rust_build_env
    env = rust_build_env(ROOT)
    temporary = WORK / 'temp'
    temporary.mkdir(parents=True, exist_ok=True)
    env.update(CARGO_TARGET_DIR=str(TARGET), TMP=str(temporary), TEMP=str(temporary),
               TMPDIR=str(temporary), GIT_TERMINAL_PROMPT='0', CARGO_TERM_COLOR='never')
    env.pop('KHAL_SKIP_SPIRV', None)
    return env


def prepare_sources():
    if not shutil.which('mise'):
        raise RuntimeError('mise is required for Zealot setup')
    spec = specification()
    STACK.mkdir(parents=True, exist_ok=True)
    WORK.mkdir(parents=True, exist_ok=True)
    env = build_environment()
    for repo in spec['repos']:
        destination = STACK / repo['directory']
        if not destination.exists():
            print(f'Preparing {repo["directory"]} @ {repo["commit"][:12]}', flush=True)
            run(['git', 'clone', '--filter=blob:none', '--no-checkout', repo['url'], str(destination)], env=env)
            try:
                run(['git', 'cat-file', '-e', repo['commit'] + '^{commit}'], cwd=destination, env=env, capture=True)
            except RuntimeError:
                run(['git', 'fetch', 'origin', repo['commit']], cwd=destination, env=env)
            run(['git', 'checkout', '--detach', repo['commit']], cwd=destination, env=env)
        if destination.resolve().parent != STACK.resolve():
            raise ValueError('Zealot checkout resolves outside the owned source directory')
        actual_url = run(['git', 'remote', 'get-url', 'origin'], cwd=destination, env=env, capture=True)
        actual_commit = run(['git', 'rev-parse', 'HEAD'], cwd=destination, env=env, capture=True)
        if actual_url != repo['url'] or actual_commit != repo['commit']:
            raise RuntimeError(f'Existing {destination} differs from the source lock; preserve and inspect it')
    for item in spec.get('patches', []):
        if item['directory'] not in {repo['directory'] for repo in spec['repos']}:
            raise ValueError('Patch targets an unlocked Zealot checkout')
        patch = (SPEC.parent / item['file']).resolve(strict=True)
        if not patch.is_relative_to(SPEC.parent.resolve()):
            raise ValueError('Zealot patch resolves outside the maintained adapter sources')
        directory = STACK / item['directory']
        check = subprocess.run(['git', 'apply', '--check', str(patch)], cwd=directory,
                               env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if check.returncode == 0:
            run(['git', 'apply', str(patch)], cwd=directory, env=env)
        else:
            reverse = subprocess.run(['git', 'apply', '--reverse', '--check', str(patch)], cwd=directory,
                                     env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if reverse.returncode:
                raise RuntimeError(f'Zealot source patch does not match: {patch.name}; preserve the checkout')
    generated_record = STACK / 'generated.json'
    previous = json.loads(generated_record.read_text(encoding='utf-8')) if generated_record.exists() else {}
    generated = {}
    for item in spec.get('generated', []):
        if item['directory'] not in {repo['directory'] for repo in spec['repos']}:
            raise ValueError('Generated adapter targets an unlocked checkout')
        source = (SPEC.parent / item['source']).resolve(strict=True)
        destination = (STACK / item['directory'] / item['destination']).resolve()
        if not source.is_relative_to(SPEC.parent.resolve()) or not destination.is_relative_to((STACK / item['directory']).resolve()):
            raise ValueError('Generated adapter escapes its owned source directories')
        key = destination.relative_to(STACK).as_posix()
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        if destination.exists():
            actual = hashlib.sha256(destination.read_bytes()).hexdigest()
            if actual not in (digest, previous.get(key)):
                raise RuntimeError(f'Generated adapter was edited outside its maintained source: {destination}')
        destination.write_bytes(source.read_bytes())
        generated[key] = digest
    generated_record.write_text(json.dumps(generated, indent=2) + '\n', encoding='utf-8')
    return spec


def source_identity(spec=None):
    spec = spec or specification()
    repos = []
    for repo in spec['repos']:
        directory = STACK / repo['directory']
        actual = run(['git', 'rev-parse', 'HEAD'], cwd=directory, capture=True)
        if actual != repo['commit']:
            raise RuntimeError(f'Stale Zealot source: {repo["directory"]}')
        changes = run(['git', 'diff', '--binary', 'HEAD'], cwd=directory, capture=True)
        untracked = run(['git', 'ls-files', '--others', '--exclude-standard'], cwd=directory, capture=True)
        extras = {}
        for name in untracked.splitlines():
            path = directory / name
            if path.is_file():
                if not path.resolve().is_relative_to(directory.resolve()):
                    raise ValueError('Zealot source file resolves outside its checkout')
                extras[name] = hashlib.sha256(path.read_bytes()).hexdigest()
        repos.append(dict(directory=repo['directory'], commit=actual,
                          diff_sha256=hashlib.sha256(changes.encode()).hexdigest(), untracked=extras))
    lock = STACK / 'zealot/Cargo.lock'
    return dict(spec_sha256=hashlib.sha256(SPEC.read_bytes()).hexdigest(), repos=repos,
                generated={item['source']: hashlib.sha256((SPEC.parent / item['source']).read_bytes()).hexdigest()
                           for item in spec.get('generated', [])},
                patches={item['file']: hashlib.sha256((SPEC.parent / item['file']).read_bytes()).hexdigest()
                         for item in spec.get('patches', [])},
                cargo_lock_sha256=hashlib.sha256(lock.read_bytes()).hexdigest() if lock.exists() else None,
                platform=sys.platform, features=spec['features'])


def executable(name):
    if name not in specification()['binaries']:
        raise ValueError('Unknown Zealot entry')
    return TARGET / 'release' / (name + ('.exe' if os.name == 'nt' else ''))


def current():
    try:
        record = json.loads(STAMP.read_text(encoding='utf-8'))
        return (record['source'] == source_identity()
                and all(executable(name).is_file() and hashlib.sha256(executable(name).read_bytes()).hexdigest() == digest
                        for name, digest in record['artifacts'].items())
                and set(record['artifacts']) == set(specification()['binaries']))
    except (OSError, ValueError, KeyError, RuntimeError):
        return False


def setup(*, sources_only=False):
    from manage import lock
    with lock('zealot-setup'):
        spec = prepare_sources()
        if sources_only:
            print(json.dumps(dict(phase='sources-ready', source=source_identity(spec)), indent=2))
            return
        if current():
            print('Pinned Zealot binaries already match this source and platform.')
            return
        from rust_toolchain import ensure_rust_toolchain
        # A clean machine has neither the pinned shader nightly nor its
        # rust-gpu codegen backend. Prepare both explicitly before Cargo's
        # non-interactive build scripts would try to prompt for installation.
        ensure_rust_toolchain(ROOT, shader_crate=STACK/'nexus/crates/nexus_rbd_shaders3d')
        env = build_environment()
        command = [shutil.which('mise'), 'exec', '--', 'cargo', 'build', '--release',
                   '--manifest-path', str(STACK / 'zealot/Cargo.toml'),
                   '--features', ' '.join(spec['features'])]
        for name in spec['binaries']:
            command.extend(['--bin', name])
        # A first resolution uses the upstream lock if present. Later invocations
        # lock the resolved, recorded dependency graph rather than updating it.
        if (STACK / 'zealot/Cargo.lock').is_file():
            command.append('--locked')
        log = WORK / 'build.log'
        print(f'Building pinned Zealot. Log: {log}', flush=True)
        started = time.time()
        with log.open('w', encoding='utf-8') as output:
            result = subprocess.run(command, cwd=STACK / 'zealot', env=env,
                                    stdout=output, stderr=subprocess.STDOUT, check=False)
        if result.returncode:
            tail = '\n'.join(log.read_text(encoding='utf-8', errors='replace').splitlines()[-45:])
            raise RuntimeError(f'Zealot build failed ({result.returncode}); {log}\n{tail}')
        value = dict(schema='dorobot.zealot-build.v1', source=source_identity(spec),
                     build_seconds=time.time() - started,
                     artifacts={name: hashlib.sha256(executable(name).read_bytes()).hexdigest()
                                for name in spec['binaries']})
        pending = STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(value, indent=2) + '\n', encoding='utf-8')
        pending.replace(STAMP)
        print(f'Zealot build ready: {STAMP}', flush=True)
