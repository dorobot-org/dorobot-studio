"""Job-scoped label preparation and bounded SmolVLA training microbatches.

Batching changes floating-point kernels and accelerator RNG consumption. The
objective remains the legacy mean of independently valid-normalized samples,
including when horizons contain different amounts of episode padding.
"""
import numpy as np

BATCH_IMPLEMENTATION='vector-microbatch-v1'
LOSS_REDUCTION='per-sample-valid-mean'
LABEL_PREPARATION='job-validated-frame-labels-v1'
IMAGE_AUGMENTATIONS=('none','photometric-mild-v1')


def image_augmentation_recipe(name):
    if name not in IMAGE_AUGMENTATIONS:raise ValueError('Unsupported image augmentation recipe')
    return dict(id=name,implementation='torchvision.transforms.ColorJitter' if name!='none' else 'identity',
        brightness=.1 if name!='none' else 0.,contrast=.1 if name!='none' else 0.,
        saturation=.05 if name!='none' else 0.,hue=0.,
        scope='training RGB only; no geometry, hue, depth, state or raw-file changes',rng='checkpointed torch RNG')


def augment_training_rgb(batch,name):
    recipe=image_augmentation_recipe(name)
    if name=='none':return batch
    from torchvision.transforms import ColorJitter
    transform=ColorJitter(brightness=recipe['brightness'],contrast=recipe['contrast'],saturation=recipe['saturation'],hue=recipe['hue'])
    result=dict(batch)
    for key,value in batch.items():
        if key.startswith('observation.images.'):
            result[key]=transform(value)
    return result


def batch_options(config, previous=None):
    previous=previous or {}
    batch=config.get('batch_size',previous.get('batch_size',1))
    micro=config.get('microbatch_size',previous.get('microbatch_size',1))
    if type(batch) is not int or type(micro) is not int or not 1<=micro<=batch<=64:
        raise ValueError('Require integer 1 <= microbatch_size <= batch_size <= 64')
    return batch,micro


def microbatch_sizes(batch_size,microbatch_size):
    batch_size,microbatch_size=batch_options(dict(batch_size=batch_size,microbatch_size=microbatch_size))
    return [min(microbatch_size,batch_size-start) for start in range(0,batch_size,microbatch_size)]


def collate_samples(samples):
    from torch.utils.data import default_collate
    import torch
    if not samples:raise ValueError('A microbatch must contain at least one sample')
    rows=[]
    for sample in samples:
        row=dict(sample);action=row['action'];pad=row['action_is_pad']
        if action.ndim!=3 or action.shape[0]!=1 or pad.ndim!=2 or pad.shape[0]!=1:
            raise ValueError('Expected raw action [1,H,A] and pad [1,H]')
        if action.shape[1]!=pad.shape[1] or pad.dtype!=torch.bool:
            raise ValueError('Action/pad horizon or dtype mismatch')
        if row['observation.state'].ndim!=1 or not isinstance(row['task'],str):
            raise ValueError('Expected an unbatched state and task string')
        row['action']=action.squeeze(0);row['action_is_pad']=pad.squeeze(0)
        rows.append(row)
    return default_collate(rows)


class PreparedSampler:
    """Strictly validate each frozen frame once; never modify source frames.

    This cache belongs to one job and one label recipe. There is no global cache
    of mutable robot limits, episodes, or normalization statistics.
    """
    def __init__(self,episodes,action_label_source='slewed_command',*,image_augmentation='none',prepared_model=None):
        from vla import action_label
        self.episodes=episodes;self.action_label_source=action_label_source
        image_augmentation_recipe(image_augmentation);self.image_augmentation=image_augmentation
        self.labels=[]
        from robot_contracts import resolve_robot_contract,model_for_profile,require_robot_match,data_model
        from robot_profiles import G1_ID,UR3_HAND_E_ID
        frozen=resolve_robot_contract(episodes[0][1]) if episodes else None
        if frozen and frozen['profile_id']==UR3_HAND_E_ID:
            model=data_model({'robot_contract':frozen},prepared_model=prepared_model)
        else:
            if prepared_model is not None:raise ValueError('Explicit prepared model context is only supported for Hand-E')
            model=model_for_profile(frozen['profile_id'],require_ready=False) if frozen and frozen['profile_id']!=G1_ID else None
        for _,episode,frames in episodes:
            require_robot_match(episode,{'robot_contract':frozen})
            if not frames:raise ValueError('Cannot prepare an empty episode')
            values=np.asarray([action_label(frame,action_label_source,robot_model=model) for frame in frames],dtype=np.float32)
            values.setflags(write=False);self.labels.append(values)

    def sample(self,rng,chunk,sampling_strategy='uniform'):
        from vla import sample
        return sample(self.episodes,rng,chunk,self.action_label_source,sampling_strategy,prepared_labels=self.labels,image_augmentation=self.image_augmentation)


def backward_microbatches(policy,pre,sampler,rng,chunk,batch_size,microbatch_size,sampling_strategy='uniform'):
    """Accumulate one optimizer step's gradients, returning its sample mean.

    The caller zeroes/clips/steps exactly once. Upstream's default reduction
    weights samples by valid-token count; reduction=none preserves the previous
    per-sample objective. Sum/effective batch also handles residual microbatches.
    """
    import torch
    total_loss=0.
    for size in microbatch_sizes(batch_size,microbatch_size):
        samples=[sampler.sample(rng,chunk,sampling_strategy) for _ in range(size)]
        # Preserve the existing single-sample processor path by default.
        batch=pre(samples[0] if size==1 else collate_samples(samples))
        losses,_=policy(batch,reduction='none')
        if losses.shape!=(size,) or not torch.isfinite(losses).all():
            raise RuntimeError('Invalid or non-finite per-sample training loss')
        (losses.sum()/batch_size).backward()
        total_loss+=float(losses.detach().sum())
    return total_loss/batch_size
