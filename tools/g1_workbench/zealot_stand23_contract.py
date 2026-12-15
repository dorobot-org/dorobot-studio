"""Separate standing weights and task identity; no legacy header or weights alias."""
import hashlib
import json
from pathlib import Path
import zealot_stand23_stack as stack
from zealot_straight23_contract import _read

RUNNER='zealot-g1-stand23'
CONTRACT='dorobot.zealot-g1-stand23.v1'
BACKEND='zealot-nexus'
WORKER_PROTOCOL='dorobot.zealot-stand23-worker.v1'
COMMAND=(0.,0.,0.)
URDF=stack.ROOT/'data/robot_profiles/g1-23dof/g1_23dof_rev_1_0.urdf'
sha256=stack.sha


def reference_identity():
    import zealot_walk23_contract as inherited
    result=inherited.reference_identity();ids=stack.identities();spec=stack.specification()
    result.update(runner=RUNNER,contract=CONTRACT,source_lock=stack.source_lock(),checkpoint_tag=ids['task_identity'],
        task_identity=ids['task_identity'],contract_hashes=ids['contracts'],command=list(COMMAND),
        capabilities=['fixed-standing-zero-command-flat'],threshold=spec['evaluation'])
    result['controller'].update(id='stand23.inverse-dynamics-static-position-pd.v1',
        profile=stack.runtime_profile(),cycle_frames=1,reference_frame=0,reference_velocity='zero',
        feedforward='tau_static',support=[True,True])
    result['observations'].update(reference_frame=0,reference_velocity='zero',phase=[0.,1.],support=[True,True])
    return result


def scene_digest(identity=None):return stack.digest(identity if identity is not None else reference_identity())


def _weights(path):
    import numpy as np
    tensors,digest,tag=_read(path)
    if tag!=stack.identities()['task_identity']:raise ValueError('Stand23 requires its own checkpoint header; walking weights are incompatible')
    shapes={'log_std':(12,),'lr':(1,)}
    for name,dims in [('actor',[79,256,256,128,12]),('critic',[90,512,256,128,1])]:
        for i,(a,b) in enumerate(zip(dims,dims[1:])):shapes.update({f'{name}.w_{i}':(b,a),f'{name}.b_{i}':(b,)})
    norms={}
    for prefix,width in [('obs_norm',79),('critic_norm',90)]:
        for field,n in [('count',1),('mean',width),('m2',width)]:shapes[prefix+'.'+field]=(n,)
    if set(tensors)!=set(shapes):raise ValueError('Unexpected stand23 tensor fields')
    for name,shape in shapes.items():
        value=tensors[name]
        if value.shape!=shape or value.dtype!=np.float32 or not np.isfinite(value).all():raise ValueError('Invalid stand23 tensor '+name)
        if name.startswith(('obs_norm.','critic_norm.')):
            if (name.endswith('.count') and value[0]<=0) or (name.endswith('.m2') and np.any(value<0)):raise ValueError('Invalid stand23 normalizer')
            norms[name]=hashlib.sha256(value.astype('<f4',copy=False).tobytes()).hexdigest()
    if tensors['lr'][0]<=0:raise ValueError('Invalid stand23 learning rate')
    return tensors,digest,tag,norms


def validate_weights(path):return _weights(path)[0]
def qualification():return dict(status='notEvaluated',evaluation=[],scope='Standing checkpoint requires its own closed-loop evaluation')


def metadata(path,**fields):
    _,digest,tag,norms=_weights(path)
    return dict(fields,contract=CONTRACT,runner=RUNNER,backend=BACKEND,worker_protocol=WORKER_PROTOCOL,
        reference=reference_identity(),command=list(COMMAND),checkpoint_sha256=digest,checkpoint_header=tag,
        normalizer_tensor_sha256=norms,qualification=qualification())


def validate_metadata(value):
    if (not isinstance(value,dict) or value.get('contract')!=CONTRACT or value.get('runner')!=RUNNER
        or value.get('backend')!=BACKEND or value.get('worker_protocol')!=WORKER_PROTOCOL
        or value.get('command')!=list(COMMAND) or value.get('reference')!=reference_identity()
        or value.get('checkpoint_header')!=stack.identities()['task_identity'] or value.get('qualification')!=qualification()):
        raise ValueError('Stand23 task, checkpoint or robot contract differs')
    return value


def load_metadata(path):
    path=Path(path);value=validate_metadata(json.loads(path.with_suffix('.json').read_bytes()))
    _,digest,tag,norms=_weights(path)
    if (digest,tag,norms)!=(value.get('checkpoint_sha256'),value.get('checkpoint_header'),value.get('normalizer_tensor_sha256')):
        raise ValueError('Stand23 checkpoint contents differ from metadata')
    return value


def promotion_readiness():
    ready=stack.current()
    return dict(status='nativeBuildVerified' if ready else 'nativeBuildRequired',available=ready,
        reason='Standing weights require independent evaluation' if ready else 'Prepare the independent stand23 native build',receipt_sha256=None)
