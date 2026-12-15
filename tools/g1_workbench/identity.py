"""Version and ownership identity, available even while the engine is loading."""
import hashlib
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = 'dorobot.g1-runtime.v1'


def physics_backend_preference():
    return os.environ.get('G1_NEXUS_BACKEND') or ('metal' if sys.platform=='darwin' else 'webgpu')


def source_revision():
    digest = hashlib.sha256()
    from presentation_native import source_files
    simulation=ROOT/'crates/nexus-sim-runtime'
    sources=[*Path(__file__).parent.glob('*.py'),*source_files(),simulation/'Cargo.toml',simulation/'Cargo.lock',
             *(simulation/'src').rglob('*.rs'),ROOT/'data/g1_workbench/g1_workbench.urdf',ROOT/'data/g1_workbench/assembly.json',
             ROOT/'data/g1_workbench/materials/materials.json',*(ROOT/'data/g1_workbench/scenes').glob('*.json')]
    for path in sorted(source for source in sources if source.is_file()):
        digest.update(path.relative_to(ROOT).as_posix().encode())
        digest.update(path.read_bytes())
    return digest.hexdigest()


def runtime_identity(data_root):
    return dict(schema=SCHEMA, project_root=str(ROOT), data_root=str(Path(data_root).resolve()),
                source_revision=source_revision(), platform=sys.platform,
                render_context='nexus-headless',physics_backend=physics_backend_preference(),
                graphics=os.environ.get('G1_GRAPHICS','auto'),
                executable=str(Path(sys.executable).absolute()), pid=os.getpid())
