"""Isolated static-task overlay on the retained 23-axis Zealot PPO sources."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import zealot_walk23_stack as parent
import zealot_walk23_training as learner

base=parent.base
ROOT=base.ROOT
SOURCE=Path(__file__).with_name('zealot-stand23')
DATA=ROOT/'data/zealot_stand23'
STAMP=base.STACK/'stand23-build.json'
NAMES={k:'dorobot_stand23_'+k for k in ('worker','eval','train')}
RECIPE='dorobot.zealot-stand23-ppo.v1'
sha,digest=parent.sha,parent.digest


def specification():return json.loads((DATA/'profile.json').read_bytes())


def source_lock():
    assets=parent.source_lock()
    files=[SOURCE/'profile.patch',*sorted(SOURCE.glob('*.rs')),Path(__file__)]
    return dict(repos=assets['repos'],assets=assets['assets'],features=assets['features'],
        parent_source_sha256=digest(assets),parent_recipe_sha256=learner.identities()['recipe_sha256'],
        files={p.relative_to(ROOT).as_posix():parent.source_digest(p) for p in files},
        profile_sha256=digest(specification()))


def identities():
    previous=learner.identities();spec=specification();lock=source_lock()
    contracts=dict(previous['contracts'])
    contracts.update(controller=digest([previous['contracts']['controller'],'static-frame-zero',lock['files']]),
        observations=digest([previous['contracts']['observations'],'static-zero-rate-double-support',lock['files']]),
        reward=digest([previous['contracts']['reward'],'static-reference-command-zero',spec['evaluation']]))
    task=digest([spec['schema'],previous['task_identity'],contracts])
    return dict(recipe=RECIPE,recipe_sha256=digest([RECIPE,lock,task]),task_identity=task,contracts=contracts)


def executable(kind):return base.TARGET/'release'/(NAMES[kind]+('.exe' if os.name=='nt' else ''))
def _directory(ids):return base.STACK/('stand23-'+ids['recipe_sha256'][:16])


def runtime_profile():
    profile=json.loads((parent.DATA/'profile.json').read_bytes())['profile']
    return dict(profile,DOROBOT_23_TORQUE_TASK='static',BIPED_EVAL_CMD='0,0,0')


def runtime_environment(seed,evaluation=True):
    if type(seed) is not int or not 0<=seed<2**32:raise ValueError('Stand23 requires a uint32 seed')
    ids=identities()
    env=parent.runtime_environment(seed if evaluation else 231129,evaluation=evaluation)
    env={k:v for k,v in env.items() if not k.startswith(('WALK23_','STRAIGHT23_'))}
    env.update(BIPED_DRIVE_SEED=str(seed),DOROBOT_TRAIN_SEED=str(seed),
        DOROBOT_23_TORQUE_TASK='static',BIPED_EVAL_CMD='0,0,0',
        WALK_PACKAGE_ID=ids['task_identity'],WALK23_TASK_IDENTITY=ids['task_identity'],
        WALK23_TRAIN_RECIPE_SHA256=ids['recipe_sha256'],WALK23_PRIOR_RECIPE_SHA256='no-prior-recipe',
        WALK23_CONTRACTS_JSON=json.dumps(ids['contracts'],sort_keys=True,separators=(',',':')))
    return env


def current():
    try:
        receipt=json.loads(STAMP.read_bytes());ids=identities()
        _,core=parent.paths(parent.source_lock())
        return (receipt['source']==ids and receipt['artifacts']=={k:sha(executable(k)) for k in NAMES}
            and receipt['tree']==parent.tree_state(_directory(ids)) and receipt['core']==parent.tree_state(core)
            and receipt['shared']==base.source_identity())
    except (OSError,ValueError,KeyError,RuntimeError,subprocess.SubprocessError):return False


def setup(*,sources_only=False):
    from manage import lock
    from artifact_staging import publish_staging_directory
    try:import numpy
    except ModuleNotFoundError:
        python=ROOT/('.venv-g1/Scripts/python.exe' if os.name=='nt' else '.venv-g1/bin/python')
        if not python.is_file():raise RuntimeError('Prepare the canonical G1 runtime before building stand23')
        return base.run([str(python),'-B','-c',f'import zealot_stand23_stack as s;s.setup(sources_only={bool(sources_only)!r})'],
            cwd=Path(__file__).parent,timeout=1800)
    parent.setup(sources_only=True)
    with lock('zealot-setup'):
        ids=identities();dest=_directory(ids);lockfile=parent.source_lock()
        _,core=parent.paths(lockfile)
        if not dest.exists():
            with publish_staging_directory(base.STACK,prefix='prepare-stand23-') as stage:
                tree=stage/'zealot'
                parent.prepare_one('zealot',tree,lockfile,core)
                base.run(['git','apply','--whitespace=nowarn',str(learner.SOURCE/'learner.patch')],cwd=tree,capture=True)
                for f in learner.SOURCE.glob('*.rs'):shutil.copyfile(f,tree/'src/biped'/f.name)
                base.run(['git','apply','--whitespace=nowarn',str(SOURCE/'profile.patch')],cwd=tree,capture=True)
                for f in SOURCE.glob('*.rs'):shutil.copyfile(f,tree/'src/biped'/f.name)
                for kind in ('worker','eval'):
                    (tree/'src/bin'/('dorobot_walk23_'+kind+'.rs')).rename(tree/'src/bin'/(NAMES[kind]+'.rs'))
                state=dict(identity=ids,tree=parent.tree_state(tree))
                (tree/'.git/stand23-build.json').write_text(json.dumps(state),encoding='utf8')
                tree.rename(dest)
        state=json.loads((dest/'.git/stand23-build.json').read_bytes())
        if state['identity']!=ids or state['tree']!=parent.tree_state(dest):raise ValueError('Stand23 prepared tree differs')
        if sources_only:return ids
        if current():return json.loads(STAMP.read_bytes())
        from rust_toolchain import ensure_rust_toolchain
        ensure_rust_toolchain(ROOT,shader_crate=base.STACK/'nexus/crates/nexus_rbd_shaders3d')
        args=[shutil.which('mise'),'exec','--','cargo','build','--release','--locked',
            '--manifest-path',str(dest/'Cargo.toml'),'--features',' '.join(lockfile['features'])]
        for name in NAMES.values():args.extend(['--bin',name])
        log=base.WORK/'stand23-build.log'
        with log.open('wb') as out:
            done=subprocess.run(args,cwd=dest,env=runtime_environment(231129,False),stdout=out,stderr=subprocess.STDOUT)
        if done.returncode:raise RuntimeError(log.read_text(errors='replace')[-6000:])
        if identities()!=ids or parent.tree_state(dest)!=state['tree']:raise RuntimeError('Stand23 source changed during build')
        receipt=dict(schema='dorobot.zealot-stand23-build.v1',source=ids,tree=state['tree'],core=parent.tree_state(core),
            artifacts={k:sha(executable(k)) for k in NAMES},shared=base.source_identity())
        pending=STAMP.with_suffix('.pending');pending.write_text(json.dumps(receipt,indent=2)+'\n',encoding='utf8');pending.replace(STAMP)
        return receipt
