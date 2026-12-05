"""Independent, content-addressed native build for the 82-input straight-walk task."""
import json
import os
from pathlib import Path
import shutil
import subprocess

import zealot_walk23_stack as parent
import zealot_walk23_training as learner

base = parent.base
ROOT = base.ROOT
SOURCE = Path(__file__).with_name('zealot-straight23')
DATA = ROOT/'data/zealot_straight23'
STAMP = base.STACK/'straight23-build.json'
NAMES = {k:'dorobot_straight23_'+k for k in ('worker','eval','train')}
RECIPE = 'dorobot.zealot-straight23-ppo.v1'
sha, digest = parent.sha, parent.digest


def specification():
    return json.loads((DATA/'profile.json').read_bytes())


def origin():
    return json.loads((DATA/'policy-origin.json').read_bytes())


def source_lock():
    profile=specification()
    inherited=learner.identities()
    assets=parent.source_lock()
    files=[SOURCE/'profile.patch',*sorted(SOURCE.glob('*.rs')),Path(__file__)]
    return dict(repos=assets['repos'],assets=assets['assets'],features=assets['features'],
                parent_source_sha256=digest(assets),parent_recipe_sha256=inherited['recipe_sha256'],
                files={p.relative_to(ROOT).as_posix():parent.source_digest(p) for p in files},
                profile_sha256=digest(profile),accepted_source_weights=origin()['weights_sha256'],
                accepted_source_header=origin()['source_header'])


def identities():
    profile=specification()
    previous=learner.identities()
    contracts=dict(previous['contracts'])
    contracts['observations']=digest([previous['contracts']['observations'],profile['observations'],
                                    parent.source_digest(SOURCE/'straight.rs'),parent.source_digest(SOURCE/'lateral_rate.rs')])
    contracts['reward']=digest([previous['contracts']['reward'],profile['path_reward'],parent.source_digest(SOURCE/'straight.rs')])
    task=digest([profile['schema'],previous['task_identity'],contracts,profile['promotion']])
    return dict(recipe=RECIPE,recipe_sha256=digest([RECIPE,source_lock(),task]),task_identity=task,contracts=contracts)


def executable(kind):
    return base.TARGET/'release'/(NAMES[kind]+('.exe' if os.name=='nt' else ''))


def _directory(ids):
    return base.STACK/('straight23-'+ids['recipe_sha256'][:16])


def runtime_environment(seed,evaluation=True):
    if type(seed) is not int or not 0<=seed<2**32:
        raise ValueError('Straight23 requires a uint32 scenario seed')
    ids=identities()
    env=parent.runtime_environment(seed if evaluation else 231129,evaluation=evaluation)
    env={k:v for k,v in env.items() if not k.startswith(('WALK23_','STRAIGHT23_'))}
    env.update(BIPED_DRIVE_SEED=str(seed),DOROBOT_TRAIN_SEED=str(seed),
               WALK_PACKAGE_ID=ids['task_identity'],WALK23_TASK_IDENTITY=ids['task_identity'],
               WALK23_TRAIN_RECIPE_SHA256=ids['recipe_sha256'],WALK23_PRIOR_RECIPE_SHA256='no-prior-recipe',
               WALK23_CONTRACTS_JSON=json.dumps(ids['contracts'],sort_keys=True,separators=(',',':')),
               STRAIGHT23_SOURCE_WEIGHTS=origin()['weights_sha256'],STRAIGHT23_SOURCE_TAG=origin()['source_header'])
    return env


def current():
    try:
        receipt=json.loads(STAMP.read_bytes())
        ids=identities()
        _,core=parent.paths(parent.source_lock())
        return (receipt['source']==ids and receipt['artifacts']=={k:sha(executable(k)) for k in NAMES}
                and receipt['tree']==parent.tree_state(_directory(ids)) and receipt['core']==parent.tree_state(core)
                and receipt['shared']==base.source_identity())
    except (OSError,ValueError,KeyError,RuntimeError,subprocess.SubprocessError):
        return False


def setup(*,sources_only=False):
    from manage import lock
    from artifact_staging import publish_staging_directory
    try:import numpy
    except ModuleNotFoundError:
        py=ROOT/('.venv-g1/Scripts/python.exe' if os.name=='nt' else '.venv-g1/bin/python')
        code=f'import zealot_straight23_stack as s;s.setup(sources_only={bool(sources_only)!r})'
        if not py.is_file():raise RuntimeError('Prepare the G1 project runtime before building straight23')
        return base.run([str(py),'-B','-c',code],cwd=Path(__file__).parent,timeout=1800)
    parent.setup(sources_only=True)
    with lock('zealot-setup'):
        ids=identities()
        dest=_directory(ids)
        lockfile=parent.source_lock()
        _,core=parent.paths(lockfile)
        if not dest.exists():
            with publish_staging_directory(base.STACK,prefix='prepare-straight23-') as stage:
                tree=stage/'zealot'
                parent.prepare_one('zealot',tree,lockfile,core)
                base.run(['git','apply','--whitespace=nowarn',str(learner.SOURCE/'learner.patch')],cwd=tree,capture=True)
                for f in learner.SOURCE.glob('*.rs'):shutil.copyfile(f,tree/'src/biped'/f.name)
                base.run(['git','apply','--whitespace=nowarn',str(SOURCE/'profile.patch')],cwd=tree,capture=True)
                for f in SOURCE.glob('*.rs'):shutil.copyfile(f,tree/'src/biped'/f.name)
                state=dict(identity=ids,tree=parent.tree_state(tree))
                (tree/'.git/straight23-build.json').write_text(json.dumps(state),encoding='utf8')
                tree.rename(dest)
        state=json.loads((dest/'.git/straight23-build.json').read_bytes())
        if state['identity']!=ids or state['tree']!=parent.tree_state(dest):raise ValueError('Straight23 prepared tree differs')
        if sources_only:return ids
        if current():return json.loads(STAMP.read_bytes())
        from rust_toolchain import ensure_rust_toolchain
        ensure_rust_toolchain(ROOT,shader_crate=base.STACK/'nexus/crates/nexus_rbd_shaders3d')
        args=[shutil.which('mise'),'exec','--','cargo','build','--release','--locked',
              '--manifest-path',str(dest/'Cargo.toml'),'--features',' '.join(lockfile['features'])]
        for n in NAMES.values():args.extend(['--bin',n])
        log=base.WORK/'straight23-build.log'
        with log.open('wb') as out:
            done=subprocess.run(args,cwd=dest,env=runtime_environment(231129,False),stdout=out,stderr=subprocess.STDOUT)
        if done.returncode:raise RuntimeError(log.read_text(errors='replace')[-6000:])
        if identities()!=ids or parent.tree_state(dest)!=state['tree']:raise RuntimeError('Straight23 source changed during build')
        receipt=dict(schema='dorobot.zealot-straight23-build.v1',source=ids,tree=state['tree'],core=parent.tree_state(core),
                     artifacts={k:sha(executable(k)) for k in NAMES},shared=base.source_identity())
        pending=STAMP.with_suffix('.pending')
        pending.write_text(json.dumps(receipt,indent=2)+'\n',encoding='utf8')
        pending.replace(STAMP)
        return receipt

