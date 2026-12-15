"""Bounded asynchronous display frames; never owns or reads live physics."""
import io
import math
import os
import threading
import time
from collections import deque
from dataclasses import dataclass, field, replace
from PIL import Image
from display_frame import OverviewFrame


def next_display_deadline(previous,now,period):
    """Keep a fixed display phase; skip missed slots without catch-up frames."""
    if previous<=0:return now+period
    return previous+(max(0,math.floor((now-previous)/period))+1)*period


@dataclass(frozen=True)
class PreviewRequest:
    renderer: object
    scene: object
    snapshot: object
    view: object
    cameras: tuple
    epoch: int
    navigation_revision: int
    submitted: float
    captured_at: float
    enqueued_perf: float = field(default_factory=time.perf_counter)


class PreviewPump:
    """One in-flight request and one latest pending snapshot, with backpressure."""
    def __init__(self,*,on_overview=None):
        self.condition=threading.Condition();self.epoch=0;self.navigation_revision=0
        self.pending=None;self.active=None;self.results=deque(maxlen=2);self.closed=False
        self.coalesced=0;self.finished=0;self.dropped=0;self.error=None
        self._on_overview=on_overview;self.publishes_overview=on_overview is not None
        self._serial=0
        self.thread=threading.Thread(target=self._run,name='g1-preview',daemon=True)
        self.thread.start()

    def invalidate(self):
        with self.condition:
            self.epoch+=1;self.pending=None;self.results.clear();self.error=None
            self.condition.notify_all();return self.epoch

    def navigate(self,revision):
        with self.condition:self.navigation_revision=revision

    def submit(self,request):
        with self.condition:
            if self.closed:raise RuntimeError('Preview worker is closed')
            if request.epoch!=self.epoch:return
            if self.pending is not None:
                # Preserve a queued sensor refresh when newer navigation or
                # physics snapshots replace the pending job; no growing FIFO.
                names=tuple(dict.fromkeys((*request.cameras,*self.pending.cameras)))
                request=replace(request,cameras=names);self.coalesced+=1
            self.pending=request;self.condition.notify_all()

    def poll(self):
        with self.condition:
            ready=list(self.results);self.results.clear();return ready

    def status(self):
        with self.condition:
            return dict(epoch=self.epoch,in_flight=self.active is not None,pending=self.pending is not None,
                        coalesced=self.coalesced,completed=self.finished,dropped=self.dropped,error=self.error)

    def _valid(self,job,camera=None):
        with self.condition:
            return (not self.closed and job.epoch==self.epoch
                    and (camera!='overview' or job.navigation_revision<=self.navigation_revision))

    def _run(self):
        while True:
            with self.condition:
                while not self.closed and self.pending is None:self.condition.wait()
                if self.closed:return
                job=self.pending;self.pending=None;self.active=job
                self._serial+=1;serial=self._serial
            images={};frames={};error=None
            try:
                for name in job.cameras:
                    if not self._valid(job,name):continue
                    render_started=time.perf_counter()
                    display=None
                    if name=='overview' and callable(getattr(job.renderer,'render_display',None)):
                        frame,display=job.renderer.render_display(job.snapshot,job.view)
                    else:frame=job.renderer.render(job.snapshot,name,job.view,depth=False)
                    render_ms=1000*(time.perf_counter()-render_started)
                    frame.validate(job.scene,job.snapshot,name,False,job.view)
                    if not self._valid(job,name):continue
                    encode_started=time.perf_counter()
                    if name=='overview':
                        images[name]=display if display is not None else OverviewFrame(frame.rgb)
                    else:
                        output=io.BytesIO();Image.fromarray(frame.rgb).save(output,format='PNG',compress_level=1)
                        images[name]=output.getvalue()
                    encode_ms=1000*(time.perf_counter()-encode_started)
                    frames[name]=dict(sequence=frame.sequence,sim_time=frame.sim_time,captured_at=job.captured_at,
                        submitted_monotonic=job.submitted,completed_monotonic=time.monotonic(),
                        model_sha256=frame.model_sha256,epoch=job.epoch,navigation_revision=job.navigation_revision,
                        render_ms=render_ms,encode_ms=encode_ms,
                        frame_bytes=len(images[name].raw if name=='overview' else images[name]))
                    if name=='overview' and os.environ.get('G1_TRACE_FRAME_UPLOAD')=='1':
                        import json
                        print('G1_PREVIEW_READY '+json.dumps(dict(epoch_ms=time.time()*1000,etag=images[name].etag,
                            revision=job.navigation_revision,submitted_epoch_ms=job.captured_at*1000,
                            queue_ms=(render_started-job.enqueued_perf)*1000,render_ms=render_ms)),flush=True)
                    if name=='overview' and self._on_overview is not None:
                        # The callback only publishes an immutable image. Do
                        # not wait for sensor work or the physics/status tick.
                        # Holding this epoch lock orders publication vs reset.
                        with self.condition:
                            if not self.closed and job.epoch==self.epoch:
                                self._on_overview(images[name],serial)
            except Exception as failure:error=f'{type(failure).__name__}: {failure}'
            with self.condition:
                self.active=None
                if job.epoch==self.epoch and not self.closed:
                    self.finished+=1;self.error=error
                    self.results.append(dict(epoch=job.epoch,navigation_revision=job.navigation_revision,
                                             images=images,frames=frames,error=error,serial=serial,
                                             failed_camera=name if error else None))
                else:self.dropped+=1
                self.condition.notify_all()

    def close(self,timeout=2.):
        with self.condition:
            if self.closed and not self.thread.is_alive():return
            self.closed=True;self.pending=None;self.results.clear();active=self.active
            self.condition.notify_all()
        # Let an ordinary frame finish. A stuck native readback must not hold
        # shutdown for its 60s request timeout; only this renderer's child dies.
        self.thread.join(timeout=min(.25,timeout))
        if self.thread.is_alive() and active is not None:
            abort=getattr(active.renderer,'abort_pending',None)
            if abort is not None:abort()
            self.thread.join(timeout=max(0.,timeout-.25))
        if self.thread.is_alive():raise RuntimeError('Preview renderer did not stop within shutdown deadline')
