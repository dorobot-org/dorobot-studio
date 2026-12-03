"""Private scene descriptors for the Rust Nexus sensor renderer.

The small builder surface preserves the existing camera/material orchestration.
It stores desired visual state locally and sends one transaction per readback.
No Python wheel, physics integration or renderer device lives here.
"""
import base64
import copy
import os
import numpy as np

from native_simulation import NativeSimulation
from spatial import rotation_from_wxyz, transform


class Vec3:
    def __init__(self, x, y, z):
        self.values = [float(x), float(y), float(z)]


Vec3.Z = Vec3(0, 0, 1)


class Quat:
    @staticmethod
    def from_xyzw(x, y, z, w):
        return [float(w), float(x), float(y), float(z)]


class Pose:
    def __init__(self, matrix):
        self.matrix = np.asarray(matrix, dtype=float).copy()

    @staticmethod
    def from_parts(position, quaternion):
        return Pose(transform(position.values, rotation_from_wxyz(quaternion)))


Pose.IDENTITY = Pose(np.eye(4))


class RbdCoupling:
    NONE = None


class RigidBodyBuilder:
    @staticmethod
    def fixed():
        return RigidBodyBuilder()

    def __init__(self):
        self.matrix = np.eye(4)

    def translation(self, value):
        self.matrix[:3,3] = value.values
        return self

    def pose(self, value):
        self.matrix = value.matrix.copy()
        return self

    def build(self):
        return self.matrix.tolist()


class ColliderBuilder:
    def __init__(self, kind, **parameters):
        self.spec = dict(kind=kind, **parameters)

    @staticmethod
    def ball(radius):
        return ColliderBuilder('sphere', radius=float(radius))

    @staticmethod
    def cuboid(x, y, z):
        return ColliderBuilder('box', size=[2*float(value) for value in (x,y,z)])

    @staticmethod
    def cylinder(half_height, radius):
        return ColliderBuilder('cylinder', length=2*float(half_height), radius=float(radius))

    @staticmethod
    def trimesh(vertices, indices):
        return ColliderBuilder('mesh', vertices=vertices, triangles=indices)

    @staticmethod
    def stl(path, scale):
        return ColliderBuilder('mesh', mesh_path=str(path), scale=list(scale))

    def build(self):
        return self

    def shared_shape(self):
        return copy.deepcopy(self.spec)


class NexusState:
    def __init__(self):
        self.bodies = {}

    def insert_rigid_body(self, pose, _collider, _coupling):
        handle = str(len(self.bodies)+1)
        self.bodies[handle] = dict(id=handle, pose=copy.deepcopy(pose))
        return handle

    def finalize(self, viewer):
        viewer.state = self

    def set_body_pose(self, viewer, _environment, handle, position, quaternion):
        self.bodies[handle]['pose'] = transform(position, rotation_from_wxyz(quaternion)).tolist()


class NexusViewer:
    def __init__(self, width, height, headless=True):
        self.width, self.height = width, height
        self.backend = 'webgpu'
        self.recipe = {}
        self.state = None
        self.shapes, self.segments, self.shadows, self.colors = {}, {}, {}, {}
        self.cameras = {}
        self._next_camera = 0
        self._native = None
        self._sent_poses, self._sent_colors = {}, {}

    def with_backend(self, backend):
        self.backend = backend
        return self

    def set_up_axis(self, axis):
        if axis.values != [0.,0.,1.]:
            raise ValueError('The workbench sensor scene requires Z-up')

    def set_sensor_rendering(self, enabled):
        if enabled is not True:
            raise ValueError('The sensor adapter requires sensor rendering')

    def set_sensor_shadow_resolution(self, resolution, layers):
        self.recipe.update(shadow_resolution=resolution, shadow_layers=layers)

    def set_sensor_shadow_softness(self, softness):
        self.recipe['shadow_softness_pcf_texels'] = softness

    def set_sensor_shadow_range(self, first_cascade, distance):
        self.recipe.update(first_cascade_m=first_cascade, shadow_distance_m=distance)

    def set_sensor_antialiasing(self, samples):
        self.recipe['antialiasing'] = samples

    def init_backend(self):
        # Device allocation happens once all immutable descriptors are ready.
        pass

    def insert_sensor_shape(self, _environment, body, shape, pose, rgba):
        self.shapes.setdefault(body, []).append(dict(shape, pose=pose.matrix.tolist(), rgba=list(rgba)))

    def set_body_segmentation_id(self, _environment, body, identifier):
        self.segments[body] = int(identifier)

    def set_body_casts_shadows(self, _environment, body, casts):
        self.shadows[body] = bool(casts)

    def set_body_color(self, _environment, body, color):
        self.colors[body] = list(color)

    def add_directional_light(self, direction):
        self.recipe['directional_light'] = direction.values

    def add_sensor_camera(self, width, height, vfov, near, far):
        self._next_camera += 1
        handle = str(self._next_camera)
        self.cameras[handle] = dict(id=handle, width=width, height=height, vfov=vfov, near=near, far=far,
                                    pose=np.eye(4).tolist(), style={})
        return handle

    def remove_sensor_camera(self, camera):
        return self.cameras.pop(camera, None) is not None

    def num_sensor_cameras(self):
        return len(self.cameras)

    def set_sensor_camera_ambient(self, camera, ambient):
        self.cameras[camera]['style']['ambient'] = ambient

    def set_sensor_camera_ambient_color(self, camera, color):
        self.cameras[camera]['style']['ambient_color'] = list(color)

    def set_sensor_camera_background(self, camera, color):
        self.cameras[camera]['style']['background'] = list(color)

    def set_sensor_camera_pose(self, camera, position, quaternion):
        self.cameras[camera]['pose'] = transform(position, rotation_from_wxyz(quaternion)).tolist()

    def sync(self, state):
        if state is not self.state:
            raise ValueError('Sensor scene state does not belong to this viewer')

    @staticmethod
    def _camera_spec(camera):
        return {key: camera[key] for key in ('id','width','height','vfov','near','far')}

    def _start(self):
        if self._native is not None:
            return
        if self.state is None:
            raise RuntimeError('Sensor scene descriptors have not been finalized')
        bodies = [dict(body, shapes=self.shapes.get(handle, []),
                       segmentation_id=self.segments.get(handle,0), casts_shadows=self.shadows.get(handle,True))
                  for handle, body in self.state.bodies.items()]
        # Optional Studio diagnostic selection belongs only to this sensor
        # child. Physics and user-owned services inherit their original env.
        selected=os.environ.get('DOROBOT_ROBOTICS_SENSOR_WGPU_BACKEND')
        if selected is not None:
            if selected not in ('all','vulkan'):raise ValueError('Sensor diagnostic backend must be all or vulkan')
            environment=os.environ.copy()
            if selected=='all':environment.pop('WGPU_BACKEND',None)
            else:environment['WGPU_BACKEND']=selected
            native=NativeSimulation(_environment=environment)
        else:native=NativeSimulation()
        try:
            description=native.request('init_sensor', dict(width=self.width, height=self.height, backend=self.backend,
                recipe=self.recipe, bodies=bodies,
                cameras=[self._camera_spec(camera) for camera in self.cameras.values()]), timeout=180)
            self._binary_channels=(isinstance(description,dict) and description.get('capabilities',{}).get('binary_channels_v1') is True)
            if (self.recipe.get('projection_clip_space')=='webgpu-zero-to-one-v2'
                    and (not isinstance(description,dict) or description.get('capabilities',{}).get('webgpu_projection_v2') is not True)):
                raise RuntimeError('Native sensor runtime does not support the selected v2 projection; rebuild the canonical runtime')
        except BaseException:
            native.close()
            raise
        self._native = native
        self._sent_poses, self._sent_colors = {}, {}

    def render_sensor_camera(self, camera, *, depth=False, segmentation=False,_borrow=False):
        self._start()
        spec = self.cameras[camera]
        poses = {handle: body['pose'] for handle, body in self.state.bodies.items()}
        changed_poses = {handle: pose for handle, pose in poses.items() if self._sent_poses.get(handle) != pose}
        changed_colors = {handle: color for handle, color in self.colors.items() if self._sent_colors.get(handle) != color}
        result = self._native.request('sensor_render_binary' if getattr(self,'_binary_channels',False) else 'sensor_render', dict(camera=camera,
            poses=changed_poses, colors=changed_colors, camera_pose=spec['pose'], style=spec['style'],
            width=spec['width'], height=spec['height'], depth=depth, segmentation=segmentation,
            camera_spec=self._camera_spec(spec),
            grid=spec.get('grid'),
            live_cameras=[self._camera_spec(value) for value in self.cameras.values()]))
        self._sent_poses, self._sent_colors = copy.deepcopy(poses), copy.deepcopy(self.colors)
        if result['width'] != spec['width'] or result['height'] != spec['height']:
            raise RuntimeError('Native sensor returned incompatible image dimensions')
        shape = (spec['height'], spec['width'])
        binary=result.get('_binary_payload');descriptor=result.get('binary_channels')
        channels={}
        if binary is not None:
            expected={'rgb':int(np.prod(shape))*3,'depth':int(np.prod(shape))*4 if depth else 0,'segmentation':int(np.prod(shape))*4 if segmentation else 0}
            if not isinstance(descriptor,dict) or descriptor.get('schema')!='dorobot.sensor-channels.v1' or any(type(descriptor.get(k)) is not int or descriptor[k]!=v for k,v in expected.items()) or len(binary)!=sum(expected.values()):
                raise RuntimeError('Native binary channel layout differs from the requested frame')
            offset=0
            for key,length in expected.items():
                channels[key]=memoryview(binary)[offset:offset+length];offset+=length
        self.last_transport_timing=result.get('timing',{})
        def decode(name, dtype, dimensions):
            if binary is not None:
                data=channels[name.removesuffix('_base64')]
                if not data:return None
                array=np.frombuffer(data,dtype=dtype).reshape(dimensions)
                # The private render adapter may borrow immutable response
                # bytes. NumPy retains their lifetime across later requests.
                return array if _borrow else array.copy()
            value = result.get(name)
            if value is None:
                return None
            data = base64.b64decode(value, validate=True)
            expected = int(np.prod(dimensions))*np.dtype(dtype).itemsize
            if len(data) != expected:
                raise RuntimeError('Native sensor returned incompatible channel byte length')
            return np.frombuffer(data, dtype=dtype).reshape(dimensions).copy()
        rgb = decode('rgb_base64', np.uint8, (*shape,3))
        metric = decode('depth_base64', '<f4', shape) if depth else None
        labels = decode('segmentation_base64', '<u4', shape) if segmentation else None
        if rgb is None or (depth and metric is None) or (segmentation and labels is None):
            raise RuntimeError('Native sensor omitted a requested channel')
        return rgb, metric, labels

    def set_sensor_grid(self,camera,enabled,style=None,distance=2.):
        if camera not in self.cameras:raise ValueError('Unknown grid camera')
        colors=style or {}
        self.cameras[camera]['grid']=dict(enabled=bool(enabled),distance=float(distance),
            **{name:list(colors.get(name,[.1,.1,.1,1.])) for name in ('grid_major','grid_minor','axis_x','axis_y')})

    def close(self):
        if self._native is not None:
            self._native.close()
            self._native = None
