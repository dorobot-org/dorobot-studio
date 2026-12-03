"""Prepare optional legacy G1 mounts from pinned original external STEP bytes.

The source license is unconfirmed: neither STEP nor derivative meshes are
mirrored in Git/HF. Only explicit preparation fetches the publisher URL.
"""
from importlib.metadata import PackageNotFoundError, version
import os
from pathlib import Path

from artifact_staging import publish_staging_directory
from local_paths import io_path
from studio_asset_download import _download
from studio_model_download import _no_links, _open, _path, _state

ROOT = Path(__file__).resolve().parents[2]
URL = 'https://drive.google.com/uc?export=download&id=1YmQHXSf-elHDRNwJMGQlAI7aqd9TGmN5'
OCP_VERSION = '7.8.1.1.post1'
_SOURCE = dict(relative='data/g1_workbench/sources/dex1_d405_mount.step', bytes=921868,
               sha256='72fcb32dab397a27a2fe6681d85cd99651fe48fc5550db22063dffb18d9009de')
_FILES = [dict(relative='data/g1_workbench/meshes/dex1_d405_mount_0.stl', bytes=356084,
               sha256='81f05827f7263726cc626de933c2e148a89a75b6371449d851fc2f9e22163b51'),
          dict(relative='data/g1_workbench/meshes/dex1_d405_mount_1.stl', bytes=172084,
               sha256='d3d63b0d2a743beda261d5d0957682c48521a7903c0e1da08244e86fab921732')]


def prepare_bracket(project=ROOT, *, opener=None):
    root = io_path(project)
    _no_links(root, Path(root.anchor))
    root = root.resolve(strict=True)
    source = dict(_SOURCE, path=_path(root, _SOURCE['relative']))
    files = [dict(item, path=_path(root, item['relative'])) for item in _FILES]
    states = [_state(item) for item in files]
    if _state(source) == 'conflict' or 'conflict' in states:
        raise ValueError('Legacy bracket differs from pinned bytes; preserving existing files')
    if all(state == 'verified' for state in states):
        return dict(ready=True, files=[item['relative'] for item in files])
    try:
        actual_version = version('cadquery-ocp')
    except PackageNotFoundError:
        raise ValueError('Prepare the isolated legacy bracket environment from requirements-legacy-bracket.txt') from None
    if actual_version != OCP_VERSION:
        raise ValueError('Legacy bracket reproduction requires isolated cadquery-ocp==' + OCP_VERSION)
    from OCP.STEPControl import STEPControl_Reader
    from OCP.IFSelect import IFSelect_RetDone
    from OCP.StlAPI import StlAPI_Writer
    from OCP.BRepMesh import BRepMesh_IncrementalMesh
    from OCP.TopExp import TopExp_Explorer
    from OCP.TopAbs import TopAbs_SOLID
    if _state(source) == 'missing':
        _download(root, source, URL, opener or _open)
    stage_parent = _path(root, '.cache/robotics-bracket-prepare')
    stage_parent.mkdir(parents=True, exist_ok=True)
    with publish_staging_directory(stage_parent, prefix='.bracket-') as stage:
        reader = STEPControl_Reader()
        if reader.ReadFile(str(source['path'])) != IFSelect_RetDone:
            raise ValueError('Invalid pinned external bracket STEP')
        reader.TransferRoots()
        iterator = TopExp_Explorer(reader.OneShape(), TopAbs_SOLID)
        generated = []
        while iterator.More():
            if len(generated) >= len(files):
                raise ValueError('External STEP contains unexpected extra solids')
            shape = iterator.Current()
            BRepMesh_IncrementalMesh(shape, .1)
            pending = stage / ('mount-' + str(len(generated)) + '.stl')
            writer = StlAPI_Writer()
            writer.ASCIIMode = False
            if not writer.Write(shape, str(pending)):
                raise ValueError('Legacy bracket tessellation failed')
            if _state(dict(files[len(generated)], path=pending)) != 'verified':
                raise ValueError('Legacy bracket tessellation differs from the pinned mesh SHA256')
            generated.append(pending)
            iterator.Next()
        if len(generated) != len(files):
            raise ValueError('Expected exactly the bracket and retaining ring')
        for item, pending in zip(files, generated):
            target = _path(root, item['relative'])
            target.parent.mkdir(parents=True, exist_ok=True)
            try:
                os.link(pending, target)
            except FileExistsError:
                if _state(dict(item, path=target)) != 'verified':
                    raise ValueError('A different bracket mesh appeared; refusing to replace it')
    return dict(ready=True, files=[item['relative'] for item in files])


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--project', type=Path, default=ROOT)
    print(prepare_bracket(parser.parse_args().project))
