"""Publish complete immutable model directories, then atomically update discovery."""
from pathlib import Path
from dataset import atomic_json
from artifact_staging import create_publish_stage


def checkpoint_steps(steps, count=2):
    if not isinstance(count,int) or not 0<=count<=20:
        raise ValueError('checkpoint_count must be an integer in 0..20')
    return sorted({steps*i//(count+1) for i in range(1,count+1)}-{0,steps})


def publish_checkpoint(output, relative, save, *, training_step, final):
    output=Path(output).resolve(); relative=Path(relative)
    if relative.is_absolute() or '..' in relative.parts:
        raise ValueError('Checkpoint destination must stay within the current job')
    destination=output/relative
    destination.parent.mkdir(parents=True,exist_ok=True)
    if destination.exists():raise ValueError(f'Checkpoint already exists; use a new training job: {destination}')
    staging=create_publish_stage(destination.parent,prefix=f'.{destination.name}.incomplete-')
    # Incomplete directories stay visibly separate if writing fails or the process
    # is interrupted; no reader is ever pointed at them and no old model is removed.
    save(staging)
    required=('config.json','model.safetensors','g1-contract.json','dataset-stats.json','trainer.pt')
    missing=[name for name in required if not (staging/name).is_file()]
    if missing:raise ValueError(f'Incomplete checkpoint: {missing}')
    staging.rename(destination)
    pointer=dict(schema='dorobot.g1-checkpoint.v1',directory=str(destination),
                 relative_directory=relative.as_posix(),training_step=training_step,final=bool(final))
    atomic_json(output/'checkpoint.json',pointer)
    return destination
