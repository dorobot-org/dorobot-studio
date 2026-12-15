"""Recorded inspection must never mix episodes or alter the captured pixels."""
import io
import json
from pathlib import Path
import tempfile
import time
import unittest
import numpy as np
from PIL import Image
from data_browser import EpisodeBrowser,read_frame


class RecordedFrames(unittest.TestCase):
    def setUp(self):
        folder=Path(__file__).resolve().parents[2]/'tmp/workflow-redesign/browser-tests';folder.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=folder);self.root=Path(self.temp.name)
        for episode,color in [('first',33),('second',177)]:
            directory=self.root/'episodes'/episode;directory.mkdir(parents=True)
            (directory/'episode.json').write_text(json.dumps(dict(frames=2,task=dict(id='task',title=episode))))
            for index in range(2):
                (directory/f'{index:06d}.json').write_text(json.dumps(dict(sequence=index,joint_positions=[color,index])))
                for camera in ('head','left_wrist','right_wrist'):
                    Image.fromarray(np.full((480,640,3),color+index,dtype=np.uint8)).save(directory/f'{index:06d}-{camera}.png')
                np.savez_compressed(directory/f'{index:06d}-depth.npz',**{camera:np.ones((480,640),dtype=np.float32) for camera in ('head','left_wrist','right_wrist')})

    def tearDown(self):self.temp.cleanup()

    def test_pixels_and_measured_state_are_the_original_recording(self):
        state,images=read_frame(self.root,'first',1)
        self.assertEqual(state['state']['joint_positions'],[33,1]);self.assertTrue(state['recorded'])
        for name,png in images.items():
            self.assertEqual(png,(self.root/'episodes/first'/('000001-'+name.removeprefix('dataset_')+'.png')).read_bytes())

    def test_depth_preview_has_metric_range_and_never_overwrites_raw(self):
        path=self.root/'episodes/first/000000-depth.npz';before=path.read_bytes()
        state,images=read_frame(self.root,'first',0,'depth')
        self.assertEqual(state['depth_display_range_m'],[.05,2.])
        self.assertEqual(state['depth_stats']['head']['minimum_m'],1.)
        self.assertEqual(path.read_bytes(),before)
        self.assertEqual(len(images),3)

    def test_latest_seek_wins_and_invalid_requests_are_visible(self):
        browser=EpisodeBrowser(self.root)
        try:
            browser.select('first',0);browser.poll();browser.select('second',1)
            images={};deadline=time.monotonic()+3
            while browser.state()['phase']=='loading' and time.monotonic()<deadline:
                images.update(browser.poll());time.sleep(.005)
            self.assertEqual(browser.state()['episode_id'],'second')
            self.assertEqual(browser.state()['frame_index'],1)
            self.assertTrue(np.all(np.asarray(Image.open(io.BytesIO(images['dataset_head'])))==178))
            browser.select('second',99);browser.poll()
            while browser.state()['phase']=='loading' and time.monotonic()<deadline:
                browser.poll();time.sleep(.005)
            self.assertEqual(browser.state()['phase'],'failed')
            self.assertIn('outside',browser.state()['error'])
        finally:browser.close()

    def test_path_and_frame_types_are_checked_before_reading(self):
        for episode,index in [('../outside',0),('first',True),('first',-1)]:
            with self.assertRaises(ValueError):read_frame(self.root,episode,index)


if __name__=='__main__':unittest.main()
