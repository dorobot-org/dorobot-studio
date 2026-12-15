"""Stages for project artifacts that will be shared with the normal application.

On Windows mkdir(0700), including tempfile.mkdtemp, creates a protected DACL.
Renaming that directory does not restore the destination parent's inheritance.
Create publication stages with ordinary parent inheritance from the beginning;
never change the ACL of an existing artifact. POSIX keeps tempfile's 0700 mode.
"""
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import tempfile
import uuid

WINDOWS = os.name == 'nt'


def create_publish_stage(parent, *, prefix):
    parent=Path(parent).resolve(strict=True)
    if not parent.is_dir():raise ValueError('Artifact stage parent must be an existing directory')
    if (not isinstance(prefix,str) or not prefix or len(prefix)>100
            or any(character in prefix for character in ('/','\\','\0'))):
        raise ValueError('Artifact stage prefix must be a filename prefix')
    if not WINDOWS:
        return Path(tempfile.mkdtemp(prefix=prefix,dir=parent))
    # Create atomically, with an unpredictable name. Only collisions are retried;
    # access/ACL failures propagate immediately, without permission workarounds.
    for _ in range(16):
        stage=parent/(prefix+uuid.uuid4().hex)
        try:stage.mkdir(mode=0o777)
        except FileExistsError:continue
        return stage
    raise FileExistsError('Could not reserve a unique artifact publication stage')


def _check_cleanup_scope(stage,parent):
    # parent is the absolute, resolved location captured at creation. Never
    # replace it with a new resolution: an ancestor could now be a junction.
    parent=Path(parent).absolute()
    if parent.resolve(strict=True)!=parent:
        raise ValueError('Artifact stage parent changed after creation')
    for ancestor in (parent,*parent.parents):
        if ancestor.is_symlink() or ancestor.is_junction():
            raise ValueError('Artifact stage parent ancestry changed to a reparse path')
    if stage.is_symlink() or stage.is_junction() or stage.resolve().parent!=parent:
        raise ValueError('Artifact stage cleanup must stay inside its original parent')
    # Never follow a substituted link/junction during recursive cleanup.
    pending=[stage]
    while pending:
        directory=pending.pop()
        for child in directory.iterdir():
            if child.is_symlink() or child.is_junction():raise ValueError('Linked artifact stage entry prevents cleanup')
            if child.is_dir():pending.append(child)


@contextmanager
def publish_staging_directory(parent, *, prefix):
    parent=Path(parent).resolve(strict=True)
    stage=create_publish_stage(parent,prefix=prefix)
    try:yield stage
    finally:discard_publish_stage(stage,parent)


def discard_publish_stage(stage,parent):
    stage=Path(stage)
    if stage.exists():
        _check_cleanup_scope(stage,parent)
        shutil.rmtree(stage)
