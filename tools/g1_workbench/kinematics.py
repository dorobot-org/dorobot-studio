"""Engine-neutral URDF forward kinematics, geometric Jacobian and damped IK."""
from dataclasses import dataclass
import xml.etree.ElementTree as ET
import numpy as np
from spatial import axis_rotation, rotation_from_rpy, rotation_vector, transform


@dataclass(frozen=True)
class IKSolution:
    joints: dict
    position_error: float
    rotation_error: float
    iterations: int


class URDFKinematics:
    def __init__(self, root):
        self.parents = {}
        self.inertials = {}
        for link in root.findall('link'):
            inertial = link.find('inertial')
            if inertial is None:
                continue
            mass = float(inertial.find('mass').attrib['value'])
            com = inertial.find('origin')
            com = np.asarray([float(x) for x in com.get('xyz','0 0 0').split()] if com is not None else [0.,0.,0.])
            if not np.isfinite(mass) or mass < 0 or com.shape != (3,) or not np.isfinite(com).all():
                raise ValueError('Invalid inertial mass or center of mass')
            self.inertials[link.attrib['name']] = mass, com
        links = {link.attrib['name'] for link in root.findall('link')}
        children = set()
        for joint in root.findall('joint'):
            parent, child = joint.find('parent').attrib['link'], joint.find('child').attrib['link']
            if child in self.parents or parent not in links or child not in links:
                raise ValueError('Invalid URDF joint topology')
            origin = joint.find('origin')
            xyz = [float(x) for x in origin.get('xyz', '0 0 0').split()] if origin is not None else [0.,0.,0.]
            rpy = [float(x) for x in origin.get('rpy', '0 0 0').split()] if origin is not None else [0.,0.,0.]
            axis = joint.find('axis')
            axis = np.asarray([float(x) for x in axis.get('xyz', '1 0 0').split()] if axis is not None else [1.,0.,0.])
            if axis.shape != (3,) or not np.isfinite(axis).all() or np.linalg.norm(axis) < 1e-9:
                raise ValueError('Invalid URDF joint axis')
            axis /= np.linalg.norm(axis)
            self.parents[child] = dict(parent=parent, child=child, name=joint.attrib['name'],
                kind=joint.attrib['type'], origin=transform(xyz, rotation_from_rpy(rpy)), axis=axis)
            children.add(child)
        roots = links-children
        if len(roots) != 1:
            raise ValueError('Expected a single URDF root')
        self.root = roots.pop()
        self.chains = {}
        for link in links:
            chain, seen, node = [], set(), link
            while node in self.parents:
                if node in seen:
                    raise ValueError('Cyclic URDF')
                seen.add(node)
                joint = self.parents[node]
                chain.append(joint)
                node = joint['parent']
            if node != self.root:
                raise ValueError('Disconnected URDF')
            self.chains[link] = chain[::-1]
        self.topology = sorted(self.parents.values(), key=lambda joint:len(self.chains[joint['child']]))

    def forward(self, joints, link, *, local_point=(0.,0.,0.), base_pose=None, dofs=()):
        if link not in self.chains:
            raise ValueError(f'Unknown kinematic link: {link}')
        pose = np.eye(4) if base_pose is None else np.asarray(base_pose, dtype=float).copy()
        selected = {}
        for joint in self.chains[link]:
            pose = pose @ joint['origin']
            kind, name = joint['kind'], joint['name']
            if kind == 'fixed':
                continue
            if kind not in ('revolute', 'continuous', 'prismatic'):
                raise ValueError(f'Unsupported kinematic joint: {kind}')
            value = float(joints.get(name, 0.))
            if not np.isfinite(value):
                raise ValueError('Nonfinite kinematic position')
            if name in dofs:
                selected[name] = (kind, pose[:3,:3] @ joint['axis'], pose[:3,3].copy())
            if kind == 'prismatic':
                pose[:3,3] += pose[:3,:3] @ (joint['axis']*value)
            else:
                pose[:3,:3] = pose[:3,:3] @ axis_rotation(joint['axis'], value)
        pose[:3,3] += pose[:3,:3] @ np.asarray(local_point, dtype=float)
        jacobian = np.zeros((6, len(dofs)))
        for i, name in enumerate(dofs):
            if name not in selected:
                raise ValueError(f'Joint {name} is not an ancestor of {link}')
            kind, axis, center = selected[name]
            if kind == 'prismatic':
                jacobian[:3,i] = axis
            else:
                jacobian[:3,i] = np.cross(axis, pose[:3,3]-center)
                jacobian[3:,i] = axis
        return pose, jacobian

    def solve(self, joints, link, dofs, ranges, position, rotation=None, *,
              local_point=(0.,0.,0.), base_pose=None, iterations=120):
        target = np.asarray(position, dtype=float)
        limits = np.asarray(ranges, dtype=float)
        if target.shape != (3,) or not np.isfinite(target).all():
            raise ValueError('Expected a finite IK position')
        if limits.shape != (len(dofs), 2) or not np.isfinite(limits).all():
            raise ValueError('Expected finite IK joint limits')
        if rotation is not None:
            rotation_vector(rotation)  # Validate the requested proper rotation.
        q = dict(joints)
        error_position, error_rotation = float('inf'), float('inf')
        for iteration in range(iterations+1):
            pose, jac = self.forward(q, link, local_point=local_point, base_pose=base_pose, dofs=dofs)
            linear = target-pose[:3,3]
            angular = np.zeros(3) if rotation is None else rotation_vector(rotation @ pose[:3,:3].T)
            error_position, error_rotation = float(np.linalg.norm(linear)), float(np.linalg.norm(angular))
            if (error_position <= .0003 and error_rotation <= .003) or iteration == iterations:
                break
            if rotation is None:
                jac, error = jac[:3], linear
            else:
                jac, error = np.vstack([jac[:3], .25*jac[3:]]), np.r_[linear, .25*angular]
            delta = jac.T @ np.linalg.solve(jac @ jac.T + .00005*np.eye(len(error)), error)
            values = np.asarray([q[n] for n in dofs])+np.clip(delta, -.06, .06)
            values = np.clip(values, limits[:,0], limits[:,1])
            q.update(zip(dofs, values.tolist()))
        return IKSolution({n:float(q[n]) for n in dofs}, error_position, error_rotation, iteration)

    def gravity_torques(self, joints, dofs, *, base_pose=None, gravity=(0.,0.,-9.81)):
        """Static holding torque from declared link masses, not solver readback."""
        gravity = np.asarray(gravity,dtype=float)
        if gravity.shape != (3,) or not np.isfinite(gravity).all():
            raise ValueError('Expected a finite world gravity vector')
        poses = {self.root:np.eye(4) if base_pose is None else np.asarray(base_pose,dtype=float)}
        axes = {}
        for joint in self.topology:
            pose = poses[joint['parent']] @ joint['origin']
            name, kind = joint['name'],joint['kind']
            if kind != 'fixed':
                value = float(joints.get(name,0.))
                if name in dofs:
                    axes[name] = kind, pose[:3,:3]@joint['axis'], pose[:3,3].copy()
                if kind == 'prismatic':
                    pose[:3,3] += pose[:3,:3]@(joint['axis']*value)
                else:
                    pose[:3,:3] = pose[:3,:3]@axis_rotation(joint['axis'],value)
            poses[joint['child']] = pose
        result = dict.fromkeys(dofs,0.)
        for link,(mass,local_com) in self.inertials.items():
            if mass == 0:
                continue
            com = poses[link][:3,:3]@local_com+poses[link][:3,3]
            ancestors = {j['name'] for j in self.chains[link]}
            for name in dofs:
                if name not in ancestors:
                    continue
                kind,axis,center = axes[name]
                load = mass*gravity
                result[name] -= float(axis@load if kind=='prismatic' else axis@np.cross(com-center,load))
        return result
