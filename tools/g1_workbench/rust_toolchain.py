"""Project-local build tools for Nexus's pinned Rust-GPU shaders.

The host Rust version comes from mise.toml. Rust-GPU additionally requires its
own pinned nightly compiler, which cargo-gpu installs through mise's rustup.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

CARGO_GPU_VERSION = '0.10.0'
# Required by rustc_codegen_spirv 0.10.0's build.rs, separate from host Rust.
SHADER_RUST_VERSION = 'nightly-2026-07-03'


def rust_build_env(project_root, base=None):
    root = Path(project_root).resolve()
    env = dict(os.environ if base is None else base)
    temporary = root / '.cache/tmp/rust-runtime'
    cargo_home = root / '.cache/cargo-rust-sim'
    tools_bin = root / '.cache/rust-sim-tools/bin'
    for directory in (temporary, cargo_home, tools_bin):
        directory.mkdir(parents=True, exist_ok=True)
    env.update(CARGO_HOME=str(cargo_home), CARGO_TARGET_DIR=str(root / 'target/rust-sim'),
               TEMP=str(temporary), TMP=str(temporary), TMPDIR=str(temporary),
               XDG_CACHE_HOME=str(root / '.cache'))
    env['PATH'] = str(tools_bin) + os.pathsep + env.get('PATH', '')
    return env


def _run(command, root, env, log_name):
    log = root / '.cache/tmp/rust-runtime' / log_name
    with log.open('w', encoding='utf-8') as output:
        result = subprocess.run(command, cwd=root, env=env, stdout=output,
                                stderr=subprocess.STDOUT, check=False)
    if result.returncode:
        tail = '\n'.join(log.read_text(encoding='utf-8', errors='replace').splitlines()[-30:])
        raise RuntimeError(f'Rust build tool command failed ({result.returncode}); {log}\n{tail}')


def _prepare_gpu_cache(root, env):
    # cargo-gpu 0.10 uses directories::BaseDirs, with no cache-path option.
    # Linux honors XDG_CACHE_HOME. Windows uses a Known Folder API and needs
    # a junction; the junction contains no data outside this project.
    shared = env.get('DOROBOT_RUSTGPU_COMPILER_CACHE_ROOT')
    if shared is not None:
        target = Path(shared)
        if not shared or not target.is_absolute() or not target.is_dir():
            raise RuntimeError('Explicit Rust-GPU compiler cache must be an existing absolute directory')
        target = target.resolve(strict=True)
        codegen = target / 'codegen' / CARGO_GPU_VERSION.replace('.', '_')
        try:
            manifest = tomllib.loads((codegen / 'Cargo.toml').read_text(encoding='utf-8'))
            locked = tomllib.loads((codegen / 'Cargo.lock').read_text(encoding='utf-8'))
            dependency = manifest['dependencies']['spirv-builder']
            valid = (dependency['package'] == 'rustc_codegen_spirv'
                     and dependency['version'].lstrip('=') == CARGO_GPU_VERSION
                     and any(package['name'] == 'rustc_codegen_spirv' and package['version'] == CARGO_GPU_VERSION
                             for package in locked['package'])
                     and (codegen / 'rustc_codegen_spirv.dll').is_file()
                     and (codegen / 'rustc_codegen_spirv.dll').stat().st_size > 0)
        except (OSError, ValueError, KeyError, TypeError):
            valid = False
        if not valid:
            raise RuntimeError(f'Explicit Rust-GPU compiler cache must contain the prepared {CARGO_GPU_VERSION} compiler and matching manifest/lock')
        if os.name != 'nt':
            raise RuntimeError('Explicit shared Rust-GPU compiler cache is currently supported only on Windows')
    else:
        target = root / '.cache/rust-gpu'
        target.mkdir(parents=True, exist_ok=True)
    if os.name == 'nt':
        local = env.get('LOCALAPPDATA')
        if not local:
            raise RuntimeError('LOCALAPPDATA is required to locate the Rust-GPU compiler cache')
        cache = Path(local) / 'rust-gpu'
        if shared is not None and not os.path.lexists(cache):
            raise RuntimeError('Explicit shared compiler cache requires an existing Windows cache link; no link will be created')
        if os.path.lexists(cache):
            if cache.resolve() != target.resolve():
                raise RuntimeError(f'Existing Rust-GPU cache {cache} points outside this project; '
                                   'preserve it and select a project cache before setup')
        else:
            # Values are literal PowerShell strings, never shell-expanded paths.
            quote = lambda value: "'" + str(value).replace("'", "''") + "'"
            script = ("$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path " + quote(cache)
                      + ' -Target ' + quote(target) + ' | Out-Null')
            ps_env = dict(env)
            ps_env.pop('PSModulePath', None)
            subprocess.run(['powershell', '-NoProfile', '-NonInteractive', '-Command', script],
                           cwd=root, env=ps_env, check=True)
    elif sys.platform == 'darwin':
        # macOS's fixed cache location is managed by the platform setup workflow.
        home = Path(env['HOME']) if env.get('HOME') else Path.home()
        cache = home / 'Library/Caches/rust-gpu'
        if not os.path.lexists(cache):
            cache.parent.mkdir(parents=True, exist_ok=True)
            cache.symlink_to(target, target_is_directory=True)
        elif cache.resolve() != target.resolve():
            raise RuntimeError(f'Existing Rust-GPU cache {cache} belongs to another location')


def ensure_rust_toolchain(project_root, shader_crate=None):
    """Install cargo-gpu, then optionally compile its pinned shader backend.

    This performs finite build work only; it never launches the runtime.
    """
    root = Path(project_root).resolve()
    if not shutil.which('mise'):
        raise RuntimeError('mise is not installed or is not available on PATH')
    env = rust_build_env(root)
    executable = root / '.cache/rust-sim-tools/bin' / ('cargo-gpu.exe' if os.name == 'nt' else 'cargo-gpu')
    version = subprocess.run([str(executable), '--version'], env=env, capture_output=True,
                             text=True, check=False) if executable.is_file() else None
    if not version or version.returncode or not version.stdout.startswith(f'cargo-gpu {CARGO_GPU_VERSION} '):
        _run(['mise', 'exec', '--', 'cargo', 'install', 'cargo-gpu', '--version',
              CARGO_GPU_VERSION, '--locked', '--no-default-features', '--root',
              str(root / '.cache/rust-sim-tools'), '--target-dir', str(root / 'target/cargo-gpu')],
             root, env, 'cargo-gpu-install.log')
    _prepare_gpu_cache(root, env)
    if shader_crate is not None:
        _run(['mise', 'install', f'rust@{SHADER_RUST_VERSION}'],
             root, env, 'nightly-install.log')
        # cargo-gpu adds rust-src/rustc-dev/llvm-tools to this mise-installed
        # compiler using rustup, as required by its upstream installation API.
        _run(['mise', 'exec', '--', 'cargo', 'gpu', 'install', '--shader-crate',
              str(Path(shader_crate).resolve()), '--auto-install-rust-toolchain'],
             root, env, 'cargo-gpu-codegen.log')
    return env
