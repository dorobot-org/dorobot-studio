"""Prepare the pinned official 23-axis G1 body only; no service or GPU is used.

Dex1/camera mounts and the twelve-action manipulation adapter are unqualified.
Never derive this body by locking/deleting joints from the historical G1 asset.
"""
from pathlib import Path
import hashlib
import json
import urllib.request
import xml.etree.ElementTree as ET
from robot_identity import checked_source

ROOT = Path(__file__).resolve().parents[2]
DECLARATION = ROOT/'data/robot_profiles/g1-23dof/sources.json'
OUTPUT = ROOT/'.cache/robot-profiles/g1-23dof'


def checked_file(path, expected):
    data = Path(path).read_bytes()
    if str(path).endswith('.urdf'):
        return checked_source(data, expected, 'G1 23-axis body')
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f'Pinned G1 23-axis asset differs: {path}')
    return data


def prepare():
    declaration = json.loads(DECLARATION.read_text(encoding='utf-8'))
    OUTPUT.mkdir(parents=True, exist_ok=True)
    for item in declaration['files']:
        path = (OUTPUT/item['path']).resolve()
        if not path.is_relative_to(OUTPUT.resolve()):
            raise ValueError('Asset path escapes G1 23-axis cache')
        if not path.is_file():
            local = ROOT/'data/g1_workbench'/item['path']
            if item['path'].endswith('.urdf'):
                data = (DECLARATION.parent/item['path']).read_bytes()
            elif local.is_file() and hashlib.sha256(local.read_bytes()).hexdigest() == item['sha256']:
                data = local.read_bytes()
            else:
                with urllib.request.urlopen(item['url'], timeout=60) as response:
                    data = response.read()
            if item['path'].endswith('.urdf'):
                checked_source(data, item['sha256'], 'G1 23-axis body')
            elif hashlib.sha256(data).hexdigest() != item['sha256']:
                raise ValueError(f'Downloaded G1 23-axis asset differs: {item["path"]}')
            path.parent.mkdir(parents=True, exist_ok=True)
            pending = path.with_suffix(path.suffix+'.pending')
            pending.write_bytes(data)
            pending.replace(path)
        checked_file(path, item['sha256'])
    urdf = OUTPUT/declaration['body_file']
    root = ET.fromstring(urdf.read_bytes())
    movable = [j for j in root.findall('joint') if j.get('type') != 'fixed']
    expected = declaration['body_joint_names']
    if [j.get('name') for j in movable] != expected or len(movable) != 23:
        raise ValueError('Official G1 23-axis topology differs from declaration')
    record = dict(schema='dorobot.g1-23-body-prepared.v1', source_revision=declaration['revision'],
                  body_file=declaration['body_file'], body_sha256=declaration['body_sha256'],
                  movable_joints=expected, body_geometry_ready=True, complete_assembly=False,
                  runnable=False, qualification=declaration['qualification'])
    (OUTPUT/'prepared.json').write_text(json.dumps(record, indent=2)+'\n', encoding='utf-8')
    return record


def geometry_ready():
    try:
        declaration = json.loads(DECLARATION.read_text(encoding='utf-8'))
        record = json.loads((OUTPUT/'prepared.json').read_text(encoding='utf-8'))
        if record['source_revision'] != declaration['revision'] or record['body_sha256'] != declaration['body_sha256']:
            return False
        return all(bool(checked_file(OUTPUT/item['path'], item['sha256'])) for item in declaration['files'])
    except (OSError, ValueError, KeyError, TypeError):
        return False


if __name__ == '__main__':
    print(json.dumps(prepare(), indent=2))
