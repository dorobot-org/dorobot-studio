"""Run-local CPU LRU for the verified, frozen SmolVLA embed_image leaf only.

Policy forward, state projection, transformer prefix/KV, expert and loss remain
upstream code. Unsupported conditions restore the original path and are logged.
"""
from collections import OrderedDict
import hashlib
from importlib.metadata import version
import inspect
import json
from pathlib import Path
import time
import types

import torch


TESTED_SCOPE=('LeRobot 0.6.0 frozen vision+connector; CUDA BF16 real upstream loss, '
              'all trainable gradients and restored AdamW one-step parameters were bitwise equal. '
              'CPU helper lifecycle checks; other platform throughput is unverified.')


def _resolve_owner(policy):
    owner=getattr(getattr(policy,'model',None),'vlm_with_expert',None)
    if (owner is None or type(owner).__module__!='lerobot.policies.smolvla.smolvlm_with_expert'
            or type(owner).__name__!='SmolVLMWithExpertModel'):
        return None,'Only the verified upstream SmolVLA embed_image owner is supported'
    if version('lerobot')!='0.6.0':return None,'This LeRobot version has not passed the cache equivalence gate'
    return owner,None


class _CachedImages:
    def __init__(self,policy,budget_mib):
        if type(budget_mib) is not int or budget_mib<0:raise ValueError('Image cache budget_mib must be a nonnegative integer')
        self._policy=policy;self.budget_mib=budget_mib;self.budget_bytes=budget_mib*1024**2
        self._values=OrderedDict();self._owner=None;self._original=None;self._replacement=None
        self._vision=None;self._connector=None;self._parameters=[];self._weight_signature=None
        self._had_local=False;self._entered=False;self._closed=False;self.active=False
        self.hits=0;self.misses=0;self.evictions=0;self.current_bytes=0;self.peak_bytes=0
        self.oversize=0;self.hash_seconds=0.;self.disabled_reason=None;self.fingerprint=None

    def _weights(self):
        return tuple((name,p.data_ptr(),p._version,str(p.dtype),str(p.device),tuple(p.shape)) for name,p in self._parameters)

    def _eligibility_reason(self):
        current=self._owner.get_vlm_model()
        if current.vision_model is not self._vision or current.connector is not self._connector:
            return 'Frozen encoder modules were replaced during this run'
        if any(p.requires_grad for _,p in self._parameters):return 'Vision encoder or connector is trainable'
        if any(m.training for root in (self._vision,self._connector) for m in root.modules()):
            return 'Vision encoder or connector has a training-mode module (including active dropout)'
        if torch.is_autocast_enabled() or torch.is_autocast_enabled('cpu'):
            return 'Autocast is outside the verified non-AMP cache recipe'
        return None

    def __enter__(self):
        if self._entered:raise RuntimeError('Image cache is run-local and cannot be re-entered')
        self._entered=True
        if not self.budget_bytes:self.disabled_reason='Disabled by zero cache budget';return self
        try:
            self._owner,reason=_resolve_owner(self._policy)
            if reason:self.disabled_reason=reason;return self
            if getattr(self._owner,'_dorobot_cached_images',None) is not None:
                self.disabled_reason='Another cache already owns embed_image';return self
            model=self._owner.get_vlm_model();self._vision=model.vision_model;self._connector=model.connector
            self._parameters=[(label+'.'+name,p) for label,module in [('vision',self._vision),('connector',self._connector)]
                              for name,p in module.named_parameters()]
            reason=self._eligibility_reason()
            if reason:self.disabled_reason=reason;return self
            self._weight_signature=self._weights();self._original=self._owner.embed_image
            self._had_local='embed_image' in vars(self._owner)
            sources={}
            for item in (self._original,type(self._vision),type(self._connector)):
                path=inspect.getsourcefile(item)
                if path and Path(path).is_file():sources[str(Path(path).resolve())]=hashlib.sha256(Path(path).read_bytes()).hexdigest()
            config=getattr(self._policy,'config',None)
            config=vars(config) if config is not None else {}
            identity=dict(scope=TESTED_SCOPE,sources=sources,weights=self._weight_signature,config=config)
            self.fingerprint=hashlib.sha256(json.dumps(identity,sort_keys=True,default=str).encode()).hexdigest()
            cache=self
            def embed(_owner,image):return cache._embed(image)
            self._replacement=types.MethodType(embed,self._owner)
            self._owner.embed_image=self._replacement;self._owner._dorobot_cached_images=self
            self.active=True
            return self
        except Exception as error:
            self.disable(f'Cache setup unsupported: {type(error).__name__}: {error}')
            return self

    def _embed(self,image):
        reason=self._eligibility_reason()
        if reason is None and self._weights()!=self._weight_signature:reason='Frozen weights, dtype or device changed during this run'
        if reason is None and (not isinstance(image,torch.Tensor) or image.requires_grad):reason='Input is not a tensor or requests image gradients'
        if reason:
            original=self._original;self.disable(reason);return original(image)
        started=time.perf_counter()
        pixels=image.detach().contiguous().view(torch.uint8).cpu().numpy()
        digest=hashlib.sha256(memoryview(pixels).cast('B')).hexdigest()
        self.hash_seconds+=time.perf_counter()-started
        key=(self.fingerprint,tuple(image.shape),str(image.dtype),str(image.device),digest)
        if key in self._values:
            self.hits+=1;value=self._values.pop(key);self._values[key]=value
            return value.to(device=image.device,copy=True)
        self.misses+=1;output=self._original(image)
        if not isinstance(output,torch.Tensor) or output.requires_grad:
            self.disable('Encoder output has an unexpected type or gradient path');return output
        size=output.numel()*output.element_size()
        if size>self.budget_bytes:self.oversize+=1;return output
        with torch.inference_mode(False),torch.no_grad():value=output.detach().to(device='cpu').clone()
        while self.current_bytes+size>self.budget_bytes:
            _,old=self._values.popitem(last=False);self.current_bytes-=old.numel()*old.element_size();self.evictions+=1
        self._values[key]=value;self.current_bytes+=size;self.peak_bytes=max(self.peak_bytes,self.current_bytes)
        return output

    def clear(self):
        self._values.clear();self.current_bytes=0

    def _restore(self):
        if self._owner is not None and self._replacement is not None:
            if getattr(self._owner,'embed_image',None) is self._replacement:
                if self._had_local:self._owner.embed_image=self._original
                else:delattr(self._owner,'embed_image')
            if getattr(self._owner,'_dorobot_cached_images',None) is self:delattr(self._owner,'_dorobot_cached_images')
        self.active=False

    def disable(self,reason):
        self.disabled_reason=str(reason);self._restore();self.clear()

    def stats(self):
        return dict(active=self.active,requested_budget_mib=self.budget_mib,hits=self.hits,misses=self.misses,
                    bytes=self.current_bytes,current_bytes=self.current_bytes,peak_bytes=self.peak_bytes,
                    entries=len(self._values),evictions=self.evictions,oversize=self.oversize,
                    disabled_reason=self.disabled_reason,input_hash_seconds=self.hash_seconds,
                    fingerprint=self.fingerprint,tested_scope=TESTED_SCOPE,
                    cache_scope='Frozen embed_image outputs only; no state, prefix, KV, expert or loss cache',
                    storage='CPU, exact original dtype; key includes actual processed pixels, dtype, shape and device')

    def close(self):
        if self._closed:return
        self._restore();self.clear();self._closed=True
        # stats() must not keep a second reference to GPU modules after exit.
        self._policy=None;self._owner=None;self._original=None;self._replacement=None
        self._vision=None;self._connector=None;self._parameters=[];self._weight_signature=None

    def __exit__(self,*_):self.close()


def cached_images(policy,*,budget_mib=0):
    """Use as ``with cached_images(policy, budget_mib=1024) as cache``.

    Zero is a no-op. Ineligible paths safely use the original encoder and expose
    a disabled_reason through stats(), including after exceptions/context exit.
    """
    return _CachedImages(policy,budget_mib)
