"""Portable identity and bounded model import for the straight-walk task."""
import hashlib
import json
import platform
import sys
from pathlib import Path
import struct

import zealot_straight23_stack as stack

RUNNER='zealot-g1-walk23-straight'
CONTRACT='dorobot.zealot-g1-walk23-straight.v1'
BACKEND='zealot-nexus'
WORKER_PROTOCOL='dorobot.zealot-walk23-straight-worker.v1'
COMMAND=(.3,0.,0.)
URDF=stack.ROOT/'data/robot_profiles/g1-23dof/g1_23dof_rev_1_0.urdf'
sha256=stack.sha


def reference_identity():
    import zealot_walk23_contract as inherited
    result=inherited.reference_identity()
    spec=stack.specification()
    ids=stack.identities()
    result.update(runner=RUNNER,contract=CONTRACT,source_lock=stack.source_lock(),checkpoint_tag=ids['task_identity'],
                  task_identity=ids['task_identity'],contract_hashes=ids['contracts'],capabilities=['fixed-straight-forward-0.3m-s-flat'],
                  observation_dim=82,critic_observation_dim=92,observations=dict(parent=result['observations'],**spec['observations']),
                  reward=spec['path_reward'],threshold=dict(original=result['threshold'],path=spec['promotion']),
                  generation=dict(result['generation'],provenance=spec['provenance']))
    return result


def scene_digest(identity=None):
    return stack.digest(identity if identity is not None else reference_identity())


def _read(path):
    from safetensors.numpy import load
    path=Path(path)
    if not path.is_file() or not 10<=path.stat().st_size<=8*1024*1024:raise ValueError('Invalid straight23 policy file size')
    raw=path.read_bytes()
    size=struct.unpack_from('<Q',raw)[0]
    if not 2<=size<=min(len(raw)-8,1024*1024):raise ValueError('Invalid straight23 SafeTensors header')
    header=json.loads(raw[8:8+size])
    tag=header.get('__metadata__',{}).get('dorobot_walk_contract')
    return load(raw),hashlib.sha256(raw).hexdigest(),tag


def _validate(tensors,actor_width):
    import numpy as np
    shapes={'log_std':(12,),'lr':(1,)}
    for name,dims in [('actor',[actor_width,256,256,128,12]),('critic',[92,512,256,128,1])]:
        for i,(n,m) in enumerate(zip(dims,dims[1:])):
            shapes[f'{name}.w_{i}']=(m,n)
            shapes[f'{name}.b_{i}']=(m,)
    norm={}
    for prefix,width in [('obs_norm',actor_width),('critic_norm',92)]:
        for field,n in [('count',1),('mean',width),('m2',width)]:shapes[prefix+'.'+field]=(n,)
    if set(tensors)!=set(shapes):raise ValueError('Unexpected straight23 policy tensor names')
    for name,shape in shapes.items():
        x=tensors[name]
        if x.shape!=shape or x.dtype!=np.float32 or not np.isfinite(x).all():raise ValueError(f'Invalid straight23 tensor {name}')
        if name.startswith(('obs_norm.','critic_norm.')):
            if (name.endswith('.m2') and np.any(x<0)) or (name.endswith('.count') and x[0]<=0):
                raise ValueError('Invalid straight23 Welford moments')
            norm[name]=hashlib.sha256(x.astype('<f4',copy=False).tobytes()).hexdigest()
    if tensors['lr'][0]<=0:raise ValueError('Invalid straight23 adaptive learning rate')
    return norm


def _weights(path):
    tensors,digest,tag=_read(path)
    origin=stack.origin()
    if tag!=stack.identities()['task_identity'] and (digest,tag)!=(origin['weights_sha256'],origin['source_header']):
        raise ValueError('Unrecognized straight23 model header or source policy SHA')
    return tensors,digest,tag,_validate(tensors,82)


def validate_weights(path):
    return _weights(path)[0]


def scoring_identity():
    names=('zealot_straight23_contract.py','zealot_straight23_native.py','zealot_walk23_native.py',
           'zealot_walk23_quality.py','locomotion.py')
    return {name:stack.parent.source_digest(Path(__file__).with_name(name)) for name in names}


def _trusted_migration():
    """Only the project-owned receipt can promote the imported experimental policy."""
    path=stack.DATA/'native-migration.json'
    if not path.exists():return None
    origin=stack.origin()
    value=json.loads(path.read_bytes())
    bindings=dict(schema='dorobot.straight23-source-migration.v1',source_evidence_sha256=origin['evidence_sha256'],
                  weights_sha256=origin['weights_sha256'],target=stack.identities(),scoring=scoring_identity())
    if any(value.get(k)!=v for k,v in bindings.items()) or type(value.get('release_approved')) is not bool:
        raise ValueError('Straight23 migration receipt targets different evidence, scoring or sources')
    def sha(v):return isinstance(v,str) and len(v)==64 and all(c in '0123456789abcdef' for c in v)
    targets=value.get('targets')
    if not isinstance(targets,list) or not targets:raise ValueError('Straight23 migration lacks a tested native build')
    systems=set()
    for target in targets:
        system=(target['platform'],target['machine'])
        if system in systems or not all(isinstance(s,str) and s for s in system):raise ValueError('Ambiguous migration platform')
        systems.add(system)
        bins=target['native']
        if set(bins)!=set(stack.NAMES) or not all(sha(v) for v in bins.values()) or not sha(target['run_receipt_sha256']):
            raise ValueError('Straight23 migration binary or run fingerprints differ')
        results=target['results']
        if len(results)!=len(origin['results']):raise ValueError('Incomplete migration')
        for actual,old in zip(results,origin['results']):
            records=actual.get('equal_record_counts')
            if (actual.get('seed')!=old['seed'] or actual.get('source_trace_sha256')!=old['trace_sha256']
                or actual.get('strict_pass') is not True or not sha(actual.get('target_trace_sha256'))
                or records!={'TRACE':501,'EFFORT':2000,'CONTACT':500,'SPHERE':1}
                or set(actual.get('equal_record_sha256',{}))!=set(records)
                or not all(sha(h) for h in actual['equal_record_sha256'].values())):
                raise ValueError('Straight23 migration evidence is incomplete or differs from the reserved source run')
    return value


def promotion_readiness():
    result=dict(status='newSourcePendingMigration',available=False,reason='Formal native trajectory migration is pending.',receipt_sha256=None)
    try:
        migration=_trusted_migration()
        if migration is None:return result
        result.update(status='migrationVerifiedPendingRelease',reason='Migration passed. Project release approval is pending.',
                      receipt_sha256=stack.sha(stack.DATA/'native-migration.json'))
        if not migration['release_approved']:return result
        result.update(status='released',reason='This installation needs a matching, reviewed native build.')
        target=next((t for t in migration['targets'] if (t['platform'],t['machine'])==(sys.platform,platform.machine().lower())),None)
        if target is None:return result
        stamp=json.loads(stack.STAMP.read_bytes())
        if (stamp['source']==migration['target'] and stamp['artifacts']==target['native']
                and all(stack.sha(stack.executable(k))==v for k,v in target['native'].items())):
            result.update(available=True,reason='The installed native build matches the reviewed migration.')
    except (OSError,TypeError,KeyError,ValueError) as e:
        result.update(available=False,reason=str(e))
    return result


def _pending(origin):
    return dict(status='newSourcePendingMigration',evaluation=[],source_qualification=origin,
                scope='Source-build evaluation retained. Production migration requires comparison of both reserved trajectories.')


def qualification(digest):
    origin=stack.origin()
    if digest!=origin['weights_sha256']:
        return dict(status='notEvaluated',evaluation=[],scope='This checkpoint requires its own closed-loop evaluation.')
    migration=_trusted_migration()
    if migration is None:return _pending(origin)
    return dict(status='released' if migration['release_approved'] else 'migrationVerifiedPendingRelease',
                evaluation=migration['targets'],source_qualification=origin,scope=origin['scope'],
                migration_evidence_sha256=stack.digest({k:v for k,v in migration.items() if k!='release_approved'}))


def metadata(checkpoint,**fields):
    _,digest,tag,norm=_weights(checkpoint)
    return dict(fields,contract=CONTRACT,runner=RUNNER,backend=BACKEND,worker_protocol=WORKER_PROTOCOL,
                reference=reference_identity(),command=list(COMMAND),checkpoint_sha256=digest,checkpoint_header=tag,
                normalizer_tensor_sha256=norm,qualification=qualification(digest))


def validate_metadata(value):
    # A previously packaged pending model keeps its signed provenance on disk.
    # Current installation status is resolved separately from the project receipt.
    known=qualification(value.get('checkpoint_sha256')) if isinstance(value,dict) else None
    possible=[known]
    if isinstance(value,dict) and value.get('checkpoint_sha256')==stack.origin()['weights_sha256']:
        possible.append(_pending(stack.origin()))
        if known['status']=='released':possible.append(dict(known,status='migrationVerifiedPendingRelease'))
    if (not isinstance(value,dict) or value.get('contract')!=CONTRACT or value.get('runner')!=RUNNER
        or value.get('backend')!=BACKEND or value.get('worker_protocol')!=WORKER_PROTOCOL
        or value.get('command')!=list(COMMAND) or value.get('reference')!=reference_identity()
        or value.get('qualification') not in possible
        or value.get('checkpoint_header')!=(stack.origin()['source_header'] if value.get('checkpoint_sha256')==stack.origin()['weights_sha256'] else stack.identities()['task_identity'])):
        raise ValueError('Straight23 package task, model or evaluation scope differs')
    return value


def load_metadata(path):
    path=Path(path)
    meta=validate_metadata(json.loads(path.with_suffix('.json').read_bytes()))
    _,digest,tag,norm=_weights(path)
    if (digest,tag,norm)!=(meta.get('checkpoint_sha256'),meta.get('checkpoint_header'),meta.get('normalizer_tensor_sha256')):
        raise ValueError('Straight23 policy contents differ from metadata')
    return meta


def widen_parent(source,destination):
    """Publish the explicitly identified 81-input precursor as 82-input warm-start weights."""
    import numpy as np
    from safetensors.numpy import save
    tensors,digest,tag=_read(source)
    spec=stack.specification()['warm_initialization']
    if (digest,tag)!=(spec['source_actor_sha256'],spec['source_header']):raise ValueError('Unrecognized 81-input precursor')
    _validate(tensors,81)
    tensors['actor.w_0']=np.pad(tensors['actor.w_0'],((0,0),(0,1)))
    tensors['obs_norm.mean']=np.r_[tensors['obs_norm.mean'],np.float32(spec['new_mean'])]
    sd=np.float32(spec['new_sd_m_s'])
    tensors['obs_norm.m2']=np.r_[tensors['obs_norm.m2'],tensors['obs_norm.count']*(sd*sd)]
    _validate(tensors,82)
    data=save(tensors,metadata={'dorobot_walk_contract':stack.identities()['task_identity']})
    from artifact_staging import publish_staging_directory
    import os
    path=Path(destination)
    with publish_staging_directory(path.parent,prefix='straight23-warm-') as stage:
        temp=stage/'policy.safetensors'
        temp.write_bytes(data)
        os.link(temp,path)
    return metadata(path,source_actor_sha256=digest,initialization=spec['schema'])

