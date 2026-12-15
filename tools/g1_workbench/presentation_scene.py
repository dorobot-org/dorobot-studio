"""Presentation adapter over the same kiss3d generation used by Nexus.

Only detached scene snapshots cross this boundary. It owns no live robot,
controller, collision solver, task, camera recording or background service.
"""
import math
import time
import numpy as np
from presentation_geometry import VisualMesh
from presentation_materials import (DIRECTORY,library,material_for,mesh_for,
    visible,surface_parameters,material_channels,environment_light,profile_info)
from rendering import RenderedFrame,overview_frame_size
from spatial import rotation_from_rpy

RENDER_FROM_WORLD=np.eye(4)
RENDER_FROM_WORLD[:3,:3]=rotation_from_rpy([-math.pi/2,0.,0.])


def overview_near_clip(distance):
    """Preserve millimetric floor layers at room scale without clipping close inspection."""
    return max(.01,min(.08,float(distance)*.01))


def stl_normals(vertices,triangles):
    """Smooth only adjacent, similarly oriented STL facets, preserving hard seams."""
    points=np.asarray(vertices,dtype=float);faces=np.asarray(triangles,dtype=np.int64)
    _,group=np.unique(np.round(points,8),axis=0,return_inverse=True)
    normal=np.cross(points[faces[:,1]]-points[faces[:,0]],points[faces[:,2]]-points[faces[:,0]])
    length=np.linalg.norm(normal,axis=1);normal/=np.maximum(length[:,None],1e-20)
    # Quantized normal hemispheres prevent perpendicular box faces from being
    # averaged together. Real bevels remain geometry, never inflated colliders.
    per_corner=np.repeat(normal,3,axis=0)
    buckets=np.round(per_corner*3).astype(np.int16)
    keys=np.column_stack((group[faces.reshape(-1)],buckets))
    _,smooth=np.unique(keys,axis=0,return_inverse=True)
    sums=np.zeros((smooth.max()+1,3));np.add.at(sums,smooth,per_corner)
    sums/=np.maximum(np.linalg.norm(sums,axis=1)[:,None],1e-20)
    output=np.zeros_like(points);output[faces.reshape(-1)]=sums[smooth]
    return output.tolist()


def primitive_mesh(kind,parameters):
    """Non-box URDF/prop primitives in the native Y-axis convention."""
    vertices=[];normals=[];uvs=[];triangles=[];segments=32
    if kind=='cylinder':
        radius=float(parameters['radius']);half=float(parameters['length'])/2
        for y in [-half,half]:
            for i in range(segments+1):
                a=2*math.pi*i/segments;normal=[math.cos(a),0.,math.sin(a)]
                vertices.append([radius*normal[0],y,radius*normal[2]]);normals.append(normal);uvs.append([i/segments,float(y>0)])
        for i in range(segments):
            a=i;b=i+1;c=i+segments+1;d=c+1
            triangles.extend([[a,c,b],[b,c,d]])
        for sign in [-1,1]:
            start=len(vertices);vertices.append([0.,sign*half,0.]);normals.append([0.,sign,0.]);uvs.append([.5,.5])
            for i in range(segments):
                a=2*math.pi*i/segments;vertices.append([radius*math.cos(a),sign*half,radius*math.sin(a)])
                normals.append([0.,sign,0.]);uvs.append([.5+.5*math.cos(a),.5+.5*math.sin(a)])
            for i in range(segments):
                tri=[start,start+1+i,start+1+(i+1)%segments]
                triangles.append(tri if sign<0 else tri[::-1])
    elif kind=='sphere':
        radius=float(parameters['radius']);rings=16
        for j in range(rings+1):
            phi=math.pi*j/rings
            for i in range(segments+1):
                a=2*math.pi*i/segments;n=[math.sin(phi)*math.cos(a),math.cos(phi),math.sin(phi)*math.sin(a)]
                normals.append(n);vertices.append((radius*np.asarray(n)).tolist());uvs.append([i/segments,j/rings])
        for j in range(rings):
            for i in range(segments):
                a=j*(segments+1)+i;b=a+1;c=a+segments+1;d=c+1
                if j>0:triangles.append([a,b,c])
                if j<rings-1:triangles.append([b,d,c])
    else:raise ValueError(f'Unsupported presentation primitive: {kind}')
    return VisualMesh(vertices,triangles,uvs),normals


class PresentationScene:
    def __init__(self,scene,*,native_factory=None,startup_phase=None):
        started=time.perf_counter()
        from assets import ASSETS
        from presentation_native import load
        from nexus_model import visual_descriptions,resolve_mesh_path,optional_visual_mesh_status,stl_mesh
        from environment_runtime import shape_matrix
        from scene_profiles import linear_rgba
        self.scene=scene;self.bindings=[];self.last_pose_key=None;self.last_timing={};self.closed=False
        self.gpu_previous_poses={}
        self.urdf_options, mesh_root=scene.robot_assets()
        from environment_catalog import environment_contract
        self.environment_contract=environment_contract(scene.environment)
        self.object_ids={item['id'] for item in scene.environment['objects']}
        self.grid_keys=[];self.grid_visible=False
        factory=native_factory or load().PresentationRenderer
        if startup_phase:startup_phase('scene_contract_and_assets',started)
        started=time.perf_counter()
        self.native=factory(scene.overview_width,scene.overview_height,str(environment_light()))
        try:
            if startup_phase:startup_phase('native_factory',started)
            started=time.perf_counter()
            from presentation_lighting import workshop_lighting
            lighting=workshop_lighting(scene.environment,RENDER_FROM_WORLD[:3,:3])
            if lighting:self.native.configure_lighting(**lighting)
            link_ids={}
            if 'zealot_walk23' in scene.assets:
                from zealot_walk23_scene import walk23_visuals
                visuals=walk23_visuals(scene)
            elif 'zealot_reference' in scene.assets:
                from zealot_scene import reference_visuals
                visuals=reference_visuals(scene)
            else:visuals=visual_descriptions(**self.urdf_options)
            for index,visual in enumerate(visuals):
                key=f'robot/{index}';kind=visual['kind'];parameters=visual['parameters'];local=visual['pose'].copy();normals=None
                if kind=='mesh':
                    filename=parameters['filename']
                    path=resolve_mesh_path(filename,mesh_root if self.urdf_options else ASSETS,optional=not self.urdf_options)
                    if path is None:continue
                    vertices,indices=stl_mesh(path,tuple(map(float,parameters.get('scale','1 1 1').split())))
                    mesh=VisualMesh(np.asarray(vertices).tolist(),np.asarray(indices).tolist(),[])
                    normals=stl_normals(vertices,indices)
                elif kind=='box':mesh=mesh_for(dict(kind='box',size=list(map(float,parameters['size'].split()))))
                else:
                    mesh,normals=primitive_mesh(kind,parameters)
                    if kind=='cylinder':local[:3,:3]=local[:3,:3]@rotation_from_rpy([math.pi/2,0,0])
                link_ids.setdefault(visual['link'],len(link_ids)+1)
                surface=dict(metallic=.65,roughness=.32,reflectance=.5) if 'finger' in visual['link'] else dict(metallic=0.,roughness=.48,reflectance=.45)
                self.native.add_mesh(key,mesh.vertices,mesh.triangles,uvs=mesh.uvs or None,normals=normals,
                    rgba=visual['rgba'],segmentation_id=link_ids[visual['link']],**surface)
                self.bindings.append((key,'robot',visual['link'],local))
            if startup_phase:startup_phase('robot_visuals_and_upload',started,count=len(self.bindings))
            started=time.perf_counter()
            for index,item in enumerate(scene.environment['objects']):
                if not visible(item):continue
                for visual_index,spec in enumerate(item['visuals']):
                    key=f'environment/{item["id"]}/{visual_index}';material_key=material_for(item,visual_index)
                    material=library()[material_key] if material_key else None;mesh=mesh_for(spec,material,semantic=item['semantic']);normals=None
                    if mesh is None:mesh,normals=primitive_mesh(spec['kind'],spec)
                    channels=material_channels(material_key) if material else ()
                    texture={argument:str(DIRECTORY/material[channel]) for channel,argument in
                        [('base_color','texture_path'),('normal','normal_path'),('roughness','roughness_path')] if channel in channels}
                    rgba=[1.,1.,1.,1.] if 'base_color' in channels else linear_rgba(spec['color'].lstrip('#'))
                    surface=surface_parameters(material_key)
                    if not material and item['semantic'] in ('painted-metal','cabinet','equipment-housing','workstation-panel','worktable'):
                        surface=dict(metallic=0.,roughness=.44,reflectance=.38)
                    emissive=[0.,0.,0.]
                    if item['semantic']=='window-pane':
                        surface=dict(metallic=0.,roughness=.28,reflectance=.5);emissive=[.16,.19,.21]
                    elif item['semantic']=='lamp-diffuser':emissive=[.45,.4,.31]
                    elif item['semantic']=='display':emissive=[value*.12 for value in rgba[:3]]
                    self.native.add_mesh(key,mesh.vertices,mesh.triangles,uvs=mesh.uvs or None,normals=normals,
                        rgba=rgba,segmentation_id=20000+index,**surface,**texture,emissive=emissive,
                        casts_shadows=item['semantic'] not in ('window-pane','lamp-diffuser','display'))
                    self.bindings.append((key,'environment',item['id'],shape_matrix(spec)))
            if scene.environment['id']=='flat' and not scene.environment['objects']:
                # Visual counterpart of the flat scene's collision plane.
                mesh=mesh_for(dict(kind='box',size=[200.,200.,.1]))
                self.native.add_mesh('reference/floor',mesh.vertices,mesh.triangles,uvs=mesh.uvs or None,
                    rgba=[.48,.5,.53,1.],roughness=.75,metallic=0.,reflectance=.35,
                    segmentation_id=10000,casts_shadows=False)
                floor=np.eye(4);floor[2,3]=-.05
                self.native.set_transform('reference/floor',(RENDER_FROM_WORLD@floor).reshape(-1).tolist())
            for side,color in [('left',[.9,.12,.08,1.]),('right',[.08,.25,.9,1.])]:
                mesh,normals=primitive_mesh('sphere',dict(radius=.018))
                self.native.add_mesh('marker/'+side,mesh.vertices,mesh.triangles,uvs=mesh.uvs,normals=normals,rgba=color,segmentation_id=10001)
                self.native.set_visible('marker/'+side,False)
            from presentation_geometry import beveled_box
            for axis in (() if hasattr(self.native,'set_editor_grid') else (0,1)):
                for i in range(-12,13):
                    name=f'grid/{axis}/{i}';size=[12.,.004,.0002] if axis==0 else [.004,12.,.0002]
                    mesh=beveled_box(size,0);color=linear_rgba('b35a50' if i==0 and axis==0 else '55956b' if i==0 else '6f7c8c')
                    self.native.add_mesh(name,mesh.vertices,mesh.triangles,rgba=color,segmentation_id=10002+axis)
                    transform=np.eye(4);transform[1-axis,3]=i*.5;transform[2,3]=.002
                    self.native.set_transform(name,(RENDER_FROM_WORLD@transform).reshape(-1).tolist());self.native.set_visible(name,False);self.grid_keys.append(name)
            if startup_phase:startup_phase('environment_visuals_and_upload',started,count=len(self.bindings))
            self.metadata=dict(profile_info(),native=self.native.info(),lighting=lighting)
            if not self.urdf_options:
                presentation_assets=optional_visual_mesh_status(ASSETS)
                if presentation_assets:self.metadata['presentation_assets']=presentation_assets
        except BaseException:self.close();raise

    def render(self,snapshot,camera,view,depth,segmentation=False,*,gpu_slot=None,pose_serial=None):
        if self.closed:raise RuntimeError('Presentation renderer is closed')
        if camera!='overview':raise ValueError('Presentation does not own policy cameras')
        if snapshot.model_sha256!=self.scene.model_sha256:raise ValueError('Presentation model revision mismatch')
        if (not math.isfinite(snapshot.sim_time) or type(snapshot.sequence) is not int or snapshot.sequence<0
                or not all(math.isfinite(value) for value in snapshot.joint_positions.values())):raise ValueError('Invalid presentation snapshot')
        if not snapshot.environment or snapshot.environment.get('contract')!=self.environment_contract:raise ValueError('Presentation environment revision mismatch')
        if view.appearance not in ('day','night') or type(view.show_grid) is not bool:raise ValueError('Invalid presentation appearance')
        poses=snapshot.world_from_links;objects=(snapshot.environment or {}).get('world_from_objects',{})
        if set(objects)!=self.object_ids:raise ValueError('Presentation object states differ from environment')
        links={parent for _,kind,parent,_ in self.bindings if kind=='robot'}
        if not links<=poses.keys():
            if 'zealot_reference' in self.scene.assets or 'zealot_walk23' in self.scene.assets:
                raise ValueError('Reference presentation is missing measured rigid-body poses')
            from nexus_model import forward_kinematics
            if self.scene.base_mode=='floating' and 'pelvis' not in poses:raise ValueError('Floating scene is missing its measured pelvis transform')
            calculated=forward_kinematics(snapshot.joint_positions,self.scene.base_mode,poses.get('pelvis') if self.scene.base_mode=='floating' else None,**self.urdf_options)
            calculated.update(poses);poses=calculated
        key=pose_serial if pose_serial is not None else repr((poses,objects,snapshot.marker))
        started=time.perf_counter()
        if key!=self.last_pose_key:
            changed=None
            if pose_serial is not None:
                current={(kind,parent):matrix for kind,source in (('robot',poses),('environment',objects))
                         for parent,matrix in source.items()}
                changed={name for name,matrix in current.items()
                         if name not in self.gpu_previous_poses or not np.array_equal(matrix,self.gpu_previous_poses[name])}
                self.gpu_previous_poses=current
            for name,kind,parent,local in self.bindings:
                source=poses if kind=='robot' else objects
                if parent not in source:raise ValueError(f'Missing presentation pose: {parent}')
                if changed is not None and (kind,parent) not in changed:continue
                matrix=RENDER_FROM_WORLD@np.asarray(source[parent],dtype=float)@local
                if matrix.shape!=(4,4) or not np.isfinite(matrix).all():raise ValueError('Invalid presentation transform')
                self.native.set_transform(name,matrix.reshape(-1).tolist())
            marker=snapshot.marker
            if marker is not None and marker.get('side') not in ('left','right'):raise ValueError('Invalid presentation target side')
            for side in ('left','right'):
                active=marker is not None and marker.get('side')==side
                self.native.set_visible('marker/'+side,active)
                if active:
                    position=np.asarray(marker['position'],dtype=float)
                    if position.shape!=(3,) or not np.isfinite(position).all():raise ValueError('Invalid presentation target')
                    matrix=np.eye(4);matrix[:3,3]=position;self.native.set_transform('marker/'+side,(RENDER_FROM_WORLD@matrix).reshape(-1).tolist())
            self.last_pose_key=key
        if hasattr(self.native,'set_editor_grid'):
            from scene_profiles import OVERVIEW_APPEARANCES
            style=OVERVIEW_APPEARANCES[view.appearance]
            self.native.set_editor_grid(view.show_grid,view.distance,[style[name] for name in ('grid_major','grid_minor','axis_x','axis_y')])
        elif self.grid_visible!=view.show_grid:
            for name in self.grid_keys:self.native.set_visible(name,view.show_grid)
            self.grid_visible=view.show_grid
        width,height=overview_frame_size(self.scene,view)
        a,e=map(math.radians,[view.azimuth,view.elevation]);forward=np.array([math.cos(a)*math.cos(e),math.sin(a)*math.cos(e),math.sin(e)])
        eye=np.asarray(view.lookat)-view.distance*forward
        rotation=RENDER_FROM_WORLD[:3,:3];eye=rotation@eye;target=rotation@np.asarray(view.lookat)
        prepared=time.perf_counter()
        gpu_options=dict(gpu_output=True,gpu_slot=gpu_slot) if gpu_slot is not None else {}
        result=self.native.render(width,height,eye.tolist(),target.tolist(),[0.,1.,0.],math.radians(45.),overview_near_clip(view.distance),100.,
            appearance=view.appearance,depth=depth,segmentation=segmentation,**gpu_options)
        if gpu_slot is not None:return result
        rgb=np.frombuffer(result['rgb'],np.uint8).reshape(height,width,3)
        metric=np.frombuffer(result['depth'],dtype='<f4').reshape(height,width) if result.get('depth') is not None else None
        labels=np.frombuffer(result['segmentation'],dtype='<u4').reshape(height,width) if result.get('segmentation') is not None else None
        frame=RenderedFrame(snapshot.model_sha256,snapshot.sequence,snapshot.sim_time,camera,rgb,metric)
        frame.validate(self.scene,snapshot,camera,depth,view)
        self.last_timing=dict(camera=camera,prepare_ms=(prepared-started)*1000,native_render_readback_ms=(time.perf_counter()-prepared)*1000,remap_ms=0.,
            overview_presentation=dict(resolution=[width,height],live_cameras=1,show_grid=view.show_grid,native=self.native.info()))
        return frame,labels

    def close(self):
        if not self.closed:
            self.closed=True;self.native.close()
