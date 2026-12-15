"""Canonical skill activation is independent of immutable config revisions."""


def skill_is_enabled(resources,reference):
    if not isinstance(reference,dict):return False
    name=reference.get('id');version=reference.get('version')
    if not isinstance(name,str) or type(version) is not int:return False
    if name in (resources.get('removed_skill_ids') or []):return False
    entries=resources.get('skill_instances') or {}
    selected=entries.get(f'{name}@{version}')
    if not isinstance(selected,dict) or (selected.get('meta') or {}).get('reference')!=reference:return False
    activation=resources.get('skill_activation') or {}
    if name in activation:return activation[name] is True
    versions=[]
    for value in entries.values():
        ref=(value.get('meta') or {}).get('reference') or {}
        if ref.get('id')==name and type(ref.get('version')) is int:versions.append((ref['version'],value))
    return bool(versions) and max(versions,key=lambda pair:pair[0])[1].get('enabled') is True
