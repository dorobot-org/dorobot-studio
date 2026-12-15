"""Private grid carriers must stay hidden for rendered view and sampling."""
import unittest
from render_nexus import _NexusScene


NAMES=('grid_major','grid_minor','axis_x','axis_y')


class NativeState:
    def __init__(self):self.positions={};self.writes=0;self.fail_at=None
    def set_body_pose(self,viewer,env,handle,position,quaternion):
        self.writes+=1
        if self.writes==self.fail_at:raise RuntimeError('native pose upload failed')
        self.positions[handle]=tuple(position)


class NativeViewer:
    def __init__(self):self.syncs=[];self.colors={};self.fail_next=False
    def sync(self,state):
        if self.fail_next:self.fail_next=False;raise RuntimeError('native sync failed')
        self.syncs.append(dict(state.positions))
    def set_body_color(self,env,handle,color):self.colors[handle]=tuple(color)


def scene():
    value=_NexusScene.__new__(_NexusScene)
    value.grid={name:index for index,name in enumerate(NAMES)}
    value.state=NativeState();value.viewer=NativeViewer()
    return value


class PresentationGrid(unittest.TestCase):
    def test_pbr_sensor_viewer_needs_no_overview_camera_to_hide_guides(self):
        native=_NexusScene.__new__(_NexusScene)
        native._analytic_grid=True;native.cameras={'head':1,'left_wrist':2,'right_wrist':3}
        native._place_presentation_grid(False)

    def test_repeated_rendered_or_sensor_hide_does_not_resync_native_geometry(self):
        native=scene();day={name:[.1,.2,.3,1] for name in NAMES};night={name:[.3,.2,.1,1] for name in NAMES}
        native._place_presentation_grid(False,day)
        self.assertEqual(native.state.writes,4);self.assertEqual(len(native.viewer.syncs),1)
        native._place_presentation_grid(False,night)
        native._place_presentation_grid(False)
        self.assertEqual(native.state.writes,4);self.assertEqual(len(native.viewer.syncs),1)
        self.assertTrue(all(position[2]==-100. for position in native.state.positions.values()))
        self.assertEqual(native.viewer.colors,{handle:tuple(night[name]) for name,handle in native.grid.items()})

    def test_grid_minor_theme_and_finally_hide_remain_correct(self):
        native=scene();day={name:[.1,.2,.3,1] for name in NAMES};night={name:[.3,.2,.1,1] for name in NAMES}
        native._place_presentation_grid(False)
        native._place_presentation_grid(True,day,minor=False)
        self.assertEqual(native.state.positions[native.grid['grid_minor']][2],-100.)
        self.assertEqual(native.state.positions[native.grid['grid_major']][2],.0015)
        native._place_presentation_grid(True,night,minor=True)
        self.assertTrue(all(position[2]==.0015 for position in native.state.positions.values()))
        self.assertEqual(native.viewer.colors,{handle:tuple(night[name]) for name,handle in native.grid.items()})
        try:raise RuntimeError('render failed')
        except RuntimeError:pass
        finally:native._place_presentation_grid(False)
        self.assertTrue(all(position[2]==-100. for position in native.viewer.syncs[-1].values()))
        writes,syncs=native.state.writes,len(native.viewer.syncs)
        native._place_presentation_grid(False)
        self.assertEqual((native.state.writes,len(native.viewer.syncs)),(writes,syncs))

    def test_partial_native_failure_never_makes_finally_hide_a_noop(self):
        native=scene();native._place_presentation_grid(False)
        native.state.fail_at=native.state.writes+2
        with self.assertRaisesRegex(RuntimeError,'upload'):
            try:native._place_presentation_grid(True)
            finally:native._place_presentation_grid(False)
        self.assertTrue(all(position[2]==-100. for position in native.viewer.syncs[-1].values()))
        self.assertTrue(native._presentation_grid_hidden)
        native._place_presentation_grid(True)
        native.viewer.fail_next=True
        with self.assertRaisesRegex(RuntimeError,'sync'):native._place_presentation_grid(False)
        self.assertFalse(native._presentation_grid_hidden)
        native._place_presentation_grid(False)
        self.assertTrue(all(position[2]==-100. for position in native.viewer.syncs[-1].values()))

    def test_hidden_confirmation_is_not_shared_by_rebuilt_scenes(self):
        first=scene();first._place_presentation_grid(False)
        second=scene();second._place_presentation_grid(False)
        self.assertEqual((first.state.writes,second.state.writes),(4,4))
        self.assertEqual((len(first.viewer.syncs),len(second.viewer.syncs)),(1,1))


if __name__=='__main__':unittest.main()
