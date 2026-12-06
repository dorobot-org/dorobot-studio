"""Explicit, pinned upstream downloads. Called during setup, never on the UI thread."""
import os
from assets import ROOT
os.environ.setdefault('HF_HOME',str(ROOT/'.cache/huggingface'))
if os.environ.get('DOROBOT_DISABLE_HF_MIRROR','').strip().lower() not in {'1','true','yes'}:
    os.environ.setdefault('HF_ENDPOINT','https://hf-mirror.com')
from huggingface_hub import snapshot_download

BASE_REV='5e8d12a6e2975b0e5e5fce7c8caf47c371d257b6'
VLM_REV='4cde9d208e19519c36917aa170fffc7e381aa0ad'


def prepare(include_base=True, local_files_only=False):
    # A complete local fine-tuned checkpoint does not need another 900 MB base
    # weight download. The pinned tokenizer/config is still required.
    base=snapshot_download('lerobot/smolvla_base',revision=BASE_REV,allow_patterns=['*.json','*.safetensors'],local_files_only=local_files_only) if include_base else None
    vlm=snapshot_download('HuggingFaceTB/SmolVLM2-500M-Video-Instruct',revision=VLM_REV,allow_patterns=['*.json','*.txt','*.model','*.jinja'],local_files_only=local_files_only)
    return base,vlm


if __name__=='__main__': print(prepare())
