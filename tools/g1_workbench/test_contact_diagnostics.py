"""Python forwards native contact diagnostics without reinterpreting impulses."""
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock
from nexus_physics import NexusPhysics


class ContactDiagnostics(unittest.TestCase):
    def test_native_diagnostic_report_is_forwarded_without_inventing_forces(self):
        report = dict(available=True, source='nexus-debug-contact-impulses',
            sample_substep_seconds=.0025, impulse_units='N.s',
            feet={'left': dict(link_slot=73, normal_impulse=.5, static_support_contact=True)})
        physics=NexusPhysics.__new__(NexusPhysics)
        physics._owner=threading.current_thread();physics._closed=False
        physics._native=SimpleNamespace(request=Mock(return_value=report))
        self.assertIs(physics.diagnostic_contacts(),report)
        physics._native.request.assert_called_once_with('contacts')


if __name__=='__main__':unittest.main()
