"""Prepare a verified, immutable released dataset for Studio's training worker.

The caller owns the job directory and cancellation event. No simulator, learner,
or persistent service is started here. Failed staging directories are retained.
"""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import threading
import zipfile

from dataset import Store, atomic_json, identifier
from data_releases import DataWorkspace, resolve_training_snapshot


def _io_path(value):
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


def _read(path):
    return json.loads(path.read_text(encoding='utf-8'))


def _check(cancelled):
    if cancelled and cancelled():
        raise InterruptedError('Training input preparation cancelled; staging retained')


def _sha(path, cancelled):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        while block := stream.read(1024 * 1024):
            _check(cancelled)
            digest.update(block)
    return digest.hexdigest()


def _verify(root, release_id, cancelled):
    """Use the portable runner and release validator, including all raw hashes."""
    from train_bundle import verify_bundle
    root = _io_path(root).resolve(strict=True)
    _check(cancelled)
    # The portable verifier allows legacy bundles without manifests. Studio
    # training inputs require the complete manifest and an explicit release.
    manifest = _read(root / 'bundle-manifest.json')
    for name, expected in manifest['files'].items():
        relative = PurePosixPath(name)
        path = (root / relative).resolve()
        if (relative.is_absolute() or '..' in relative.parts or '\\' in name or ':' in name
                or not path.is_relative_to(root)):
            raise ValueError('Bundle payload escapes its directory')
        if not path.is_file() or path.stat().st_size != expected['bytes'] or _sha(path, cancelled) != expected['sha256']:
            raise ValueError('Missing or changed bundle payload: ' + name)
    spec, warnings = verify_bundle(root)
    if spec.get('release_id') != release_id:
        raise ValueError('Selected release differs from the training bundle')
    report = DataWorkspace(root / 'workbench-data').validate_release(release_id, cancelled=cancelled)
    if not report['valid']:
        raise ValueError('Training bundle validation failed: ' + str(report['errors'][:5]))
    if (spec.get('dataset_release_sha256') != report['release_sha256']
            or manifest.get('dataset_sha256') != report['dataset_sha256']):
        raise ValueError('Training bundle release identity mismatch')
    _check(cancelled)
    return dict(release_id=release_id, dataset_release_sha256=report['release_sha256'],
                dataset_sha256=report['dataset_sha256'], verified_files=len(manifest['files']),
                manifest_sha256=_sha(root / 'bundle-manifest.json', cancelled), warnings=warnings)


def prepare_training_bundle(dataset_record, job_directory, *, release_id=None, cancelled=None, progress=None):
    """Return bundle_path/release identity/receipt, or raise without publishing.

    Raw records must be validated published release records. A caller-provided
    release_id must agree with that record. Imported bundles are verified in
    place. Raw export uses a fresh job_directory, separate from learner output.
    Cancellation callbacks return bool; progress callbacks accept a string.
    """
    _check(cancelled)
    root = _io_path(dataset_record['path']).resolve(strict=True)
    notify = progress or (lambda message: None)
    if (root / 'training-spec.json').is_file():
        spec = _read(root / 'training-spec.json')
        selected = identifier(release_id or spec.get('release_id', ''))
        notify('Verifying imported immutable training bundle')
        receipt = _verify(root, selected, cancelled)
        return dict(bundle_path=str(root), **receipt, receipt=dict(receipt, reused=True))

    if dataset_record.get('validation') != 'validated':
        raise ValueError('Raw training input must be a validated published dataset release')
    selected = identifier(dataset_record['meta']['reference']['id'])
    if release_id and release_id != selected:
        raise ValueError('Select the published dataset record matching release_id')
    workspace = DataWorkspace(root)
    frozen = resolve_training_snapshot(root, selected)  # Never fall back to raw episodes.
    notify('Validating the selected published dataset release')
    validation = workspace.validate_release(selected, cancelled=cancelled)
    if not validation['valid']:
        raise ValueError('Published dataset validation failed: ' + str(validation['errors'][:5]))
    # vla.export retains this definition if absent. Require the already-retained
    # source asset so preparing training input cannot mutate the raw workspace.
    from environment_catalog import load_retained_environment_definition
    load_retained_environment_definition(validation['environment_contract'], root)
    _check(cancelled)
    job = _io_path(job_directory).resolve()
    if job == root or root.is_relative_to(job) or job.is_relative_to(root):
        raise ValueError('Training input job directory must be separate from the raw dataset')
    job.mkdir(parents=True, exist_ok=False)
    export_dir = job / 'export'
    export_dir.mkdir()
    staging = job / 'bundle.incomplete'
    staging.mkdir()
    config = dict(frozen, kind='export', task_id=frozen['task_snapshot']['id'], output=str(export_dir))
    stopped = threading.Event()

    def relay_cancel():
        # The existing synchronous exporter checks this canonical cancellation
        # marker between files. This finite relay ends before this call returns.
        while not stopped.wait(.025):
            if cancelled and cancelled():
                (export_dir / 'cancel').touch(exist_ok=True)
                return

    relay = threading.Thread(target=relay_cancel, name='studio-dataset-export-cancel', daemon=True)
    relay.start()
    try:
        notify('Exporting the frozen published release with the existing exporter')
        from vla import export
        export(config, Store(root), validation)
        _check(cancelled)
        archive = export_dir / 'training-bundle.zip'
        with zipfile.ZipFile(archive) as source:
            for entry in source.infolist():
                _check(cancelled)
                relative = PurePosixPath(entry.filename)
                target = (staging / relative).resolve()
                if (relative.is_absolute() or '..' in relative.parts or '\\' in entry.filename or ':' in entry.filename
                        or not target.is_relative_to(staging)
                        or (entry.external_attr >> 16) & 0o170000 == 0o120000):
                    raise ValueError('Unsafe training bundle archive entry')
                if entry.is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                with source.open(entry) as incoming, target.open('xb') as outgoing:
                    while block := incoming.read(1024 * 1024):
                        _check(cancelled)
                        outgoing.write(block)
        notify('Verifying the exported immutable training bundle')
        receipt = _verify(staging, selected, cancelled)
        if receipt['dataset_release_sha256'] != frozen['dataset_release_sha256']:
            raise ValueError('Published dataset release changed during preparation')
        _check(cancelled)
        bundle = job / 'bundle'
        staging.rename(bundle)
        receipt.update(reused=False, export=_read(export_dir / 'export.json'))
        atomic_json(job / 'input-receipt.json', receipt)
        # Keep one complete training input; the receipt retains archive hashes.
        archive.unlink()
        return dict(bundle_path=str(bundle), **{key: receipt[key] for key in
                    ('release_id', 'dataset_release_sha256', 'dataset_sha256')}, receipt=receipt)
    finally:
        stopped.set()
        relay.join()
