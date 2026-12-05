"""Native rigid objects for an engine-neutral environment document.

The physics adapter owns these objects. Renderers only consume detached measured
poses; neither visual animation nor a navigation target can move a rigid body.
"""
import math
import numpy as np
from spatial import rotation_from_rpy,rotation_from_wxyz,transform,wxyz_from_rotation


def object_matrix(spec):
    return transform(spec.get('position',[0.,0.,0.]),rotation_from_rpy(spec.get('rpy',[0.,0.,0.])))


def native_pose(nx,matrix):
    matrix=np.asarray(matrix,dtype=float);q=wxyz_from_rotation(matrix[:3,:3])
    return nx.Pose.from_parts(nx.Vec3(*matrix[:3,3]),nx.Quat.from_xyzw(*q[1:],q[0]))


def scaled_axis(rotation):
    q=wxyz_from_rotation(rotation)
    if q[0]<0:q=-q
    length=float(np.linalg.norm(q[1:]))
    return np.zeros(3) if length<1e-12 else q[1:]*(2*math.atan2(length,float(q[0]))/length)


def shape_builder(nx,spec):
    kind=spec['kind']
    if kind=='box':return nx.ColliderBuilder.cuboid(*(.5*np.asarray(spec['size'],dtype=float)))
    if kind=='sphere':return nx.ColliderBuilder.ball(spec['radius'])
    if kind=='cylinder':return nx.ColliderBuilder.cylinder(spec['length']/2,spec['radius'])
    if kind=='mesh':return nx.ColliderBuilder.trimesh(spec['vertices'],spec['triangles'])
    raise ValueError(f'Unsupported environment shape: {kind}')


def shape_matrix(spec):
    matrix=object_matrix(spec)
    # Nexus cylinders are Y-up; environment documents use +Z as their axis.
    if spec['kind']=='cylinder':matrix[:3,:3]=matrix[:3,:3]@rotation_from_rpy([math.pi/2,0,0])
    return matrix


def shape_volume(spec):
    if spec['kind']=='box':return float(np.prod(spec['size']))
    if spec['kind']=='sphere':return 4*math.pi*spec['radius']**3/3
    if spec['kind']=='cylinder':return math.pi*spec['radius']**2*spec['length']
    raise ValueError('Dynamic environment bodies require primitive collision shapes')


class EnvironmentBodies:
    def __init__(self,nx,state,document):
        self.nx,self.state,self.document=nx,state,document
        self.handles={};self.initial={item['id']:object_matrix(item) for item in document['objects']}
        self.dynamic=set();self._indices=None
        for item in document['objects']:
            colliders=item.get('colliders',[])
            if not colliders:continue
            moving=item['motion']=='dynamic'
            body=nx.RigidBodyBuilder.dynamic().ccd_enabled(True) if moving else nx.RigidBodyBuilder.fixed()
            handle=state.insert_body(body.pose(native_pose(nx,self.initial[item['id']])).build(),nx.RbdCoupling.NONE)
            self.handles[item['id']]=handle
            volumes=[shape_volume(shape) for shape in colliders] if moving else []
            for index,spec in enumerate(colliders):
                matrix=shape_matrix(spec)
                builder=shape_builder(nx,spec).translation(nx.Vec3(*matrix[:3,3])).rotation(nx.Vec3(*scaled_axis(matrix[:3,:3])))
                builder=builder.friction(spec.get('friction',.8)).restitution(spec.get('restitution',0.))
                if moving:builder=builder.mass(item['mass_kg']*volumes[index]/sum(volumes))
                state.insert_collider_in(0,builder.build(),parent=handle)
            if moving:self.dynamic.add(item['id'])

    def reset(self,viewer):
        for identifier in self.dynamic:
            pose=self.initial[identifier];q=wxyz_from_rotation(pose[:3,:3]);handle=self.handles[identifier]
            self.state.set_body_pose(viewer,0,handle,pose[:3,3].tolist(),q.tolist())
            self.state.set_body_velocity(viewer,0,handle,[0.,0.,0.],[0.,0.,0.])

    def measured(self,viewer):
        result={key:value.copy() for key,value in self.initial.items()}
        if not self.handles:return result
        if self._indices is None:self._indices={key:self.state.body_gpu_index(0,handle) for key,handle in self.handles.items()}
        positions,quaternions=self.state.read_body_poses(viewer)
        for key,index in self._indices.items():
            if index is None or not 0<=index<len(positions):raise RuntimeError(f'Environment body has no GPU pose: {key}')
            position=np.asarray(positions[index],dtype=float);q=np.asarray(quaternions[index],dtype=float)
            if not np.isfinite(position).all() or not np.isfinite(q).all() or abs(np.linalg.norm(q)-1)>.001:
                raise RuntimeError(f'Invalid measured environment pose: {key}')
            result[key]=transform(position,rotation_from_wxyz(q))
        return result
