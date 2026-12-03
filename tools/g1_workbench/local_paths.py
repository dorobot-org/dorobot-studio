"""Real-path confinement with equivalent Windows DOS/extended path spellings."""
import os
from pathlib import Path


def io_path(value):
    """Use Windows extended-length IO, preserving portable payload names.

    Both sides of containment checks use this same absolute representation.
    Carry it through verification and return it to the learner, whose Path
    readers must be able to open the same long extracted payloads.
    """
    path = Path(value)
    if os.name != 'nt':
        return path
    absolute = os.path.abspath(os.fspath(path))
    if absolute.startswith('\\\\.\\'):
        raise ValueError('Windows device paths are not training directories')
    if absolute.startswith('\\\\?\\'):
        return Path(absolute)
    if absolute.startswith('\\\\'):
        return Path('\\\\?\\UNC\\' + absolute[2:])
    return Path('\\\\?\\' + absolute)


def _comparison_path(resolved):
    value = str(resolved)
    if os.name == 'nt':
        if value[:8].lower() == '\\\\?\\unc\\':
            value = '\\\\' + value[8:]
        elif (value.startswith('\\\\?\\') and len(value) >= 7
              and value[4].isalpha() and value[5:7] == ':\\'):
            value = value[4:]
        value = os.path.normcase(value)
    return Path(value)


def same_real_path(first, second):
    return _comparison_path(Path(first).resolve(strict=True)) == _comparison_path(Path(second).resolve(strict=True))


def confined_path(value, root, *, strict=True):
    # Resolve links before normalizing the spelling. A lexical prefix strip
    # must never turn a symlink/junction escape into an accepted local path.
    path = Path(value).resolve(strict=strict)
    resolved_root = Path(root).resolve(strict=True)
    if not _comparison_path(path).is_relative_to(_comparison_path(resolved_root)):
        raise ValueError('Resolved path is outside its allowed root')
    # Keep the actual resolved path for IO, including long-path support.
    return path
