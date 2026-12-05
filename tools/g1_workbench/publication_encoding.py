"""Strict JSON members prepared by the inventory worker, reused by identity.

The cache is internal and generated only from immutable inventory collections.
No I/O, locks, JSON parsing, or cache population occurs during publication.
"""
from dataclasses import dataclass
import json

METADATA_KEYS=('tasks','episodes','jobs')
FORMAT='strict-json-metadata-members.v1'


def strict_json_bytes(value):
    return json.dumps(value,ensure_ascii=False,separators=(',',':'),allow_nan=False).encode('utf-8')


@dataclass(frozen=True)
class EncodedMember:
    key:str
    source:object
    payload:bytes


@dataclass(frozen=True)
class EncodedMetadata:
    members:tuple
    format:str=FORMAT


def encode_metadata_members(values):
    # All members must encode successfully before their raw collections and
    # encoded form are published together as one new inventory snapshot.
    return EncodedMetadata(tuple(EncodedMember(key,values[key],strict_json_bytes(values[key])) for key in METADATA_KEYS))


def encode_published_state(state,snapshot=None):
    cache=getattr(snapshot,'_encoded_metadata',None)
    if (not isinstance(state,dict) or not all(isinstance(key,str) for key in state)
            or not isinstance(cache,EncodedMetadata) or cache.format!=FORMAT
            or not isinstance(cache.members,tuple) or len(cache.members)!=len(METADATA_KEYS)
            or any(not isinstance(member,EncodedMember) or member.key!=key or not isinstance(member.payload,bytes)
                   for key,member in zip(METADATA_KEYS,cache.members))):
        return strict_json_bytes(state)
    members={member.key:member for member in cache.members};parts=[b'{']
    for key,value in state.items():
        member=members.get(key)
        expected=getattr(snapshot,key,None) if member else None
        if member and value is expected and member.source is expected:
            encoded=member.payload
        else:encoded=strict_json_bytes(value)
        if len(parts)>1:parts.append(b',')
        parts.extend((strict_json_bytes(key),b':',encoded))
    parts.append(b'}')
    return b''.join(parts)
