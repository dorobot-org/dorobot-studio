"""Data-only reference packages, using the existing bounded ZIP registry."""
import json
from pathlib import Path
import shutil
import tempfile
import uuid
import zipfile

import zealot_contract as reference


def validate_payload(directory,manifest):
    from task_packages import _read,_hash,_safetensors_header,_schemas,_requirements
    from environment_catalog import normalize_environment_contract
    model=directory/'model/policy.safetensors'
    value=reference.load_metadata(model)
    if (_hash(directory/'model/policy.json')!=manifest['model']['contract_sha256']
            or reference.scene_digest(value['reference'])!=manifest['model']['scene_sha256']
            or manifest['model'].get('contract_schema')!=reference.CONTRACT
            or manifest['model'].get('reference')!=value['reference']):
        raise ValueError('Reference package/model/scene identities disagree')
    if value.get('optimizer_sha256') is not None or value.get('resume_modes')!=['weights']:
        raise ValueError('Deployment reference packages cannot contain or promise optimizer state')
    if normalize_environment_contract(manifest.get('environment_contract'))['id']!='flat':
        raise ValueError('The initial native reference supports only its flat collision plane')
    inputs,outputs=_schemas(reference.RUNNER,value)
    if (manifest.get('input_schema')!=inputs or manifest.get('output_schema')!=outputs
            or manifest.get('requirements')!=_requirements(reference.RUNNER)):
        raise ValueError('Reference runner schemas or dependencies were changed')
    header=_safetensors_header(model)
    widths={'actor':[395,256,256,128,12],'critic':[90,512,256,128,1]}
    for prefix,dims in widths.items():
        for index,(a,b) in enumerate(zip(dims,dims[1:])):
            for name,shape in ((f'{prefix}.w_{index}',[b,a]),(f'{prefix}.b_{index}',[b])):
                if header.get(name,{}).get('shape')!=shape or header[name]['dtype']!='F32':
                    raise ValueError('Reference package tensor architecture differs')
    return value


def export_package(config,source):
    from task_packages import (_atomic,_hash,_identifier,_text,_frozen_task,_schemas,_requirements,
                               _manifest,SCHEMA)
    from environment_catalog import normalize_environment_contract
    value=reference.load_metadata(source)
    output=Path(config['output']).resolve();output.mkdir(parents=True,exist_ok=True)
    package=output/'task-package.zip'
    if package.exists():raise ValueError('Deployment package exists; choose a new output directory')
    module_id=_identifier(config['id']);title=_text(config['title'],'title',200)
    description=_text(config.get('description',title),'description',2000)
    if (output/'cancel').exists():raise InterruptedError('Reference deployment export cancelled')
    task=_frozen_task(dict(id=config.get('task_id',module_id),title=title,instruction=description))
    environment=normalize_environment_contract(None)
    with tempfile.TemporaryDirectory(prefix='.reference-package-',dir=output) as temporary:
        stage=Path(temporary);model=stage/'model';model.mkdir()
        before=reference.sha256(source)
        shutil.copyfile(source,model/'policy.safetensors')
        if reference.sha256(source)!=before or reference.sha256(model/'policy.safetensors')!=before:
            raise ValueError('Reference model changed during package export')
        deployment=dict(value,optimizer_sha256=None,resume_modes=['weights'],inference_only=True)
        _atomic(model/'policy.json',deployment)
        inputs,outputs=_schemas(reference.RUNNER,deployment)
        manifest=dict(schema=SCHEMA,id=module_id,version=config.get('version','1.0.0'),
            title=title,description=description,capability='locomotion',runner=reference.RUNNER,
            task=task,checkpoint_relative='model/policy.safetensors',environment_contract=environment,
            model=dict(contract_schema=reference.CONTRACT,scene_sha256=reference.scene_digest(value['reference']),
                contract_relative='model/policy.json',contract_sha256=_hash(model/'policy.json'),
                reference=value['reference'],environment_contract=environment),
            input_schema=inputs,output_schema=outputs,requirements=_requirements(reference.RUNNER),files=[])
        for path in sorted(model.iterdir()):
            manifest['files'].append(dict(path=path.relative_to(stage).as_posix(),bytes=path.stat().st_size,sha256=_hash(path)))
        _manifest(manifest);validate_payload(stage,manifest);_atomic(stage/'manifest.json',manifest)
        pending=output/('.package-'+uuid.uuid4().hex+'.pending')
        try:
            with zipfile.ZipFile(pending,'w',compression=zipfile.ZIP_STORED) as archive:
                for name in ['manifest.json',*[f['path'] for f in manifest['files']]]:
                    if (output/'cancel').exists():raise InterruptedError('Reference package export cancelled')
                    archive.write(stage/name,name)
            pending.rename(package)
        finally:pending.unlink(missing_ok=True)
    result=dict(schema=SCHEMA,id=module_id,version=manifest['version'],runner=reference.RUNNER,
        package=str(package),filename=package.name,bytes=package.stat().st_size,sha256=_hash(package),manifest=manifest)
    _atomic(output/'export.json',result);_atomic(output/'progress.json',dict(phase='completed',step=2,total=2))
    return result
