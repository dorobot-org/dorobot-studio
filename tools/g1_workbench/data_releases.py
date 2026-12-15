"""Append-only reviews and immutable grouped releases of original capture data.

Heavy decoding/hashing runs in the existing job worker. The inventory methods are
pure readers: merely opening a workspace never creates directories or rewrites
raw files. A release freezes headers/reviews and references verified raw payloads.
"""
import copy
import hashlib
import json
import os
import stat
from pathlib import Path
import time
import uuid
from dataset import Store, atomic_json, identifier, json_bytes

REVIEW_SCHEMA = 'dorobot.g1-episode-review.v1'
RELEASE_SCHEMA = 'dorobot.g1-dataset-release.v1'
REASONS = frozenset(('task_failure', 'timeout', 'intervention', 'occlusion', 'camera',
                     'incomplete', 'action_quality', 'collision', 'duplicate', 'other'))


def _digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':'),
                                    ensure_ascii=False, allow_nan=False).encode()).hexdigest()


def _read(path):
    if path.is_symlink(): raise ValueError('Linked metadata is not supported')
    return json.loads(path.read_text(encoding='utf-8'))


def _review_entries(directory,folders=False):
    try:entries=sorted(directory.iterdir())
    except FileNotFoundError:return []
    rows=[]
    for path in entries:
        if path.name.startswith('.') or not folders and path.suffix!='.json':continue
        info=path.lstat()
        if stat.S_ISLNK(info.st_mode) or (os.name=='nt' and info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError('Linked review entry is not supported: '+str(path))
        if stat.S_ISDIR(info.st_mode) if folders else stat.S_ISREG(info.st_mode):rows.append(path)
    return rows


def _publish(path, value):
    """Atomic no-replace publication on local NTFS/APFS/ext4 project stores."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.parent.is_symlink(): raise ValueError('Linked metadata directory is not supported')
    pending = path.with_name('.' + path.name + '.' + uuid.uuid4().hex + '.pending')
    try:
        with pending.open('xb') as stream:
            stream.write(json_bytes(value)); stream.flush(); os.fsync(stream.fileno())
        try: os.link(pending, path)
        except FileExistsError:
            raise ValueError('Published metadata already exists; choose a new release/review id') from None
    finally: pending.unlink(missing_ok=True)


def _seed(value):
    if type(value) is not int or not 0 <= value < 2**32:
        raise ValueError('Split seed must be an integer in 0..4294967295')
    return value


def grouped_splits(episodes, seed=42):
    """Keep source families together; independent agent episodes use their own ID."""
    seed = _seed(seed); groups = {}
    for eid, review in episodes.items():
        groups.setdefault(identifier(review['source_group']), []).append(identifier(eid))
    ordered = sorted(groups, key=lambda name: hashlib.sha256(f'{seed}:{name}'.encode()).hexdigest())
    count = len(ordered)
    nv = max(1, round(count * .1)) if count > 1 else 0
    nt = max(1, round(count * .1)) if count > 2 else 0
    membership = dict(validation=ordered[:nv], test=ordered[nv:nv + nt], train=ordered[nv + nt:])
    return {name: sorted(eid for group in chosen for eid in groups[group]) for name, chosen in membership.items()}


class DataWorkspace:
    def __init__(self, root):
        self.root = Path(root).resolve()

    def _episode(self, eid):
        directory = self.root / 'episodes' / identifier(eid)
        if directory.is_symlink() or not directory.resolve().is_relative_to(self.root):
            raise ValueError('Episode must be a local recording inside the data workspace')
        return _read(directory / 'episode.json')

    def _latest_review(self, eid):
        files = _review_entries(self.root / 'reviews' / identifier(eid))
        return _read(files[-1]) if files else None

    def reviews(self):
        values = []
        for directory in _review_entries(self.root / 'reviews',folders=True):
            review = self._latest_review(directory.name)
            if review: values.append(review)
        return values

    def review_episode(self, eid, review):
        eid = identifier(eid); episode = self._episode(eid)
        allowed = {'decision', 'outcome', 'frame_range', 'notes', 'reason_codes', 'source_group', 'expected_revision'}
        if not isinstance(review, dict) or set(review) - allowed: raise ValueError('Unsupported episode review fields')
        previous = self._latest_review(eid)
        if 'expected_revision' in review and review['expected_revision'] != (previous or {}).get('revision'):
            raise ValueError('Review changed; refresh before applying this edit')
        base = previous or {}
        decision = review.get('decision', base.get('decision', 'pending'))
        outcome = review.get('outcome', base.get('outcome', 'success' if episode.get('success') is True else 'failure' if episode.get('success') is False else 'unknown'))
        if decision not in ('pending', 'accepted', 'rejected') or outcome not in ('success', 'failure', 'unknown'):
            raise ValueError('Invalid review decision/outcome')
        frames = episode.get('frames', 0); bounds = review.get('frame_range', base.get('frame_range', [0, frames]))
        if (not isinstance(bounds, list) or len(bounds) != 2 or any(type(n) is not int for n in bounds)
                or not 0 <= bounds[0] <= bounds[1] <= frames):
            raise ValueError('Review frame_range must be a valid continuous [start, end) range')
        if decision == 'accepted' and (episode.get('interrupted') or 'finished' not in episode
                                       or episode.get('status') == 'recording' or bounds[1] - bounds[0] < 2):
            raise ValueError('Incomplete/interrupted episodes or ranges shorter than two frames cannot be accepted')
        notes = review.get('notes', base.get('notes', '')); reasons = review.get('reason_codes', base.get('reason_codes', []))
        if not isinstance(notes, str) or len(notes) > 4000: raise ValueError('Review notes must be at most 4000 characters')
        if decision=='accepted' and episode.get('success') is False and (outcome=='unknown' or (outcome=='success' and not notes.strip())):
            raise ValueError('A failed recording cannot be accepted as unknown; an explicit successful-outcome correction requires review notes')
        if (not isinstance(reasons, list) or any(not isinstance(r, str) or r not in REASONS for r in reasons)):
            raise ValueError('Unsupported review reason code')
        context = episode.get('collection_context') or {}
        source = context.get('source_demo_id') or context.get('source_group') or eid
        group = identifier(review.get('source_group', base.get('source_group', source)))
        if context.get('source_demo_id') and group != source:
            raise ValueError('Augmented episodes must remain in their declared source demonstration group')
        timestamp=max(time.time_ns(),int(previous['revision'].split('-')[0])+1 if previous else 0)
        revision = f'{timestamp:020d}-' + uuid.uuid4().hex[:8]
        result = dict(schema=REVIEW_SCHEMA, revision=revision, episode_id=eid, task_id=episode['task']['id'],
                      previous_revision=(previous or {}).get('revision'), created=time.time(), decision=decision,
                      outcome=outcome, frame_range=bounds[:], notes=notes.strip(), reason_codes=reasons[:], source_group=group)
        _publish(self.root / 'reviews' / eid / f'{revision}.json', result)
        return copy.deepcopy(result)

    @staticmethod
    def _summary(release):
        return dict(id=release['id'], task_id=release['task_id'], title=release['title'], status='validated',
                    created=release['created'], episode_count=len(release['episodes']), samples=release['samples'],
                    splits={key: len(value) for key, value in release['splits'].items()},
                    dataset_sha256=release['dataset_sha256'], release_sha256=release['release_sha256'],
                    smoke_only=release['smoke_only'], warnings=release['warnings'])

    def releases(self, task_id=None):
        return [self._summary(release) for release in
                (self.release(path.stem) for path in sorted((self.root / 'datasets').glob('*.json')))
                if task_id is None or release['task_id'] == task_id]

    def metadata_snapshot(self,scan=None):
        if scan is not None:
            def releases(directory):
                rows=[]
                for path in scan.children(directory,suffix='.json'):
                    rows+=scan.rows('datasets',path,lambda:[self._summary(self.release(path.stem))],
                        identifier=path.stem,fallback={'id':path.stem,'title':path.stem})
                return rows
            def reviews(directory):
                rows=[]
                for folder in scan.children(directory,folders=True):
                    def latest():
                        paths=scan.children(folder,suffix='.json')
                        if not paths:return []
                        item=_read(paths[-1])
                        if item['episode_id']!=folder.name:raise ValueError('Review identity differs from its directory')
                        return [item]
                    rows+=scan.rows('reviews',folder,latest,identifier=folder.name,fallback={'episode_id':folder.name})
                return rows
            return dict(datasets=scan.collection('datasets',self.root/'datasets',releases,optional=True),
                reviews=scan.collection('reviews',self.root/'reviews',reviews,optional=True))
        return dict(datasets=self.releases(), reviews=self.reviews())

    def release(self, release_id):
        release = _read(self.root / 'datasets' / f'{identifier(release_id)}.json')
        if (release.get('schema') != RELEASE_SCHEMA or release.get('id') != release_id
                or release.get('release_sha256') != _digest({k: v for k, v in release.items() if k != 'release_sha256'})):
            raise ValueError('Dataset release metadata is corrupt or has changed')
        return release

    def freeze_release_request(self, config):
        """Metadata-only snapshot for Jobs.start, before queueing heavy work."""
        task_id = identifier(config['task_id']); task = _read(self.root / 'tasks' / f'{task_id}.json')
        if task.get('archived'): raise ValueError('Unarchive the task before publishing a new dataset release')
        title = config.get('title', task['title'] + ' dataset')
        if not isinstance(title, str) or not title.strip() or len(title) > 200:
            raise ValueError('Dataset release title must be nonempty and at most 200 characters')
        selected = config.get('episode_ids')
        if selected is None:
            selected = [r['episode_id'] for r in self.reviews() if self._episode(r['episode_id'])['task']['id'] == task_id and r['decision'] == 'accepted']
        if (not isinstance(selected, list) or not selected or any(not isinstance(eid, str) for eid in selected)
                or len(set(selected)) != len(selected)):
            raise ValueError('Select at least one unique, reviewed episode')
        reviews, snapshots, headers = {}, {}, {}
        for eid in sorted(selected):
            episode = self._episode(eid); review = self._latest_review(eid)
            if episode.get('task', {}).get('id') != task_id or not review or review.get('decision') != 'accepted':
                raise ValueError(f'{eid}: selected episodes must belong to the task and be explicitly accepted')
            if review['outcome'] == 'failure':
                raise ValueError(f'{eid}: failed episodes are retained for diagnosis; behavioral cloning requires successful or explicitly reviewed unknown-outcome demonstrations')
            if episode.get('success') is False and (review['outcome']!='success' or not review.get('notes','').strip()):
                raise ValueError(f'{eid}: failed raw outcome requires an explicit reviewed correction before behavioral cloning')
            if episode.get('status') == 'recording' or episode.get('interrupted') or 'finished' not in episode:
                raise ValueError(f'{eid}: incomplete recording cannot enter a dataset release')
            headers[eid] = hashlib.sha256((self.root / 'episodes' / eid / 'episode.json').read_bytes()).hexdigest()
            episode['status'] = 'saved'  # Virtual finalized header; raw metadata is untouched.
            snapshots[eid] = episode; reviews[eid] = review
        release_id = identifier(config.get('release_id') or time.strftime('%Y%m%d-%H%M%S') + '-' + uuid.uuid4().hex[:8])
        if (self.root / 'datasets' / f'{release_id}.json').exists(): raise ValueError('Dataset release already exists; choose a new id')
        return dict(release_id=release_id, task_id=task_id, title=title.strip(), seed=_seed(config.get('seed', 42)),
                    task_snapshot=task, episode_ids=sorted(selected), review_snapshots=reviews,
                    episode_snapshots=snapshots, raw_header_sha256=headers)

    def build_release(self, config, *, progress=None, cancelled=None,prepared_model=None):
        request = copy.deepcopy(config) if 'review_snapshots' in config else self.freeze_release_request(config)
        if cancelled and cancelled(): raise InterruptedError('Dataset release cancelled before validation')
        selected = request['episode_ids']; reviews = request['review_snapshots']; snapshots = request['episode_snapshots']
        if set(selected) != set(reviews) or set(selected) != set(snapshots): raise ValueError('Frozen release selection is incomplete')
        for eid in selected:
            review = reviews[eid]; bounds = review.get('frame_range')
            if review.get('episode_id') != eid or review.get('decision') != 'accepted' or review.get('outcome') == 'failure':
                raise ValueError('Frozen release contains unaccepted/failed review data')
            if (not isinstance(bounds, list) or len(bounds) != 2 or any(type(n) is not int for n in bounds)
                    or not 0 <= bounds[0] < bounds[1] <= snapshots[eid]['frames'] or bounds[1] - bounds[0] < 2):
                raise ValueError('Frozen release frame range is invalid')
        validation = Store(self.root).validate(request['task_id'], episode_ids=selected, task_snapshot=request['task_snapshot'],
                                               episode_snapshots=snapshots, include_files=True, progress=progress, cancelled=cancelled,
                                               measurement_frame_ranges={eid:reviews[eid]['frame_range'] for eid in selected},prepared_model=prepared_model)
        if not validation['valid']: raise ValueError('Dataset release validation failed: ' + '; '.join(validation['errors'][:5]))
        splits = grouped_splits(reviews, request['seed'])
        entries = {eid: dict(header=snapshots[eid], review=reviews[eid], raw_header_sha256=request['raw_header_sha256'][eid],
                            episode_sha256=validation['episode_sha256'][eid], files=validation['file_manifest'][eid]) for eid in selected}
        groups = {r['source_group'] for r in reviews.values()}; warnings = validation['warnings'][:]
        if len(groups) < 3: warnings.append('Fewer than three independent source groups: no independent train/validation/test assessment')
        if len(selected) < 10: warnings.append('Fewer than ten episodes: pipeline smoke data, not a skill-quality claim')
        if any(r['outcome'] == 'unknown' for r in reviews.values()): warnings.append('Accepted demonstrations include unknown task outcomes; review acceptance is not measured success')
        recipe = dict(schema='dorobot.g1-curation-recipe.v1', operation='continuous-frame-selection', raw_files_immutable=True,
                      rgb='lossless original PNG', depth='original float32 metric NPZ', split_unit='source_group', seed=request['seed'], normalization='training split only')
        content = dict(task=request['task_snapshot'], episodes=entries, splits=splits, recipe=recipe)
        release = dict(schema=RELEASE_SCHEMA, id=identifier(request['release_id']), task_id=request['task_id'], title=request['title'],
                       created=time.time(), status='validated', **content,
                       samples=sum(r['frame_range'][1] - r['frame_range'][0] for r in reviews.values()),
                       smoke_only=len(selected) < 10 or len(groups) < 3, warnings=warnings, dataset_sha256=_digest(content))
        release['release_sha256'] = _digest(release)
        if cancelled and cancelled(): raise InterruptedError('Dataset release cancelled before publication')
        _publish(self.root / 'datasets' / f'{release["id"]}.json', release)
        return self._summary(release)

    def validate_release(self, release_id, *, progress=None, cancelled=None,prepared_model=None):
        release = self.release(release_id); entries = release['episodes']
        result = Store(self.root).validate(release['task_id'], task_snapshot=release['task'], episode_ids=list(entries),
                                          episode_snapshots={eid: e['header'] for eid, e in entries.items()},
                                          include_files=True, progress=progress, cancelled=cancelled,
                                          measurement_frame_ranges={eid:entry['review']['frame_range'] for eid,entry in entries.items()},prepared_model=prepared_model)
        files = result.pop('file_manifest')
        for eid, entry in entries.items():
            if files.get(eid) != entry['files'] or result['episode_sha256'].get(eid) != entry['episode_sha256']:
                result['errors'].append(f'{eid}: raw payload differs from the published dataset release'); result['error_count'] += 1
        result.update(valid=not result['errors'], training=release['splits']['train'], validation=release['splits']['validation'],
                      test=release['splits']['test'], samples=release['samples'], smoke_only=release['smoke_only'],
                      dataset_sha256=release['dataset_sha256'], release_id=release_id, release_sha256=release['release_sha256'])
        return result


def resolve_training_snapshot(root, release_id):
    release = DataWorkspace(root).release(release_id)
    return dict(task_snapshot=release['task'], episode_ids=sorted(release['episodes']), release_id=release_id,
                dataset_release_sha256=release['release_sha256'])


def run(config):
    """Existing worker dispatch: config.kind=dataset_release, data_root/output."""
    output = Path(config['output']); output.mkdir(parents=True, exist_ok=True)
    def progress(step, total): atomic_json(output / 'progress.json', dict(phase='validating dataset release', step=step, total=total))
    result = DataWorkspace(config['data_root']).build_release(config, progress=progress, cancelled=lambda: (output / 'cancel').exists())
    atomic_json(output / 'dataset-release.json', result)
    atomic_json(output / 'progress.json', dict(phase='completed', step=result['samples'], total=result['samples'], release_id=result['id']))
    return result
