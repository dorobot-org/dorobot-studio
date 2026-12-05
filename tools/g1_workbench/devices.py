"""Explicit Torch device selection shared by training and live policy workers."""
import platform


def capabilities(torch):
    mps = getattr(torch.backends, 'mps', None)
    return {'cpu': True, 'mps': bool(mps and mps.is_available()),
            'cuda': bool(torch.cuda.is_available())}


def resolve_device(requested='auto', *, torch=None):
    if torch is None:
        import torch
    if requested not in ('auto', 'mps', 'cuda', 'cpu'):
        raise ValueError('device must be auto, mps, cuda or cpu')
    available = capabilities(torch)
    if requested == 'auto':
        order = ('mps', 'cpu') if platform.system() == 'Darwin' else ('cuda', 'cpu')
        return next(device for device in order if available[device])
    if not available[requested]:
        raise ValueError(f'Requested device {requested} is unavailable; available: '
                         + ', '.join(k for k, value in available.items() if value)
                         + '. Choose a device explicitly or use auto.')
    return requested


def execution_profile(requested='auto', *, torch=None):
    if torch is None:
        import torch
    device = resolve_device(requested, torch=torch)
    # The portable baseline avoids assuming BF16 kernels exist on every Mac/CPU.
    # CUDA retains the released checkpoint's mixed BF16/FP32 precision.
    return dict(requested=requested, device=device,
                precision='checkpoint' if device == 'cuda' else 'float32',
                platform=platform.system(), machine=platform.machine(),
                torch=torch.__version__, available=capabilities(torch))


def rng_state(torch, device):
    if device == 'cuda':
        return torch.cuda.get_rng_state()
    if device == 'mps':
        return torch.mps.get_rng_state()
    return None


def restore_rng(torch, device, state):
    if state is not None and device in ('cuda', 'mps'):
        getattr(torch, device).set_rng_state(state.cpu())
