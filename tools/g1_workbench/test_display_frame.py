"""Lossless transport pixel, ownership and compatibility contracts."""
from concurrent.futures import ThreadPoolExecutor
import io
import struct
import unittest
from unittest.mock import patch
import numpy as np
from PIL import Image
from display_frame import OverviewFrame


class DisplayFrames(unittest.TestCase):
    def test_noncontiguous_rgb_is_detached_in_top_left_order_and_png_is_lazy(self):
        source=np.arange(4*6*3,dtype=np.uint8).reshape(4,6,3)[:,::2]
        expected=source.copy()
        with patch.object(Image.Image,'save',side_effect=AssertionError('Eager PNG compression')):
            frame=OverviewFrame(source)
        source[:]=0
        self.assertEqual(struct.unpack('<4sII',frame.raw[:12]),(b'G1R2',3,4))
        actual=np.frombuffer(frame.raw[12:],np.uint8).reshape(4,3,3)
        np.testing.assert_array_equal(actual,expected)
        with ThreadPoolExecutor(6) as workers:images=list(workers.map(lambda _:frame.png(),range(12)))
        self.assertTrue(all(value is images[0] for value in images))
        np.testing.assert_array_equal(np.array(Image.open(io.BytesIO(images[0]))),expected)


if __name__=='__main__':unittest.main()
