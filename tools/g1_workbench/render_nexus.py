"""Nexus RGB-D adapter. Rust owns sensor GPU objects in a private child process.

The Python worker preserves the established camera, palette and ray-remap recipe.
The parent exchanges immutable scene snapshots and completed CPU image arrays.
No MuJoCo imports or physics stepping are used here. Missing visual-link poses
can be reconstructed from the pinned URDF's independent forward kinematics.
"""
import copy
import math
import multiprocessing
from multiprocessing import shared_memory
import os
import sys
import threading
import time
import traceback
from dataclasses import dataclass
from functools import cached_property
import numpy as np
from PIL import Image
from rendering import CONTRACT, RenderedFrame, overview_frame_size
from scene_profiles import OBSERVATION_PROFILES, OVERVIEW_APPEARANCES, observation_contract, default_view,SENSOR_PROFILES
from spatial import rotation_from_rpy, wxyz_from_rotation

PROFILE = 'nexus-balanced-v1'
RGB_SHARED_CAPACITY = 1920 * 1080 * 3
RGB_SHARED_PROTOCOL = 'nexus.shared-rgb.v1'


def sensor_clip_planes(recipe, camera):
    """Actual native projection planes; physical depth limits stay calibrated."""
    limits=recipe.get('rgb_geometric_clip_m')
    if limits is None:return camera['near'],camera['far']
    near,far=limits
    if (not math.isfinite(near) or not math.isfinite(far) or not 0<near<far
            or near>camera['near'] or far<camera['far']):
        raise ValueError('RGB clip planes must enclose the physical depth range')
    return near,far


def sensor_channel_contract(recipe, cameras):
    if 'rgb_geometric_clip_m' not in recipe:return None
    return dict(schema='dorobot.sensor-channel-visibility.v1',
        rgb_clip_near_far_m={name:list(sensor_clip_planes(recipe,spec)) for name,spec in cameras.items()},
        depth_valid_range_m={name:[spec['near'],spec['far']] for name,spec in cameras.items()},
        depth_invalid_value=recipe['depth_invalid_value'],depth_invalid_semantics=recipe['depth_invalid_semantics'],
        segmentation_visibility=recipe['segmentation_visibility'],
        native_depth_reconstruction='same actual geometric clip planes as RGB projection; optical-Z metres')


def mask_sensor_depth(depth, recipe, camera):
    """Mask the already rendered first hit; never look through invalid foreground."""
    if depth is None or 'rgb_geometric_clip_m' not in recipe:return depth
    if depth.dtype!=np.float32 or not np.isfinite(depth).all() or (depth<0).any():
        raise ValueError('Depth masking requires finite nonnegative float32 optical-Z')
    # RGB and segmentation never pass through this function. Native first-hit
    # occlusion has already happened with the small geometric near plane.
    result=depth.copy()
    result[(result<camera['near']) | (result>camera['far'])]=0
    return result


def _write_shared_rgb(frame,labels,timing,memory,capacity):
    """One in-flight result: RGB bytes stay out of the pickled pipe message."""
    rgb=frame.rgb
    if rgb.dtype!=np.uint8 or rgb.ndim!=3 or rgb.shape[2]!=3:
        raise ValueError('Shared RGB requires an HxWx3 uint8 frame')
    height,width,_=rgb.shape
    if width<1 or height<1 or rgb.nbytes>capacity or capacity>memory.size:
        raise ValueError('RGB frame exceeds the bounded shared-memory capacity')
    destination=np.ndarray(rgb.shape,dtype=np.uint8,buffer=memory.buf)
    np.copyto(destination,rgb)
    # Depth and segmentation preserve the existing NumPy/pickle transport and
    # numeric values. Only RGB uses the fixed, reusable transfer allocation.
    return dict(transport=RGB_SHARED_PROTOCOL,
                frame=dict(model_sha256=frame.model_sha256,sequence=frame.sequence,
                           sim_time=frame.sim_time,camera=frame.camera,shape=(height,width,3),depth=frame.depth),
                labels=labels,timing=timing)


def _read_shared_rgb(packet,memory,*,_detach=True):
    metadata=packet['frame'];shape=metadata['shape']
    if (not isinstance(shape,(tuple,list)) or len(shape)!=3 or shape[2]!=3
            or any(type(value) is not int or value<1 for value in shape)
            or shape[0]*shape[1]*3>min(memory.size,RGB_SHARED_CAPACITY)):
        raise ValueError('Invalid shared RGB frame dimensions')
    # Detach while the caller still holds its existing renderer RLock. The next
    # request cannot overwrite shared bytes while a consumer uses this frame.
    rgb=np.ndarray(tuple(shape),dtype=np.uint8,buffer=memory.buf)
    if _detach:rgb=rgb.copy()
    return RenderedFrame(metadata['model_sha256'],metadata['sequence'],metadata['sim_time'],
                         metadata['camera'],rgb,metadata['depth']),packet['labels'],packet['timing']


@dataclass(frozen=True)
class CameraProjection:
    width: int
    height: int
    native_width: int
    native_height: int
    focal: float
    vfov: float
    intrinsics: tuple

    @classmethod
    def perspective(cls,width,height,vfov=45.):
        """A centered presentation camera needs no sensor ray-remap padding.

        In particular odd UI dimensions remain odd native dimensions; the
        calibrated sensor path deliberately pads to an even native image.
        """
        if (type(width) is not int or type(height) is not int
                or not 1<=width<=4096 or not 1<=height<=4096
                or isinstance(vfov,bool) or not math.isfinite(vfov) or not 0<vfov<180):
            raise ValueError('Invalid perspective camera dimensions or vertical field of view')
        focal=height/(2*math.tan(math.radians(vfov)/2))
        return cls(width,height,width,height,focal,float(vfov),
                   ((focal,0,width/2),(0,focal,height/2),(0,0,1)))

    @classmethod
    def calibrated(cls, width, height, intrinsics):
        if type(width) is not int or type(height) is not int or not 1<=width<=4096 or not 1<=height<=4096:
            raise ValueError('Camera dimensions must be bounded positive integers')
        matrix = np.asarray(intrinsics, dtype=float)
        if (matrix.shape != (3,3) or not np.isfinite(matrix).all()
                or not np.allclose(matrix[2], [0,0,1]) or matrix[0,1] != 0 or matrix[1,0] != 0):
            raise ValueError('Nexus camera requires a finite zero-skew pinhole calibration')
        fx,fy,cx,cy = matrix[0,0],matrix[1,1],matrix[0,2],matrix[1,2]
        if fx <= 0 or fy <= 0 or not 0 < cx < width or not 0 < cy < height:
            raise ValueError('Invalid camera focal length or principal point')
        focal = max(fx,fy)
        native_width = 2*math.ceil(max(cx,width-cx)*(focal/fx))
        native_height = 2*math.ceil(max(cy,height-cy)*(focal/fy))
        if width < 1 or height < 1 or max(native_width,native_height) > 4096:
            raise ValueError('Camera remap dimensions exceed supported bounds')
        return cls(width,height,native_width,native_height,float(focal),
                   math.degrees(2*math.atan(native_height/(2*focal))),tuple(map(tuple,matrix)))

    def coordinates(self):
        fx,fy,cx,cy = self.intrinsics[0][0],self.intrinsics[1][1],self.intrinsics[0][2],self.intrinsics[1][2]
        # Coordinates refer to pixel centres. Increasing u/v follows optical
        # +X right/+Y down; optical +Z depth is unchanged by this ray remap.
        x=(np.arange(self.width)+.5-cx)*self.focal/fx+self.native_width/2-.5
        y=(np.arange(self.height)+.5-cy)*self.focal/fy+self.native_height/2-.5
        return x,y

    @cached_property
    def nearest_indices(self):
        x,y=self.coordinates()
        return (np.floor(np.clip(x,0,self.native_width-1)+.5).astype(int),
                np.floor(np.clip(y,0,self.native_height-1)+.5).astype(int))

    def remap(self, rgb, depth=None, segmentation=None,*,_copy_identity=True):
        if rgb.shape!=(self.native_height,self.native_width,3) or rgb.dtype!=np.uint8:
            raise ValueError('Native camera returned an unexpected RGB shape/type')
        for value in (depth,segmentation):
            if value is not None and value.shape!=(self.native_height,self.native_width):
                raise ValueError('Native camera returned an unexpected auxiliary channel shape')
        if (self.width,self.height)==(self.native_width,self.native_height) and self.intrinsics[0][0]==self.intrinsics[1][1] and self.intrinsics[0][2]==self.width/2 and self.intrinsics[1][2]==self.height/2:
            if not _copy_identity:return rgb,depth,segmentation
            return rgb.copy(),None if depth is None else depth.copy(),None if segmentation is None else segmentation.copy()
        fx,fy,cx,cy=self.intrinsics[0][0],self.intrinsics[1][1],self.intrinsics[0][2],self.intrinsics[1][2]
        # Pillow's affine transform uses pixel-corner coordinates and samples
        # centres, equivalent to coordinates()' explicit +.5 / -.5 mapping.
        color=np.asarray(Image.fromarray(rgb).transform((self.width,self.height),Image.Transform.AFFINE,
            (self.focal/fx,0,self.native_width/2-cx*self.focal/fx,
             0,self.focal/fy,self.native_height/2-cy*self.focal/fy),resample=Image.Resampling.BILINEAR)).copy()
        nearest_x,nearest_y=self.nearest_indices
        sample=lambda a:None if a is None else a[nearest_y[:,None],nearest_x].copy()
        return color,sample(depth),sample(segmentation)

    def info(self):
        return dict(intrinsics=[list(row) for row in self.intrinsics],width=self.width,height=self.height,
                    native_width=self.native_width,native_height=self.native_height,
                    native_intrinsics=[[self.focal,0,self.native_width/2],[0,self.focal,self.native_height/2],[0,0,1]],
                    mapping='pinhole-ray-remap; RGB bilinear, depth/segmentation nearest',
                    depth_units='meters',depth_axis='optical +Z',image_origin='top-left')


def _pose(nx, matrix):
    matrix=np.asarray(matrix,dtype=float)
    if matrix.shape!=(4,4) or not np.isfinite(matrix).all() or not np.allclose(matrix[3],[0,0,0,1]):
        raise ValueError('Invalid world-from-link/optical transform')
    q=wxyz_from_rotation(matrix[:3,:3])
    return nx.Pose.from_parts(nx.Vec3(*matrix[:3,3]),nx.Quat.from_xyzw(*q[1:],q[0]))


class _NexusScene:
    """Worker-only object. Tests may supply a finite primitive calibration scene."""
    def __init__(self, scene, *, _visuals=None, _floor=True):
        import native_sensor as nx
        from assets import ASSETS
        from nexus_model import visual_descriptions,resolve_mesh_path,optional_visual_mesh_status
        if scene.observation_profile not in SENSOR_PROFILES:
            raise ValueError('Nexus requires an explicit supported Nexus sensor profile; old MuJoCo appearances are not compatible')
        self.nx=nx;self.scene=scene;self.recipe=OBSERVATION_PROFILES[scene.observation_profile]
        self.urdf_options,mesh_root=scene.robot_assets()
        self.presentation=None
        self.contract=observation_contract(scene.observation_profile)
        backend='metal' if sys.platform=='darwin' else 'webgpu'
        self.viewer=nx.NexusViewer(scene.overview_width,scene.overview_height,headless=True).with_backend(backend)
        v=self.viewer;v.set_up_axis(nx.Vec3.Z);v.set_sensor_rendering(True)
        if 'projection_clip_space' in self.recipe:v.recipe['projection_clip_space']=self.recipe['projection_clip_space']
        v.set_sensor_shadow_resolution(self.recipe['shadow_resolution'],self.recipe['shadow_layers'])
        v.set_sensor_shadow_softness(self.recipe['shadow_softness_pcf_texels'])
        v.set_sensor_shadow_range(self.recipe['first_cascade_m'],self.recipe['shadow_distance_m'])
        v.set_sensor_antialiasing(self.recipe['antialiasing']);v.init_backend()
        self.state=nx.NexusState();self.handles={};self.segmentation_ids={}
        self.environment_handles={};self.environment_contract=None
        reference='zealot_reference' in scene.assets or 'zealot_walk23' in scene.assets
        if 'zealot_walk23' in scene.assets and _visuals is None:
            from zealot_walk23_scene import walk23_visuals
            visuals=walk23_visuals(scene)
        elif reference and _visuals is None:
            from zealot_scene import reference_visuals
            visuals=reference_visuals(scene)
        else:visuals=visual_descriptions(**self.urdf_options) if _visuals is None else _visuals
        self.real_robot=_visuals is None and not reference
        self.last_pose_key=None
        loaded_visuals=0
        for visual in visuals:
            link=visual['link']
            kind,params=visual['kind'],visual['parameters'];local=visual['pose'].copy()
            if kind=='mesh':
                filename=params['filename']
                path=resolve_mesh_path(filename,mesh_root if self.urdf_options else ASSETS,optional=not self.urdf_options)
                if path is None:continue
                shape=nx.ColliderBuilder.stl(path,
                    tuple(map(float,params.get('scale','1 1 1').split()))).build().shared_shape()
            elif kind=='box':shape=nx.ColliderBuilder.cuboid(*[float(x)/2 for x in params['size'].split()]).build().shared_shape()
            elif kind=='sphere':shape=nx.ColliderBuilder.ball(float(params['radius'])).build().shared_shape()
            elif kind=='cylinder':
                shape=nx.ColliderBuilder.cylinder(float(params['length'])/2,float(params['radius'])).build().shared_shape()
                local[:3,:3]=local[:3,:3]@rotation_from_rpy([math.pi/2,0,0])
            else:raise ValueError(f'Unsupported Nexus visual {kind}')
            if link not in self.handles:
                # Nexus assigns GPU pose slots while iterating colliders;
                # collider-less bodies have no slot and set_body_pose is a
                # silent no-op. An unrendered carrier collider supplies a slot.
                # This private state is NEVER stepped and has no physics role.
                self.handles[link]=self.state.insert_rigid_body(nx.RigidBodyBuilder.fixed().build(),
                    nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
                self.segmentation_ids[link]=len(self.handles)
            v.insert_sensor_shape(0,self.handles[link],shape,_pose(nx,local),visual['rgba'])
            v.set_body_segmentation_id(0,self.handles[link],self.segmentation_ids[link])
            loaded_visuals+=1
        environment=scene.environment
        if environment is not None:
            from environment_catalog import environment_contract
            from environment_runtime import object_matrix,shape_builder,shape_matrix
            from scene_profiles import linear_rgba
            self.environment_contract=environment_contract(environment)
            for index,item in enumerate(environment['objects']):
                if not item.get('visuals'):continue
                carrier=self.state.insert_rigid_body(nx.RigidBodyBuilder.fixed().pose(_pose(nx,object_matrix(item))).build(),
                    nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
                self.environment_handles[item['id']]=carrier
                for spec in item['visuals']:
                    shape=shape_builder(nx,spec).build().shared_shape()
                    v.insert_sensor_shape(0,carrier,shape,_pose(nx,shape_matrix(spec)),linear_rgba(spec['color'].lstrip('#')))
                segment=20000+index
                v.set_body_segmentation_id(0,carrier,segment)
                self.segmentation_ids['environment:'+item['id']]=segment
        self.floor=None;self.overview_floor=None
        if _floor and not (environment and any(item.get('semantic')=='floor' for item in environment['objects'])):
            floor=self.state.insert_rigid_body(nx.RigidBodyBuilder.fixed().translation(nx.Vec3(0,0,-.05)).build(),
                nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
            shape=nx.ColliderBuilder.cuboid(1000,1000,.05).build().shared_shape()
            v.insert_sensor_shape(0,floor,shape,nx.Pose.IDENTITY,self.recipe['floor_rgba'])
            v.set_body_casts_shadows(0,floor,False);v.set_body_segmentation_id(0,floor,10000)
            self.floor=floor
            self._insert_overview_floor()
        self.grid={}
        if self.real_robot and _floor:
            self._insert_presentation_grid()
        self.marker=self.state.insert_rigid_body(nx.RigidBodyBuilder.fixed().translation(nx.Vec3(0,0,-100)).build(),
            nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
        shape=nx.ColliderBuilder.ball(.018).build().shared_shape()
        v.insert_sensor_shape(0,self.marker,shape,nx.Pose.IDENTITY,[.9,.12,.08,1.])
        v.set_body_segmentation_id(0,self.marker,10001)
        v.add_directional_light(nx.Vec3(*self.recipe['directional_light']))
        self.state.finalize(v)
        self.cameras={};self.projections={}
        for name,spec in scene.cameras.items():
            if spec['width']!=scene.width or spec['height']!=scene.height:
                raise ValueError('Scene dimensions differ from calibrated camera dimensions')
            projection=CameraProjection.calibrated(scene.width,scene.height,spec['intrinsics'])
            self.projections[name]=projection
            clip_near,clip_far=sensor_clip_planes(self.recipe,spec)
            self.cameras[name]=v.add_sensor_camera(projection.native_width,projection.native_height,
                                                 projection.vfov,clip_near,clip_far)
        width,height=scene.frame_size('overview')
        self.projections['overview']=CameraProjection.perspective(width,height)
        self.cameras['overview']=v.add_sensor_camera(width,height,45.,.01,100.)
        for camera in self.cameras.values():
            v.set_sensor_camera_ambient(camera,self.recipe['ambient'])
            v.set_sensor_camera_ambient_color(camera,self.recipe['ambient_color'])
            v.set_sensor_camera_background(camera,self.recipe['background'])
        self.metadata=dict(contract=CONTRACT,backend='nexus',version='0.7.0',implementation='rust-native',
                           compute_backend=backend,graphics='Nexus native sensor renderer; not Filament',
                           worker_pid=os.getpid(),scene=scene.model_sha256,channels=['rgb','depth','segmentation'],
                           observation_profile=self.contract,
                           overview_profile=dict(id='nexus-editor-overview-v5',default_mode='rendered',appearances=list(OVERVIEW_APPEARANCES),
                               grid_major_spacing_m=1.,grid_minor_spacing_m=.5,grid_extent_m=6.),
                           camera_projection={name:p.info() for name,p in self.projections.items()},
                           depth_axis='optical +Z',depth_units='meters',depth_background=0,
                           image_origin='top-left',color='RGB uint8',segmentation_ids=self.segmentation_ids,
                           visual_shapes=loaded_visuals,overview_resolution=[width,height],sensor_resolution=[scene.width,scene.height])
        if not self.urdf_options and _visuals is None:
            presentation_assets=optional_visual_mesh_status(ASSETS)
            if presentation_assets:self.metadata['presentation_assets']=presentation_assets
        if 'projection_clip_space' in self.recipe:
            self.metadata['sensor_projection']=dict(id='dorobot.webgpu-sensor-projection.v2',clip_depth_range='zero-to-one',
                optical_axes='X right, Y down, Z forward',calibration='unchanged pinhole intrinsics and physical near/far')
        channel_contract=sensor_channel_contract(self.recipe,scene.cameras)
        if channel_contract is not None:
            self.metadata['sensor_channel_visibility']=channel_contract
            self.metadata['sensor_projection']['calibration']='unchanged pinhole intrinsics; explicit geometric clipping separate from physical depth validity'
        if self.environment_contract:
            self.metadata['environment_contract']=self.environment_contract
            self.metadata['visual_shapes']+=sum(len(item.get('visuals',[])) for item in environment['objects'])
        view=default_view(scene.overview_profile,scene.base_mode)
        if environment is not None:
            spec=environment['overview'];view.lookat=np.asarray(spec['lookat'],dtype=float)
            for name in ('distance','azimuth','elevation'):setattr(view,name,float(spec[name]))
        self.metadata['overview_default_view']=dict(lookat=view.lookat.tolist(),distance=view.distance,azimuth=view.azimuth,elevation=view.elevation)
        if environment is not None and _visuals is None:
            # A private presentation scene shares immutable snapshots, never
            # physics. Legacy camera geometry/materials stay byte-for-byte
            # reproducible; no old dataset is silently relabelled as realistic.
            from presentation_scene import PresentationScene
            self.presentation=PresentationScene(scene)
            if not self.viewer.remove_sensor_camera(self.cameras['overview']):
                raise RuntimeError('Could not release the superseded overview camera')
            del self.cameras['overview']
            self.metadata['presentation_profile']=self.presentation.metadata
            self.metadata['native_camera_count']=len(self.cameras)+1
        self.viewer._start()
        self.metadata['native_sensor_pid']=self.viewer._native.process.pid

    def _resize_overview(self,view):
        width,height=overview_frame_size(self.scene,view)
        current=self.projections['overview']
        if (width,height)==(current.width,current.height):return
        projection=CameraProjection.perspective(width,height)
        # The native viewer exposes removal, not an in-place resize. It explicitly
        # releases the render targets AND shadow atlas. Never accumulate
        # cameras across drags/resizes (three sensors plus one overview).
        handle=self.viewer.add_sensor_camera(width,height,45.,.01,100.)
        try:
            self.viewer.set_sensor_camera_ambient(handle,self.recipe['ambient'])
            self.viewer.set_sensor_camera_ambient_color(handle,self.recipe['ambient_color'])
            self.viewer.set_sensor_camera_background(handle,self.recipe['background'])
            if not self.viewer.remove_sensor_camera(self.cameras['overview']):
                raise RuntimeError('Nexus did not release the old overview camera')
        except BaseException:
            self.viewer.remove_sensor_camera(handle)
            raise
        self.cameras['overview']=handle;self.projections['overview']=projection

    def _insert_overview_floor(self):
        nx=self.nx;v=self.viewer
        # The original 2 km box keeps calibrated observations unchanged.
        # Its two huge top triangles have angle-dependent raster depth
        # error. The overview uses a single mesh with a fine central patch
        # and coarse outer ring, retaining the same ground extent.
        vertices=[];triangles=[]
        def quad(points):
            start=len(vertices);vertices.extend(points)
            triangles.extend([[start,start+1,start+2],[start,start+2,start+3]])
        cuts=(-1000.,-12.,-8.,-4.,0.,4.,8.,12.,1000.)
        for x0,x1 in zip(cuts,cuts[1:]):
            for y0,y1 in zip(cuts,cuts[1:]):
                quad([[x0,y0,0.],[x1,y0,0.],[x1,y1,0.],[x0,y1,0.]])
        quad([[-1000.,-1000.,-.1],[-1000.,1000.,-.1],[1000.,1000.,-.1],[1000.,-1000.,-.1]])
        rim=((-1000.,-1000.),(1000.,-1000.),(1000.,1000.),(-1000.,1000.))
        for (x0,y0),(x1,y1) in zip(rim,(*rim[1:],rim[0])):
            quad([[x0,y0,-.1],[x1,y1,-.1],[x1,y1,0.],[x0,y0,0.]])
        surface=self.state.insert_rigid_body(nx.RigidBodyBuilder.fixed().translation(nx.Vec3(0,0,-100.)).build(),
            nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
        v.insert_sensor_shape(0,surface,nx.ColliderBuilder.trimesh(vertices,triangles).build().shared_shape(),nx.Pose.IDENTITY,self.recipe['floor_rgba'])
        v.set_body_casts_shadows(0,surface,False);v.set_body_segmentation_id(0,surface,10000)
        self.overview_floor=surface

    def _place_overview_floor(self,visible,style=None):
        if self.overview_floor is None:return
        self.state.set_body_pose(self.viewer,0,self.floor,[0.,0.,-100.05 if visible else -.05],[1.,0.,0.,0.])
        self.state.set_body_pose(self.viewer,0,self.overview_floor,[0.,0.,0. if visible else -100.],[1.,0.,0.,0.])
        if style is not None:self.viewer.set_body_color(0,self.overview_floor,style['floor_rgba'])

    def _insert_presentation_grid(self):
        """Private unstepped visual carriers; hidden below the floor at rest."""
        self._analytic_grid=hasattr(self.viewer,'set_sensor_grid')
        if self._analytic_grid:
            self._presentation_grid_hidden=True
            return
        nx=self.nx
        # A new/rebuilt set of native carriers has not yet been explicitly
        # hidden and synchronized. Never reuse a previous scene's confirmation.
        self._presentation_grid_hidden=False
        for name in ('grid_major','grid_minor','axis_x','axis_y'):
            carrier=self.state.insert_rigid_body(
                nx.RigidBodyBuilder.fixed().translation(nx.Vec3(0,0,-100)).build(),
                nx.ColliderBuilder.ball(.0001).build(),nx.RbdCoupling.NONE)
            self.grid[name]=carrier
        for half_step in range(-12,13):
            if half_step==0:
                continue
            major=half_step%2==0
            if not major and abs(half_step)>5:
                continue
            carrier=self.grid['grid_major' if major else 'grid_minor']
            thickness=.008 if major else .004
            extent=6. if major else 3.
            for axis in (0,1):
                size=[extent,thickness/2,.0002] if axis==0 else [thickness/2,extent,.0002]
                pose=np.eye(4)
                pose[1-axis,3]=half_step*.5
                shape=nx.ColliderBuilder.cuboid(*size).build().shared_shape()
                self.viewer.insert_sensor_shape(0,carrier,shape,_pose(nx,pose),[.1,.1,.1,1.])
        for name,size in (('axis_x',[6.,.003,.0002]),('axis_y',[.003,6.,.0002])):
            shape=nx.ColliderBuilder.cuboid(*size).build().shared_shape()
            self.viewer.insert_sensor_shape(0,self.grid[name],shape,nx.Pose.IDENTITY,[.1,.1,.1,1.])
        # These setters apply to existing shapes, so run after all insertions.
        for index,carrier in enumerate(self.grid.values()):
            self.viewer.set_body_casts_shadows(0,carrier,False)
            self.viewer.set_body_segmentation_id(0,carrier,10002+index)

    def _place_presentation_grid(self,visible,style=None,minor=True,distance=2.):
        if getattr(self,'_analytic_grid',False):
            # The PBR overview owns its own grid; its sensor viewer contains
            # only calibrated cameras until a native overview is requested.
            handle=self.cameras.get('overview')
            if handle is None and not visible:return
            self.viewer.set_sensor_grid(handle,visible,style,distance)
            self._presentation_grid_hidden=not visible
            return
        if not visible and getattr(self,'_presentation_grid_hidden',False):
            # Hidden geometry cannot affect RGB/depth. Preserve requested
            # material updates, but do not resend four identical native poses
            # and synchronize the entire viewer twice on every rendered frame.
            if style is not None:
                for name,carrier in self.grid.items():
                    self.viewer.set_body_color(0,carrier,style[name])
            return
        # Invalidate before any native call. If showing/hiding partially fails,
        # the render finally block must still attempt a real hide and sync.
        self._presentation_grid_hidden=False
        for name,carrier in self.grid.items():
            show=visible and (minor or name!='grid_minor')
            height=.0015 if show else -100.
            self.state.set_body_pose(self.viewer,0,carrier,[0.,0.,height],[1.,0.,0.,0.])
            if style is not None:
                self.viewer.set_body_color(0,carrier,style[name])
        if self.grid:
            self.viewer.sync(self.state)
        self._presentation_grid_hidden=not visible

    def render(self, snapshot, camera, view, depth, segmentation=False):
        if camera=='overview' and getattr(self,'presentation',None) is not None:
            result=self.presentation.render(snapshot,camera,view,depth,segmentation)
            self.last_timing=self.presentation.last_timing
            return result
        started=time.perf_counter()
        if snapshot.model_sha256!=self.scene.model_sha256:raise ValueError('Renderer scene revision mismatch')
        if camera not in self.cameras:raise ValueError(f'Unknown camera: {camera}')
        if view.appearance not in OVERVIEW_APPEARANCES:
            raise ValueError('Overview appearance must be day or night')
        if type(view.show_grid) is not bool:raise ValueError('Overview show_grid must be boolean')
        if not math.isfinite(snapshot.sim_time) or type(snapshot.sequence) is not int or snapshot.sequence<0:
            raise ValueError('Invalid scene snapshot timestamp/sequence')
        if not all(math.isfinite(v) for v in snapshot.joint_positions.values()):raise ValueError('Nonfinite snapshot joint')
        poses=dict(snapshot.world_from_links)
        object_poses={}
        if self.environment_contract:
            if not snapshot.environment or snapshot.environment.get('contract')!=self.environment_contract:
                raise ValueError('Renderer environment revision mismatch')
            object_poses=snapshot.environment.get('world_from_objects',{})
            if not self.environment_handles.keys()<=object_poses.keys():raise ValueError('Missing measured environment object pose')
        elif snapshot.environment and snapshot.environment.get('contract',{}).get('id')!='flat':
            raise ValueError('Cannot display a different environment with a flat-scene renderer')
        if not self.handles.keys()<=poses.keys():
            if not self.real_robot:raise ValueError('Missing visual link pose')
            from nexus_model import forward_kinematics
            if self.scene.base_mode=='floating' and 'pelvis' not in poses:
                raise ValueError('Floating scene is missing its measured pelvis transform')
            calculated=forward_kinematics(snapshot.joint_positions,self.scene.base_mode,
                         poses.get('pelvis') if self.scene.base_mode=='floating' else None,**self.urdf_options)
            calculated.update(poses);poses=calculated
        pose_key=repr((poses,snapshot.marker,object_poses))
        if pose_key!=self.last_pose_key:
            for link,handle in self.handles.items():
                matrix=np.asarray(poses[link]);_pose(self.nx,matrix)
                q=wxyz_from_rotation(matrix[:3,:3])
                self.state.set_body_pose(self.viewer,0,handle,matrix[:3,3].tolist(),q.tolist())
            for identifier,handle in self.environment_handles.items():
                matrix=np.asarray(object_poses[identifier]);_pose(self.nx,matrix)
                q=wxyz_from_rotation(matrix[:3,:3])
                self.state.set_body_pose(self.viewer,0,handle,matrix[:3,3].tolist(),q.tolist())
            if snapshot.marker:
                if snapshot.marker.get('side') not in ('left','right'):raise ValueError('Invalid marker side')
                pos=np.asarray(snapshot.marker['position'],dtype=float)
                if pos.shape!=(3,) or not np.isfinite(pos).all():raise ValueError('Invalid target marker')
                color=[.9,.12,.08,1.] if snapshot.marker['side']=='left' else [.08,.25,.9,1.]
                self.viewer.set_body_color(0,self.marker,color)
            else:pos=np.array([0.,0.,-100.])
            self.state.set_body_pose(self.viewer,0,self.marker,pos.tolist(),[1.,0.,0.,0.])
            self.viewer.sync(self.state)
            self.last_pose_key=pose_key
        if camera=='overview':
            if (np.asarray(view.lookat).shape!=(3,) or not np.isfinite(view.lookat).all()
                    or not all(math.isfinite(x) for x in (view.distance,view.azimuth,view.elevation))
                    or not .15<=view.distance<=50 or not -85<=view.elevation<=85):
                raise ValueError('Invalid overview camera')
            self._resize_overview(view)
            azimuth,elevation=map(math.radians,[view.azimuth,view.elevation])
            forward=np.array([math.cos(azimuth)*math.cos(elevation),math.sin(azimuth)*math.cos(elevation),math.sin(elevation)])
            eye=np.asarray(view.lookat)-view.distance*forward
            z=-forward;x=np.cross([0,0,1],z);x/=np.linalg.norm(x);y=np.cross(z,x)
            rotation=np.column_stack([x,y,z])
        else:
            optical=np.asarray(snapshot.world_from_optical.get(camera),dtype=float)
            if optical.shape!=(4,4):
                optical=np.asarray(poses.get(camera+'_camera_optical'),dtype=float)
            _pose(self.nx,optical)
            eye=optical[:3,3];rotation=optical[:3,:3]@np.diag([1.,-1.,-1.])
        self.viewer.set_sensor_camera_pose(self.cameras[camera],eye.tolist(),wxyz_from_rotation(rotation).tolist())
        prepared=time.perf_counter()
        # render_sensor_camera completes GPU submission AND readback before
        # returning the arrays; timings around this call are not submit-only.
        style=OVERVIEW_APPEARANCES[view.appearance] if camera=='overview' else self.recipe
        handle=self.cameras[camera]
        self.viewer.set_sensor_camera_ambient(handle,style['ambient'])
        self.viewer.set_sensor_camera_ambient_color(handle,style['ambient_color'])
        self.viewer.set_sensor_camera_background(handle,style['background'])
        if self.floor is not None:
            self.viewer.set_body_color(0,self.floor,style['floor_rgba'])
        try:
            self._place_overview_floor(camera=='overview',style)
            self._place_presentation_grid(camera=='overview' and view.show_grid,style if camera=='overview' else None,
                                          minor=view.distance<=5.,distance=view.distance)
            raw=self.viewer.render_sensor_camera(handle,depth=depth,segmentation=segmentation,_borrow=True)
        finally:
            # Native readback above completes before restoring global floor
            # material and this camera's settings. Sampling retains its recipe
            # even when the next request follows a night-mode inspection frame.
            self.viewer.set_sensor_camera_ambient(handle,self.recipe['ambient'])
            self.viewer.set_sensor_camera_ambient_color(handle,self.recipe['ambient_color'])
            self.viewer.set_sensor_camera_background(handle,self.recipe['background'])
            if self.floor is not None:
                self.viewer.set_body_color(0,self.floor,self.recipe['floor_rgba'])
            self._place_overview_floor(False)
            self._place_presentation_grid(False)
        readback=time.perf_counter()
        # Overview's identity projection can retain its immutable native
        # response; calibrated observations still detach after ray mapping.
        rgb,metric,labels=self.projections[camera].remap(*raw,_copy_identity=camera!='overview')
        if camera!='overview':metric=mask_sensor_depth(metric,self.recipe,self.scene.cameras[camera])
        if depth and (metric.dtype!=np.float32 or not np.isfinite(metric).all() or (metric<0).any()):
            raise RuntimeError('Nexus returned invalid optical-Z depth')
        if segmentation and (labels is None or labels.dtype!=np.uint32):
            raise RuntimeError('Nexus returned invalid per-body segmentation ids')
        frame=RenderedFrame(snapshot.model_sha256,snapshot.sequence,snapshot.sim_time,camera,rgb,metric)
        frame.validate(self.scene,snapshot,camera,depth,view)
        self.last_timing=dict(camera=camera,prepare_ms=1000*(prepared-started),
                              native_render_readback_ms=1000*(readback-prepared),
                              remap_ms=1000*(time.perf_counter()-readback))
        # Distinguish GPU readback from the full IPC round trip above.
        transport_timing=getattr(self.viewer,'last_transport_timing',None)
        if transport_timing:
            self.last_timing['native_channels']=dict(transport_timing)
        if camera=='overview':
            self.last_timing['overview_presentation']=dict(resolution=[frame.rgb.shape[1],frame.rgb.shape[0]],
                projection=self.projections['overview'].info(),live_cameras=self.viewer.num_sensor_cameras(),
                show_grid=view.show_grid)
        return frame,labels


def _worker(connection, scene, rgb_name, rgb_capacity):
    memory=None;native=None
    try:
        memory=shared_memory.SharedMemory(name=rgb_name)
        native=_NexusScene(scene)
        connection.send(('ready',native.metadata))
        while True:
            command=connection.recv()
            if command[0]=='close':break
            try:
                frame,labels=native.render(*command[1:])
                connection.send(('ok',_write_shared_rgb(frame,labels,native.last_timing,memory,rgb_capacity)))
            except Exception as error:
                connection.send(('error',f'{type(error).__name__}: {error}'))
    except EOFError:pass
    except BaseException:
        try:connection.send(('error',traceback.format_exc(limit=6)))
        except Exception:pass
    finally:
        if native is not None:
            for resource in (getattr(native,'presentation',None), getattr(native,'viewer',None)):
                if resource is not None:
                    try:resource.close()
                    except Exception:traceback.print_exc()
        connection.close()
        # The creating parent owns unlink. A spawned child shares its resource
        # tracker on POSIX, so unregistering/unlinking here would race the owner.
        if memory is not None:memory.close()


class NexusRenderer:
    def __init__(self, scene, *, timeout_seconds=60., _worker_target=None):
        if scene.observation_profile not in SENSOR_PROFILES:raise ValueError('Nexus requires an explicit supported Nexus sensor profile')
        observation_contract(scene.observation_profile)
        self.scene=scene;self.timeout=timeout_seconds;self.lock=threading.RLock();self.closed=False
        self.metadata_lock=threading.Lock()
        self._rgb_memory=None;self.connection=None;self.process=None
        context=multiprocessing.get_context('spawn')
        child=None
        try:
            self._rgb_memory=shared_memory.SharedMemory(create=True,size=RGB_SHARED_CAPACITY)
            self.connection,child=context.Pipe()
            self.process=context.Process(target=_worker_target or _worker,
                args=(child,scene,self._rgb_memory.name,RGB_SHARED_CAPACITY),name='g1-nexus-render',daemon=True)
            self.process.start();child.close();child=None
            kind,value=self._receive()
            if kind!='ready':raise RuntimeError(value)
            self.metadata=value
            self.metadata['rgb_transport']=dict(id=RGB_SHARED_PROTOCOL,capacity_bytes=RGB_SHARED_CAPACITY)
        except BaseException:
            if child is not None:child.close()
            self.close();raise

    def _receive(self):
        if not self.connection.poll(self.timeout):
            self.close();raise TimeoutError('Nexus rendering worker did not finish within its deadline')
        try:return self.connection.recv()
        except (EOFError,OSError) as error:
            self.close();raise RuntimeError('Nexus rendering worker exited unexpectedly') from error

    def info(self):
        # A tiny metadata lock, never the GPU/IPC lock: physics status polling
        # must not wait for a preview readback running on another thread.
        with self.metadata_lock:return copy.deepcopy(self.metadata)

    def render(self,snapshot,camera,view,*,depth):
        return self.render_channels(snapshot,camera,view,depth=depth,segmentation=False)[0]

    def render_display(self,snapshot,view):
        """Freeze an overview directly from shared RGB under the renderer lock."""
        from display_frame import OverviewFrame
        with self.lock:
            frame,_=self.render_channels(snapshot,'overview',view,_borrow_rgb=True)
            frame.validate(self.scene,snapshot,'overview',False,view)
            image=OverviewFrame(frame.rgb)
            # Returned pixels retain the immutable image, never the reusable
            # shared allocation. Later RGB-D requests cannot overwrite them.
            pixels=np.frombuffer(image.raw,dtype=np.uint8,offset=12).reshape(frame.rgb.shape)
            return RenderedFrame(frame.model_sha256,frame.sequence,frame.sim_time,frame.camera,pixels),image

    def render_channels(self,snapshot,camera,view,*,depth=False,segmentation=False,_borrow_rgb=False):
        with self.lock:
            if self.closed:raise RuntimeError('Nexus renderer is closed')
            try:self.connection.send(('render',snapshot,camera,view,depth,segmentation))
            except (BrokenPipeError,EOFError,OSError) as error:
                self.close();raise RuntimeError('Nexus rendering worker connection failed') from error
            kind,value=self._receive()
            if kind!='ok':raise RuntimeError(value)
            if isinstance(value,dict) and value.get('transport')==RGB_SHARED_PROTOCOL:
                try:
                    memory=getattr(self,'_rgb_memory',None)
                    if memory is None:raise RuntimeError('Shared RGB transfer allocation is unavailable')
                    frame,labels,timing=_read_shared_rgb(value,memory,_detach=not _borrow_rgb)
                except Exception:
                    self.close();raise
            else:
                # Keep finite __new__ fixtures and legacy in-process test
                # responses usable. Production workers always send shared RGB.
                if not isinstance(value,(tuple,list)) or len(value)!=3:
                    self.close();raise RuntimeError('Invalid Nexus RGB transfer response')
                frame,labels,timing=value
            with self.metadata_lock:
                self.metadata['last_render_timing']=timing
                if 'overview_presentation' in timing:
                    self.metadata['overview_presentation']=copy.deepcopy(timing['overview_presentation'])
            return frame,labels

    def close(self):
        # A concurrent preview may be blocked in native readback. Do not wait
        # its full request deadline while the physics owner is closing a view.
        acquired=self.lock.acquire(timeout=2.)
        if not acquired:
            self.abort_pending()
            acquired=self.lock.acquire(timeout=2.)
        if not acquired:raise RuntimeError('Nexus renderer could not release its in-flight request')
        try:
            if self.closed:return
            self.closed=True
            process=getattr(self,'process',None);connection=getattr(self,'connection',None)
            try:
                if process is not None and process.is_alive() and connection is not None:connection.send(('close',))
            except (BrokenPipeError,EOFError,OSError):pass
            if process is not None and process.pid is not None:
                process.join(timeout=5.)
                if process.is_alive():process.terminate();process.join(timeout=5.)
                if process.is_alive():process.kill();process.join(timeout=5.)
                if process.is_alive():raise RuntimeError('Could not terminate Nexus rendering worker')
        finally:
            try:
                connection=getattr(self,'connection',None)
                try:
                    if getattr(self,'closed',False) and connection is not None:connection.close()
                finally:
                    if getattr(self,'closed',False):self._release_rgb_memory()
            finally:self.lock.release()

    def _release_rgb_memory(self):
        memory=getattr(self,'_rgb_memory',None)
        if memory is None:return
        self._rgb_memory=None
        try:memory.close()
        finally:
            try:memory.unlink()
            except FileNotFoundError:pass

    def abort_pending(self):
        """Interrupt this adapter's own render child without waiting for IPC lock."""
        try:
            if self.process.is_alive():self.process.terminate()
        except (ProcessLookupError,OSError):pass
        # An idle abort can release immediately. During a blocked readback its
        # owning thread wakes on EOF and closes under this same lock; never
        # unmap bytes concurrently with a parent-side copy.
        if self.lock.acquire(blocking=False):
            try:self.close()
            finally:self.lock.release()
