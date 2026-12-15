"""Immutable lossless viewport transport; independent of camera recordings."""
import io
import struct
import threading
import uuid
import numpy as np
from PIL import Image


class OverviewFrame:
    """One raw RGB frame plus at most one lazy legacy PNG representation.

    G1R2: four magic bytes, width/height uint32 little-endian, tightly packed
    RGB8 rows from top left. No color transform, resizing or quantization.
    PNG is encoded only for legacy clients, outside the render/control thread.
    """
    def __init__(self, rgb):
        if rgb.dtype!=np.uint8 or rgb.ndim!=3 or rgb.shape[2]!=3:
            raise ValueError('Expected RGB8 viewport pixels')
        height,width,_=rgb.shape
        if not 0<width<=1920 or not 0<height<=1920 or width*height>1920*1080:
            raise ValueError('Viewport exceeds lossless transport bounds')
        self.width=width;self.height=height
        # Join directly from the contiguous buffer: avoid a full-size temporary
        # bytes allocation before constructing the immutable transport frame.
        rgb=np.ascontiguousarray(rgb)
        self.raw=b''.join((b'G1R2',struct.pack('<II',width,height),memoryview(rgb).cast('B')))
        self.etag='"g1-'+uuid.uuid4().hex+'"'
        self._png=None;self._lock=threading.Lock()

    def png(self):
        with self._lock:
            if self._png is None:
                pixels=Image.frombytes('RGB',(self.width,self.height),self.raw[12:])
                output=io.BytesIO();pixels.save(output,format='PNG',compress_level=1)
                self._png=output.getvalue()
            return self._png
