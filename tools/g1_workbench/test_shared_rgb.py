"""Bounded cross-process RGB transport, independent of a GPU or service."""
import mmap
import os
import pickle
import multiprocessing
import threading
import time
import unittest
from multiprocessing import shared_memory
from unittest.mock import patch

import numpy as np
from render_nexus import (NexusRenderer,RGB_SHARED_CAPACITY,RGB_SHARED_PROTOCOL,
    _write_shared_rgb,_read_shared_rgb)
from rendering import RenderedFrame,SceneDescription,SceneSnapshot,OrbitView


def synthetic_worker(connection,scene,name,capacity):
    memory=shared_memory.SharedMemory(name=name)
    try:
        connection.send(('ready',{'test_fixture':True}))
        index=0
        while True:
            command=connection.recv()
            if command[0]=='close':return
            snapshot,camera,view,depth,segmentation=command[1:]
            if camera=='block':
                scene.assets['started'].set()
                time.sleep(30)
            if camera=='crash':os._exit(7)
            if camera=='oversized-metadata':
                connection.send(('ok',dict(transport=RGB_SHARED_PROTOCOL,frame={'shape':(1081,1920,3)})))
                continue
            index+=1;width,height=view.viewport_size or (8,6)
            rgb=np.full((height,width,3),index%256,dtype=np.uint8)
            # A varied exact RGB pattern detects row/stride mistakes across
            # odd resizes, not merely a uniform frame filled by a test stub.
            rgb[:,:,1]=np.arange(width,dtype=np.uint8)
            metric=np.linspace(.1,3,height*width,dtype=np.float32).reshape(height,width) if depth else None
            labels=np.arange(height*width,dtype=np.uint32).reshape(height,width) if segmentation else None
            frame=RenderedFrame('synthetic',index,index*.1,camera,rgb,metric)
            packet=_write_shared_rgb(frame,labels,{'test_index':index},memory,capacity)
            connection.send(('ok',packet))
    finally:
        connection.close();memory.close()


def construction_failure_worker(connection,scene,name,capacity):
    connection.send(('error','expected fixture initialization failure'))
    connection.close()


class SharedRGB(unittest.TestCase):
    def test_display_freezes_one_immutable_frame_before_shared_memory_reuse(self):
        renderer=self.renderer();view=OrbitView(viewport_size=(8,6))
        snapshot=SceneSnapshot('synthetic',1,.1,{}, {},{},None)
        frame,image=renderer.render_display(snapshot,view)
        original=image.raw
        self.assertFalse(frame.rgb.flags.writeable)
        np.testing.assert_array_equal(frame.rgb,np.frombuffer(original,np.uint8,offset=12).reshape(6,8,3))
        snapshot=SceneSnapshot('synthetic',2,.2,{}, {},{},None)
        next_frame,next_image=renderer.render_display(snapshot,view)
        self.assertTrue((frame.rgb[:,:,0]==1).all());self.assertTrue((next_frame.rgb[:,:,0]==2).all())
        self.assertEqual(image.raw,original);self.assertNotEqual(next_image.raw,image.raw)

    def renderer(self):
        value=NexusRenderer(SceneDescription('synthetic',{},{}),_worker_target=synthetic_worker)
        self.addCleanup(value.close)
        return value

    def assert_removed(self,name):
        try:value=shared_memory.SharedMemory(name=name)
        except FileNotFoundError:return
        value.close();self.fail('The owned shared-memory name remained open after renderer shutdown')

    def test_spawned_resize_detaches_each_frame_and_preserves_depth_and_labels(self):
        renderer=self.renderer();memory=renderer._rgb_memory;name=memory.name
        # macOS rounds POSIX shared-memory segments up to the system page size.
        self.assertGreaterEqual(memory.size,RGB_SHARED_CAPACITY)
        self.assertLess(memory.size,RGB_SHARED_CAPACITY+mmap.PAGESIZE)
        frames=[]
        for index,size in enumerate(((8,6),(31,17),(1920,1080),(9,7)),1):
            rgb_depth,labels=renderer.render_channels(None,'overview',OrbitView(viewport_size=size),depth=True,segmentation=True)
            width,height=size
            self.assertEqual(rgb_depth.rgb.shape,(height,width,3));self.assertEqual(rgb_depth.rgb.dtype,np.uint8)
            self.assertTrue((rgb_depth.rgb[:,:,0]==index).all())
            np.testing.assert_array_equal(rgb_depth.rgb[:,:,1],np.broadcast_to(np.arange(width,dtype=np.uint8),(height,width)))
            np.testing.assert_array_equal(rgb_depth.depth,np.linspace(.1,3,height*width,dtype=np.float32).reshape(height,width))
            np.testing.assert_array_equal(labels,np.arange(height*width,dtype=np.uint32).reshape(height,width))
            frames.append(rgb_depth.rgb)
            self.assertIs(renderer._rgb_memory,memory,'resizing must not accumulate transfer allocations')
        self.assertTrue((frames[0][:,:,0]==1).all(),'later requests must not overwrite a returned image')
        self.assertEqual(renderer.info()['rgb_transport']['capacity_bytes'],RGB_SHARED_CAPACITY)
        renderer.close();renderer.close();self.assert_removed(name)

    def test_rgb_bytes_are_absent_from_the_pipe_and_capacity_is_checked_before_write(self):
        memory=shared_memory.SharedMemory(create=True,size=RGB_SHARED_CAPACITY)
        try:
            rgb=np.arange(1920*1080*3,dtype=np.uint8).reshape(1080,1920,3)
            frame=RenderedFrame('synthetic',1,.1,'overview',rgb)
            packet=_write_shared_rgb(frame,None,{},memory,RGB_SHARED_CAPACITY)
            self.assertLess(len(pickle.dumps(packet)),1024,'RGB pixels must not be pickled into pipe metadata')
            detached,labels,timing=_read_shared_rgb(packet,memory)
            np.testing.assert_array_equal(detached.rgb,rgb)
            before=bytes(memory.buf[:64])
            with self.assertRaisesRegex(ValueError,'capacity'):
                _write_shared_rgb(RenderedFrame('bad',1,.1,'overview',np.zeros((1081,1920,3),np.uint8)),None,{},memory,RGB_SHARED_CAPACITY)
            self.assertEqual(bytes(memory.buf[:64]),before)
        finally:memory.close();memory.unlink()

    def test_worker_crash_closes_and_unlinks_the_parent_allocation(self):
        renderer=self.renderer();name=renderer._rgb_memory.name
        with self.assertRaisesRegex(RuntimeError,'exited unexpectedly'):
            renderer.render(None,'crash',OrbitView(),depth=False)
        self.assertTrue(renderer.closed);self.assertFalse(renderer.process.is_alive());self.assert_removed(name)

    def test_bad_shared_metadata_cannot_read_outside_buffer_and_closes_worker(self):
        renderer=self.renderer();name=renderer._rgb_memory.name
        with self.assertRaisesRegex(ValueError,'dimensions'):
            renderer.render(None,'oversized-metadata',OrbitView(),depth=False)
        self.assertTrue(renderer.closed);self.assertFalse(renderer.process.is_alive());self.assert_removed(name)

    def test_constructor_failure_releases_the_shared_segment(self):
        created=[];original=shared_memory.SharedMemory
        def allocate(*args,**kwargs):
            memory=original(*args,**kwargs)
            if kwargs.get('create'):created.append(memory.name)
            return memory
        with patch('render_nexus.shared_memory.SharedMemory',side_effect=allocate):
            with self.assertRaisesRegex(RuntimeError,'expected fixture initialization'):
                NexusRenderer(SceneDescription('synthetic',{},{}),_worker_target=construction_failure_worker)
        self.assertEqual(len(created),1);self.assert_removed(created[0])

    def test_idle_abort_releases_the_shared_segment_without_a_followup_request(self):
        renderer=self.renderer();name=renderer._rgb_memory.name
        renderer.abort_pending()
        self.assertTrue(renderer.closed);self.assertFalse(renderer.process.is_alive());self.assert_removed(name)

    def test_inflight_abort_unblocks_the_reader_before_releasing_shared_bytes(self):
        started=multiprocessing.get_context('spawn').Event()
        renderer=NexusRenderer(SceneDescription('synthetic',{'started':started},{}),_worker_target=synthetic_worker)
        self.addCleanup(renderer.close);name=renderer._rgb_memory.name;errors=[]
        def request():
            try:renderer.render(None,'block',OrbitView(),depth=False)
            except RuntimeError as error:errors.append(str(error))
        thread=threading.Thread(target=request);thread.start()
        self.assertTrue(started.wait(2));renderer.abort_pending();thread.join(2)
        self.assertFalse(thread.is_alive());self.assertTrue(errors);self.assertTrue(renderer.closed)
        self.assertFalse(renderer.process.is_alive());self.assert_removed(name)

    def test_process_start_failure_releases_the_segment_without_joining_unstarted_process(self):
        created=[];original=shared_memory.SharedMemory
        def allocate(*args,**kwargs):
            memory=original(*args,**kwargs)
            if kwargs.get('create'):created.append(memory.name)
            return memory
        with patch('render_nexus.shared_memory.SharedMemory',side_effect=allocate):
            with patch('multiprocessing.process.BaseProcess.start',side_effect=OSError('fixture start failed')):
                with self.assertRaisesRegex(OSError,'fixture start failed'):
                    NexusRenderer(SceneDescription('synthetic',{},{}),_worker_target=synthetic_worker)
        self.assertEqual(len(created),1);self.assert_removed(created[0])


if __name__=='__main__':unittest.main()
