"""The adapter closes its native child on the simulation owner thread."""
import queue
import threading
import unittest
from types import SimpleNamespace
from nexus_physics import NexusPhysics


class EnvironmentLifecycle(unittest.TestCase):
    def test_closed_adapter_closes_native_session_once_on_owner_thread(self):
        retired=[];returned=queue.Queue();owner_id=[]
        def owner():
            owner_id.append(threading.get_ident());adapter=NexusPhysics.__new__(NexusPhysics)
            adapter._owner=threading.current_thread();adapter._closed=False
            adapter._native=SimpleNamespace(close=lambda:retired.append(threading.get_ident()))
            adapter.close();returned.put(adapter)
        thread=threading.Thread(target=owner);thread.start();thread.join(10)
        self.assertFalse(thread.is_alive());adapter=returned.get_nowait()
        self.assertEqual(retired,owner_id)
        self.assertTrue(adapter._closed)
        adapter.close()
        self.assertEqual(retired,owner_id)

    def test_open_adapter_cannot_close_from_a_different_thread(self):
        adapter=NexusPhysics.__new__(NexusPhysics)
        adapter._owner=object();adapter._closed=False
        with self.assertRaisesRegex(RuntimeError,'owning thread'):
            adapter.close()


if __name__=='__main__':unittest.main()
