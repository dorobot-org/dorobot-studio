"""Pure metadata for the pinned reference robot; distinct from the assembly."""
import hashlib
import json
from pathlib import Path
import xml.etree.ElementTree as ET

import zealot_stack as stack

BACKEND = 'zealot-nexus'
CONTRACT = 'dorobot.zealot-g1-reference25.v1'
RUNNER = 'zealot-g1-reference25'
ASSET = 'assets/robots/unitree_g1_29dof.xml'
FIXED_VISUALS = ('pelvis_contour_link','logo_link','head_link','d435_link','mid360_link')
WELDED_WRISTS = tuple(f'{side}_wrist_{axis}_joint' for side in ('left','right') for axis in ('pitch','yaw'))


def visual_owners(document,physical_names):
    """Only explicit fixed/welded visuals may follow measured parent bodies."""
    owners={name:name for name in physical_names}
    joints={j.find('child').get('link'):j for j in document.findall('joint')}
    selected=set(FIXED_VISUALS)
    selected.update(j.find('child').get('link') for j in document.findall('joint') if j.get('name') in WELDED_WRISTS)
    pending=set(selected)
    while pending:
        changed=False
        for child in list(pending):
            joint=joints.get(child)
            if joint is None:raise ValueError('Missing fixed reference visual joint')
            parent=joint.find('parent').get('link')
            if parent not in owners:continue
            if joint.get('type')!='fixed' and joint.get('name') not in WELDED_WRISTS:
                raise ValueError('Reference visual attachment introduces an unmeasured active joint')
            owners[child]=owners[parent];pending.remove(child);changed=True
        if not changed:raise ValueError('Fixed reference visual bindings are disconnected')
    return owners


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def source_lock():
    """Platform-independent identity, including maintained compatibility patches."""
    spec = stack.specification()
    files = [stack.SPEC]
    files += [stack.SPEC.parent / item['file'] for item in spec.get('patches', [])]
    files += [stack.SPEC.parent / item['source'] for item in spec.get('generated', [])]
    return {p.relative_to(stack.SPEC.parent).as_posix():
            hashlib.sha256(p.read_bytes().replace(b'\r\n',b'\n')).hexdigest() for p in files}


def reference_identity():
    spec = stack.specification()
    from assets import ASSETS
    urdf = ASSETS/'g1_workbench.urdf'
    names={b.get('name') for b in ET.parse(stack.STACK/'zealot'/ASSET).iter('body')}
    document=ET.parse(urdf)
    owners=visual_owners(document,names)
    visuals={'urdf':hashlib.sha256(urdf.read_bytes().replace(b'\r\n',b'\n')).hexdigest()}
    for link in document.findall('link'):
        if link.get('name') not in owners:continue
        for mesh in link.findall('visual/geometry/mesh'):
            name=mesh.get('filename');path=(ASSETS/name).resolve(strict=True)
            if not path.is_relative_to(ASSETS.resolve()):raise ValueError('Reference visual mesh escaped its asset root')
            visuals[name]=sha256(path)
    return dict(backend=BACKEND, source_lock=source_lock(),
        engine=dict(id='haixuanTao.nexus', commit=next(r['commit'] for r in spec['repos'] if r['directory']=='nexus')),
        robot=dict(id='zealot-g1-reference25', asset=ASSET,
                   sha256=hashlib.sha256((stack.STACK/'zealot'/ASSET).read_bytes().replace(b'\r\n',b'\n')).hexdigest(),
                   scalar_joints=25, rigid_bodies=26, assembled=False, calibrated_cameras=[],
                   fixed_visual_attachments=list(FIXED_VISUALS),welded_visual_joints=list(WELDED_WRISTS),
                   presentation_assets=visuals),
        controller=dict(id='zealot.explicit-force-pd', physics_dt=.005, control_dt=.02,
                        decimation=4, solver_iterations=8, substep_refresh=0),
        observation_dim=395, critic_observation_dim=90, actions=12)


def metadata(checkpoint, **fields):
    return dict(fields, contract=CONTRACT, runner=RUNNER, reference=reference_identity(),
                checkpoint_sha256=sha256(checkpoint),
                scope='Original 25-joint reference only; not the assembled 33-joint robot or calibrated three-camera scene')


def scene_digest(identity=None):
    return hashlib.sha256(json.dumps(identity or reference_identity(),sort_keys=True,separators=(',',':')).encode()).hexdigest()


def validate_metadata(value):
    if value.get('contract') != CONTRACT or value.get('runner') != RUNNER:
        raise ValueError('Not a Zealot reference model contract')
    if value.get('reference') != reference_identity():
        raise ValueError('Zealot source, physical controller or reference robot differs from this checkpoint')
    return value


def load_metadata(checkpoint):
    path = Path(checkpoint)
    value = json.loads(path.with_suffix('.json').read_text(encoding='utf-8'))
    validate_metadata(value)
    if value.get('checkpoint_sha256') != sha256(path):
        raise ValueError('Zealot checkpoint SHA differs from its model contract')
    return value
