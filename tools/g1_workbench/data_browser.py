"""Recorded three-camera inspection, with one coalesced off-owner read."""
import copy
from concurrent.futures import ThreadPoolExecutor
import io
import json
from pathlib import Path
import numpy as np
from PIL import Image
from dataset import identifier

CAMERAS=('head','left_wrist','right_wrist')


def read_frame(root,episode_id,index,modality='rgb'):
    root=Path(root).resolve();directory=root/'episodes'/identifier(episode_id)
    if directory.is_symlink() or directory.resolve().parent!=root/'episodes':
        raise ValueError('Episode directory must remain inside this workspace')
    if type(index) is not int or index<0:raise ValueError('Frame index must be a nonnegative integer')
    if modality not in ('rgb','depth'):raise ValueError('Choose RGB or depth')
    def payload(name,limit):
        path=directory/name
        if path.is_symlink() or not path.is_file() or path.stat().st_size>limit:
            raise ValueError('Missing or oversized recorded frame: '+name)
        return path.read_bytes()
    header=json.loads(payload('episode.json',2*1024*1024))
    total=header.get('frames',0)
    if type(total) is not int or not 0<=index<total:raise ValueError('Frame is outside this episode')
    stem=f'{index:06d}';state=json.loads(payload(stem+'.json',4*1024*1024))
    images={};depth_stats={}
    if modality=='depth':
        packed=payload(stem+'-depth.npz',16*1024*1024)
        with np.load(io.BytesIO(packed),allow_pickle=False) as archive:
            for camera in CAMERAS:
                depth=np.asarray(archive[camera])
                if depth.shape!=(480,640) or not np.isfinite(depth).all() or (depth<0).any():
                    raise ValueError('Invalid recorded depth: '+camera)
                valid=depth>0
                depth_stats[camera]=dict(valid_pixels=int(valid.sum()),minimum_m=float(depth[valid].min()) if valid.any() else None,
                    maximum_m=float(depth[valid].max()) if valid.any() else None)
                # A fixed metric display scale permits comparisons across frames.
                ramp=np.array([[68,1,84],[59,82,139],[33,145,140],[94,201,98],[253,231,37]],dtype=float)
                coordinate=np.clip((depth-.05)/1.95,0,1)*4
                lo=np.minimum(coordinate.astype(int),3);part=(coordinate-lo)[...,None]
                rgb=(ramp[lo]*(1-part)+ramp[lo+1]*part).astype(np.uint8);rgb[~valid]=0
                stream=io.BytesIO();Image.fromarray(rgb).save(stream,format='PNG')
                images['dataset_'+camera]=stream.getvalue()
    else:
        for camera in CAMERAS:
            raw=payload(stem+'-'+camera+'.png',8*1024*1024)
            with Image.open(io.BytesIO(raw)) as image:
                if image.size!=(640,480) or image.mode!='RGB':raise ValueError('Invalid recorded RGB: '+camera)
                image.verify()
            images['dataset_'+camera]=raw
    return dict(phase='ready',episode_id=episode_id,frame_index=index,total_frames=total,
        modality=modality,state=state,task=header['task'],recorded=True,error=None,
        depth_display_range_m=[.05,2.] if modality=='depth' else None,depth_stats=depth_stats),images


class EpisodeBrowser:
    def __init__(self,root):
        self.root=Path(root);self.executor=ThreadPoolExecutor(max_workers=1,thread_name_prefix='g1-recorded-frame')
        self.future=None;self.request=None;self.generation=0;self.future_generation=None;self.closed=False
        self.value=dict(phase='idle',episode_id=None,frame_index=0,total_frames=0,state={},error=None)

    def select(self,episode_id,index,modality='rgb'):
        if self.closed:raise ValueError('Recorded frame browser is closed')
        identifier(episode_id)
        if type(index) is not int or index<0:raise ValueError('Frame index must be a nonnegative integer')
        if modality not in ('rgb','depth'):raise ValueError('Choose RGB or depth')
        self.generation+=1;self.request=(episode_id,index,modality)
        self.value=dict(phase='loading',episode_id=episode_id,frame_index=index,total_frames=0,state={},modality=modality,error=None)
        return dict(message='Recorded frame read accepted',generation=self.generation)

    def poll(self):
        images={}
        if self.future and self.future.done():
            future=self.future;generation=self.future_generation;self.future=None
            try:
                value,result=future.result()
                if generation==self.generation:self.value=value;images=result
            except Exception as error:
                if generation==self.generation:self.value.update(phase='failed',error=str(error))
        if not self.closed and self.future is None and self.request is not None:
            request=self.request;self.request=None;self.future_generation=self.generation
            self.future=self.executor.submit(read_frame,self.root,*request)
        return images

    def state(self):return copy.deepcopy(self.value)

    def close(self):
        self.closed=True;self.request=None
        self.executor.shutdown(wait=False,cancel_futures=True)
