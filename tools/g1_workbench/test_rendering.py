"""Contract tests using an injected test renderer, without claiming another real engine."""
from test_support import requires_gpu_test
from dataclasses import replace
import unittest
import numpy as np
from rendering import RenderedFrame
from simulation import Simulation, CAMERAS


class RecordingRenderer:
    def __init__(self, scene):
        self.scene=scene; self.requests=[]; self.closed=False; self.stale=False

    def info(self): return {'backend':'test-only', 'contract':'dorobot.scene-render.v1'}

    def render(self, snapshot, camera, view, *, depth):
        self.requests.append((snapshot,camera,depth))
        return RenderedFrame(snapshot.model_sha256,snapshot.sequence-int(self.stale),snapshot.sim_time,camera,
            np.full((self.scene.height,self.scene.width,3),127,np.uint8),
            np.full((self.scene.height,self.scene.width),.2,np.float32) if depth else None)

    def close(self): self.closed=True


@requires_gpu_test
class RenderingBoundary(unittest.TestCase):
    def test_replacing_renderer_preserves_three_camera_capture_and_physics(self):
        sim=Simulation(renderer_factory=RecordingRenderer)
        renderer=sim.renderer
        try:
            sim.command({'left_elbow_joint':1.0}); sim.step(.1)
            position=sim.physics.positions.copy(); state,images,depths=sim.capture()
            np.testing.assert_array_equal(position,sim.physics.positions)
            self.assertEqual(set(images),set(CAMERAS)); self.assertEqual(set(depths),set(CAMERAS))
            self.assertEqual([r[1] for r in renderer.requests],list(CAMERAS))
            self.assertTrue(all(r[0] is renderer.requests[0][0] for r in renderer.requests))
            self.assertEqual(state['renderer']['backend'],'test-only')
            self.assertEqual(set(state['world_from_optical']),set(CAMERAS))
            snapshot=renderer.requests[0][0]
            old=dict(snapshot.joint_positions)
            sim.step(.1)
            self.assertEqual(snapshot.joint_positions,old)
        finally: sim.close()
        self.assertTrue(renderer.closed)

    def test_stale_frame_is_rejected_before_capture_can_be_saved(self):
        sim=Simulation(renderer_factory=RecordingRenderer)
        try:
            sim.renderer.stale=True
            with self.assertRaisesRegex(ValueError,'different scene/time/camera'):sim.capture()
        finally:sim.close()

    def test_invalid_depth_or_rgb_shape_cannot_cross_boundary(self):
        sim=Simulation(renderer_factory=RecordingRenderer)
        try:
            snapshot=sim.render_snapshot(); frame=sim.renderer.render(snapshot,'head',sim.camera,depth=True)
            for invalid in (replace(frame,depth=np.full((480,640),np.nan,np.float32)),
                            replace(frame,depth=None),replace(frame,rgb=np.zeros((1,1,3),np.uint8))):
                with self.assertRaises(ValueError):invalid.validate(sim.scene_description,snapshot,'head',True)
        finally:sim.close()


if __name__=='__main__':unittest.main()
