"""Pinhole ray mapping, native RGB-D geometry and owned-worker lifecycle."""
from test_support import requires_gpu_test
import importlib.util
from native_simulation import current as native_simulation_current
import json
import multiprocessing
import threading
import time
import unittest
from dataclasses import replace
from unittest.mock import Mock,patch
import numpy as np
from assets import ASSETS
from render_nexus import CameraProjection,NexusRenderer,_NexusScene,PROFILE
from rendering import SceneDescription,SceneSnapshot,OrbitView,renderer_provenance
from scene_profiles import observation_contract,normalize_observation_contract

NATIVE=native_simulation_current()


class ProjectionTests(unittest.TestCase):
    def test_anisotropic_decentred_rays_match_requested_intrinsics(self):
        p=CameraProjection.calibrated(640,480,[[337.,0,307.],[0,433.,223.],[0,0,1]])
        x,y=p.coordinates()
        np.testing.assert_allclose((x+.5-p.native_width/2)/p.focal,(np.arange(640)+.5-307)/337,atol=1e-15)
        np.testing.assert_allclose((y+.5-p.native_height/2)/p.focal,(np.arange(480)+.5-223)/433,atol=1e-15)
        self.assertGreater(p.native_width,640);self.assertGreater(p.native_height,480)

    def test_identity_and_nearest_auxiliary_channels_preserve_labels(self):
        p=CameraProjection.calibrated(8,6,[[5.,0,4.],[0,5.,3.],[0,0,1]])
        rgb=np.arange(8*6*3,dtype=np.uint8).reshape(6,8,3);depth=np.ones((6,8),np.float32)
        labels=np.indices((6,8))[1].astype(np.uint32)
        result=p.remap(rgb,depth,labels)
        for before,after in zip((rgb,depth,labels),result):np.testing.assert_array_equal(before,after)
        p=CameraProjection.calibrated(8,6,[[3.,0,4.],[0,5.,3.],[0,0,1]])
        rgb=np.zeros((p.native_height,p.native_width,3),np.uint8)
        labels=np.where(np.indices(rgb.shape[:2])[1]<p.native_width//2,7,13).astype(np.uint32)
        _,_,mapped=p.remap(rgb,None,labels)
        self.assertEqual(set(np.unique(mapped)),{7,13})

    def test_bilinear_rgb_samples_the_same_calibrated_pixel_centres(self):
        p=CameraProjection.calibrated(64,48,[[37.,0,29.],[0,43.,21.],[0,0,1]])
        x,y=p.coordinates()
        grid=np.indices((p.native_height,p.native_width))
        rgb=np.stack([grid[1]*2,grid[0]*2,grid[1]+grid[0]],axis=2).astype(np.uint8)
        mapped,_,_=p.remap(rgb)
        expected=np.stack([np.broadcast_to(x*2,(48,64)),np.broadcast_to(y[:,None]*2,(48,64)),x+y[:,None]],axis=2)
        self.assertLessEqual(np.abs(mapped.astype(float)-expected).max(),1.01)

    def test_invalid_calibration_and_legacy_appearance_are_rejected(self):
        for matrix in ([[0.,0,2],[0,3,2],[0,0,1]],[[3.,1,2],[0,3,2],[0,0,1]],[[3.,0,-1],[0,3,2],[0,0,1]]):
            with self.assertRaises(ValueError):CameraProjection.calibrated(4,4,matrix)
        with self.assertRaisesRegex(ValueError,'explicit'):
            NexusRenderer(SceneDescription('old',{}, {},observation_profile='legacy-v1'))
        value=observation_contract(PROFILE)
        self.assertEqual(normalize_observation_contract(value),value)
        with self.assertRaises(ValueError):normalize_observation_contract(dict(value,visual_revision='fake'))

    def test_timeout_closes_owned_worker_instead_of_leaking_viewer(self):
        renderer=NexusRenderer.__new__(NexusRenderer)
        renderer.lock=threading.RLock();renderer.closed=False;renderer.timeout=.01
        renderer.connection=Mock();renderer.connection.poll.return_value=False
        renderer.process=Mock();renderer.process.is_alive.side_effect=[True,True,False,False]
        with self.assertRaises(TimeoutError):renderer._receive()
        renderer.process.terminate.assert_called_once()
        renderer.connection.close.assert_called_once();self.assertTrue(renderer.closed)

    def test_concurrent_close_interrupts_a_blocked_readback_without_waiting_60_seconds(self):
        entered=threading.Event();terminated=threading.Event()
        renderer=NexusRenderer.__new__(NexusRenderer)
        renderer.lock=threading.RLock();renderer.closed=False;renderer.timeout=60.
        renderer.connection=Mock();renderer.process=Mock()
        def poll(_):entered.set();terminated.wait(5);return True
        renderer.connection.poll.side_effect=poll;renderer.connection.recv.side_effect=EOFError()
        renderer.process.is_alive.side_effect=lambda:not terminated.is_set()
        renderer.process.terminate.side_effect=terminated.set
        errors=[]
        def render():
            try:renderer.render(None,'head',OrbitView(),depth=False)
            except RuntimeError as error:errors.append(str(error))
        thread=threading.Thread(target=render);thread.start();self.assertTrue(entered.wait(1))
        started=time.monotonic();renderer.close();thread.join(1)
        self.assertLess(time.monotonic()-started,4.)
        self.assertFalse(thread.is_alive());self.assertTrue(renderer.closed)
        self.assertTrue(terminated.is_set());self.assertTrue(errors)


@unittest.skipUnless(NATIVE,'Pinned Rust sensor executable missing or stale')
@requires_gpu_test
class NativeRenderingTests(unittest.TestCase):
    def test_corrected_nearfield_rgb_depth_and_body_labels_match_for_all_three_cameras(self):
        from scene_profiles import DEFAULT_SENSOR_PROFILE
        from spatial import transform
        width,height=160,120;fx,fy,cx,cy=84.,108.,77.,55.
        cameras={name:dict(width=width,height=height,intrinsics=[[fx,0,cx],[0,fy,cy],[0,0,1]],near=near,far=far)
                 for name,near,far in (('head',.1,10.),('left_wrist',.07,.5),('right_wrist',.07,.5))}
        scene=SceneDescription('nearfield',{},cameras,width=width,height=height,observation_profile=DEFAULT_SENSOR_PROFILE,
            overview_width=width,overview_height=height)
        visuals=[dict(link=name,kind='box',parameters={'size':size},pose=np.eye(4),rgba=color)
            for name,size,color in (('front','.018 .018 .004',[.8,.08,.03,1]),('behind','.12 .12 .004',[.02,.05,.8,1]),
                ('outside-near','.01 .01 .002',[.8,.8,.02,1]),('outside-far','.01 .01 .002',[.02,.8,.1,1]))]
        native=_NexusScene(scene,_visuals=visuals,_floor=False);results=[]
        try:
            for name,spec in cameras.items():
                for label,front in (('below-historical-cutoff',spec['near']*1.1),('above-historical-cutoff',2*spec['near']*spec['far']/(spec['near']+spec['far'])+.02)):
                    poses={key:transform(position,np.eye(3)).tolist() for key,position in (
                        ('front',[.003,-.002,front+.002]),('behind',[0.,0.,min(spec['far']*.8,front+.15)]),
                        ('outside-near',[-.018,0.,spec['near']*.7]),('outside-far',[.02,0.,spec['far']+.02]))}
                    snapshot=SceneSnapshot('nearfield',1,.1,{},poses,{key:np.eye(4).tolist() for key in cameras},None)
                    frame,labels=native.render(snapshot,name,OrbitView(),True,True)
                    from assets import ROOT
                    evidence=ROOT/'tmp/g1-posture-v3/nearfield-frames';evidence.mkdir(parents=True,exist_ok=True)
                    from PIL import Image
                    Image.fromarray(frame.rgb).save(evidence/f'{name}-{label}.png')
                    np.savez_compressed(evidence/f'{name}-{label}.npz',depth=frame.depth,segmentation=labels)
                    front_id=native.segmentation_ids['front'];mask=labels==front_id
                    self.assertGreater(mask.sum(),8,(name,label))
                    depth=float(np.median(frame.depth[mask]));self.assertAlmostEqual(depth,front,places=5)
                    # RGB is bilinear/MSAA while labels use nearest sampling;
                    # test the opaque interior, excluding their edge footprint.
                    interior=mask.copy()
                    for dy in (-1,0,1):
                        for dx in (-1,0,1):interior&=np.roll(mask,(dy,dx),(0,1))
                    self.assertGreater(interior.sum(),2,(name,label))
                    self.assertTrue((frame.rgb[interior][:,0]>frame.rgb[interior][:,2]).mean()>.95,(name,label))
                    self.assertNotIn(native.segmentation_ids['outside-near'],np.unique(labels))
                    self.assertNotIn(native.segmentation_ids['outside-far'],np.unique(labels))
                    v,u=np.where(mask);expected=[fx*.003/front+cx,fy*(-.002)/front+cy]
                    self.assertLess(np.linalg.norm(np.asarray([u.mean()+.5,v.mean()+.5])-expected),1.)
                    # Binary and base64 carry the same numeric channels.
                    native.viewer._binary_channels=False
                    fallback,fallback_labels=native.render(snapshot,name,OrbitView(),True,True)
                    native.viewer._binary_channels=True
                    np.testing.assert_array_equal(frame.depth,fallback.depth);np.testing.assert_array_equal(labels,fallback_labels)
                    results.append(dict(camera=name,range=label,front_depth_m=front,measured_depth_m=depth,front_pixels=int(mask.sum())))
            self.assertEqual(native.metadata['sensor_projection']['clip_depth_range'],'zero-to-one')
            from assets import ROOT
            destination=ROOT/'tmp/g1-posture-v3/corrected-nearfield-test.json';destination.parent.mkdir(parents=True,exist_ok=True)
            destination.write_text(json.dumps(dict(schema='dorobot.corrected-nearfield-test.v1',observation_profile=native.contract,results=results),indent=2)+'\n',encoding='utf-8')
        finally:native.viewer.close()

    def test_off_axis_targets_have_calibrated_pixels_metric_z_and_discrete_ids(self):
        width,height=256,192;fx,fy,cx,cy=140.,180.,117.,83.
        spec=dict(width=width,height=height,intrinsics=[[fx,0,cx],[0,fy,cy],[0,0,1]],near=.1,far=10.)
        scene=SceneDescription('calibration',{}, {'test':spec},width=width,height=height,
            overview_width=width,overview_height=height,observation_profile=PROFILE)
        visuals=[];poses={}
        for i,position in enumerate([[-.4,-.3,2.],[.3,.25,2.5]]):
            name=str(i);pose=np.eye(4);pose[:3,3]=position;poses[name]=pose.tolist()
            visuals.append(dict(link=name,kind='box',parameters={'size':'.12 .12 .02'},pose=np.eye(4),rgba=[.8,.3,.2,1]))
        native=_NexusScene(scene,_visuals=visuals,_floor=False)
        snapshot=SceneSnapshot('calibration',1,.1,{},poses,{'test':np.eye(4).tolist()},None)
        frame,seg=native.render(snapshot,'test',OrbitView(),True,True)
        self.assertTrue(native.viewer._binary_channels)
        native.viewer._binary_channels=False
        legacy,legacy_seg=native.render(snapshot,'test',OrbitView(),True,True)
        native.viewer._binary_channels=True
        np.testing.assert_array_equal(frame.rgb,legacy.rgb)
        np.testing.assert_array_equal(frame.depth,legacy.depth)
        np.testing.assert_array_equal(seg,legacy_seg)
        self.assertEqual(set(np.unique(seg)),{0,1,2})
        self.assertTrue((frame.depth[seg==0]==0).all())
        for name,pose in poses.items():
            x,y,z=np.asarray(pose)[:3,3];front=z-.01
            ys,xs=np.where(seg==native.segmentation_ids[name]);self.assertGreater(len(xs),20)
            measured=[xs.mean()+.5,ys.mean()+.5];expected=[fx*x/front+cx,fy*y/front+cy]
            self.assertLess(np.linalg.norm(np.array(measured)-expected),1.)
            self.assertAlmostEqual(float(np.median(frame.depth[seg==native.segmentation_ids[name]])),front,places=5)
        with self.assertRaisesRegex(ValueError,'revision'):native.render(replace(snapshot,model_sha256='stale'),'test',OrbitView(),True)

    def test_reload_releases_workers_and_orbit_does_not_change_sensor_pixels(self):
        from nexus_model import model_contract,forward_kinematics,scene_document,home_position
        _,digest=model_contract();q={j.attrib['name']:home_position(j.attrib['name']) for j in scene_document().findall('joint') if j.attrib['type']!='fixed'}
        poses=forward_kinematics(q);cameras=json.loads((ASSETS/'assembly.json').read_text())['cameras']
        scene=SceneDescription(digest,{'urdf':ASSETS/'g1_workbench.urdf'},cameras,observation_profile=PROFILE,
                              overview_width=640,overview_height=480)
        snapshot=SceneSnapshot(digest,1,.1,q,{k:v.tolist() for k,v in poses.items()},
            {name:poses[name+'_camera_optical'].tolist() for name in cameras},None)
        pids=[]
        for _ in range(2):
            renderer=NexusRenderer(scene);pids.append(renderer.process.pid)
            try:
                first=renderer.render(snapshot,'head',OrbitView(),depth=True)
                orbit=OrbitView(distance=3.5,azimuth=-40)
                renderer.render(snapshot,'overview',orbit,depth=False)
                last=renderer.render(snapshot,'head',orbit,depth=True)
                np.testing.assert_array_equal(first.rgb,last.rgb);np.testing.assert_array_equal(first.depth,last.depth)
                from nexus_model import optional_visual_mesh_status
                expected_shapes=45 if optional_visual_mesh_status().get('dex1_d405_mount')=='verified' else 41
                self.assertEqual(renderer.info()['visual_shapes'],expected_shapes)
            finally:renderer.close()
            self.assertFalse(renderer.process.is_alive());self.assertEqual(renderer.process.exitcode,0)
            renderer.close()
            with self.assertRaisesRegex(RuntimeError,'closed'):renderer.render(snapshot,'head',OrbitView(),depth=False)
        self.assertEqual(len(set(pids)),2)
        self.assertFalse(any(p.pid in pids for p in multiprocessing.active_children()))

    def test_presentation_day_night_preserves_all_sensor_channels(self):
        from nexus_model import model_contract,forward_kinematics,scene_document,home_position
        from assets import ROOT
        from PIL import Image
        _,digest=model_contract()
        q={j.attrib['name']:home_position(j.attrib['name']) for j in scene_document().findall('joint') if j.attrib['type']!='fixed'}
        poses=forward_kinematics(q)
        cameras=json.loads((ASSETS/'assembly.json').read_text())['cameras']
        scene=SceneDescription(digest,{'urdf':ASSETS/'g1_workbench.urdf'},cameras,
                               observation_profile=PROFILE,overview_width=640,overview_height=480)
        snapshot=SceneSnapshot(digest,1,.1,q,{k:v.tolist() for k,v in poses.items()},
            {name:poses[name+'_camera_optical'].tolist() for name in cameras},None)
        out=ROOT/'tmp/g1-workbench/blender-ui/scene-themes'
        out.mkdir(parents=True,exist_ok=True)
        renderer=NexusRenderer(scene)
        try:
            provenance=renderer.info()['observation_profile']
            frozen_provenance=renderer_provenance(renderer.info())
            before={name:renderer.render(snapshot,name,OrbitView(),depth=True) for name in cameras}
            # Compare against the original sensor geometry, not merely against
            # another frame from the new hidden overview mesh.
            with patch.object(_NexusScene,'_insert_overview_floor'):
                original=_NexusScene(scene)
            try:
                for name in cameras:
                    legacy,legacy_labels=original.render(snapshot,name,OrbitView(),True,True)
                    current,current_labels=renderer.render_channels(snapshot,name,OrbitView(),depth=True,segmentation=True)
                    np.testing.assert_array_equal(legacy.rgb,current.rgb)
                    np.testing.assert_array_equal(legacy.depth,current.depth)
                    np.testing.assert_array_equal(legacy_labels,current_labels)
            finally:original.viewer.close()
            for azimuth in range(0,360,15):
                off,labels=renderer.render_channels(snapshot,'overview',OrbitView(azimuth=azimuth,elevation=-20.),segmentation=True)
                on,_=renderer.render_channels(snapshot,'overview',OrbitView(azimuth=azimuth,elevation=-20.,show_grid=True),segmentation=True)
                changed=np.any(off.rgb!=on.rgb,axis=2)
                self.assertGreater(np.count_nonzero(changed),500,f'Grid disappeared at azimuth {azimuth}')
                robot=(labels>0)&(labels<10000)
                interior=robot.copy()
                # MSAA/FXAA mixes foreground and background at silhouettes;
                # inspect the opaque core two pixels inside that boundary.
                for _ in range(2):
                    previous=interior.copy()
                    for axis in (0,1):
                        for shift in (-1,1):interior &= np.roll(previous,shift,axis)
                # OIT resolve and FXAA introduce isolated quantization changes
                # at existing hard seams. They must not form visible grid
                # lines on the robot: bound both their count and amplitude.
                error=np.abs(off.rgb.astype(np.int16)-on.rgb.astype(np.int16))
                self.assertLess(np.count_nonzero(changed[interior]),max(5,int(interior.sum()*.001)))
                self.assertLessEqual(error[interior].max(),4,f'Grid leaked through robot at azimuth {azimuth}')
            plain,plain_labels=renderer.render_channels(snapshot,'overview',OrbitView(appearance='day'),depth=True,segmentation=True)
            self.assertFalse({10002,10003,10004,10005}&set(np.unique(plain_labels)),
                             'Rendered view must hide editing guides by default')
            day,day_labels=renderer.render_channels(snapshot,'overview',OrbitView(appearance='day',show_grid=True),depth=True,segmentation=True)
            self.assertGreater(np.count_nonzero(day.rgb!=plain.rgb),500,
                               'Overview must visibly render the editor grid')
            # Editor guides are RGB overlays, never physical/sensor objects.
            np.testing.assert_array_equal(plain_labels,day_labels)
            np.testing.assert_array_equal(plain.depth,day.depth)
            night=renderer.render(snapshot,'overview',OrbitView(appearance='night',show_grid=True),depth=True)
            Image.fromarray(day.rgb).save(out/'overview-day.png')
            Image.fromarray(night.rgb).save(out/'overview-night.png')
            self.assertGreater(float(np.abs(day.rgb.astype(float)-night.rgb).mean()),5.)
            np.testing.assert_array_equal(day.depth,night.depth)
            resize_results=[]
            for size in [(960,540),(360,640),(1162,855),(651,653),(720,480),(960,540)]:
                view=OrbitView(appearance='night',viewport_size=size)
                resized=renderer.render(snapshot,'overview',view,depth=True)
                self.assertEqual(resized.rgb.shape,(size[1],size[0],3))
                self.assertEqual(resized.depth.shape,(size[1],size[0]))
                diagnostic=renderer.info()['overview_presentation']
                self.assertEqual(diagnostic['live_cameras'],len(cameras)+1)
                matrix=diagnostic['projection']['intrinsics']
                self.assertEqual(matrix[0][0],matrix[1][1])
                self.assertEqual(renderer_provenance(renderer.info()),frozen_provenance)
                resize_results.append(dict(size=list(size),live_cameras=diagnostic['live_cameras'],isotropic_pinhole=True))
                if size==(960,540):Image.fromarray(resized.rgb).save(out/'overview-night-wide.png')
            for name,first in before.items():
                after=renderer.render(snapshot,name,OrbitView(appearance='night'),depth=True)
                np.testing.assert_array_equal(first.rgb,after.rgb)
                np.testing.assert_array_equal(first.depth,after.depth)
                _,labels=renderer.render_channels(snapshot,name,OrbitView(appearance='night'),depth=True,segmentation=True)
                self.assertFalse({10002,10003,10004,10005}&set(np.unique(labels)),
                                 'Presentation grid must be hidden below the ground for sensors')
            again=renderer.render(snapshot,'overview',OrbitView(appearance='day',show_grid=True),depth=True)
            np.testing.assert_array_equal(day.rgb,again.rgb)
            display,image=renderer.render_display(snapshot,OrbitView(appearance='day',show_grid=True))
            np.testing.assert_array_equal(display.rgb,again.rgb)
            self.assertEqual(image.raw[12:],again.rgb.tobytes())
            renderer.render(snapshot,'overview',OrbitView(appearance='night'),depth=False)
            np.testing.assert_array_equal(display.rgb,again.rgb)
            self.assertEqual(renderer.info()['observation_profile'],provenance)
            (out/'report.json').write_text(json.dumps(dict(ok=True,model_sha256=digest,
                observation_profile=provenance,sensor_rgb_depth_equal=True,overview_depth_equal=True,
                day_restored_exactly=True,grid_in_overview_only=True,grid_major_spacing_m=1.,
                grid_minor_spacing_m=.5,viewport_resizes=resize_results,renderer_provenance_unchanged=True,
                day_night_mean_rgb_difference=float(np.abs(day.rgb.astype(float)-night.rgb).mean())),indent=2))
        finally:
            renderer.close()


if __name__=='__main__':unittest.main()
