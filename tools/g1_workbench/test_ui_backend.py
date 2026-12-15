import unittest
from manage import validate_ui_backend


class UiBackendTests(unittest.TestCase):
    def test_available_backends_are_platform_specific(self):
        for platform,choices in {'win32':('auto','d3d11'),'darwin':('auto','metal'),'linux':('auto','gl','vulkan')}.items():
            for choice in choices:self.assertEqual(validate_ui_backend(choice,platform),choice)
            for other in set(('auto','d3d11','metal','gl','vulkan'))-set(choices):
                with self.assertRaisesRegex(ValueError,'not supported'):validate_ui_backend(other,platform)


if __name__=='__main__':unittest.main()
