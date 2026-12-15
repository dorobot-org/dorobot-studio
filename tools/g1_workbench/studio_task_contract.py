"""Physical task matching for Studio model bindings, independent of IDs/labels."""
import copy
import math

from task_workflows import (default_workflow,normalize_workflow,resolve_workflow,instruction_side,
                            CUSTOM_23_MEASURED_PLACEMENT_POSTURE)

COMPLETION_FIELDS={'timeout_seconds','tolerance_m','min_lift_m','hold_seconds','max_penetration_m'}


def selected_workflow(task):
    config=task.get('configuration') or {}
    workflow=copy.deepcopy(config.get('workflow') or default_workflow(config.get('template_id','pick-place-left')))
    if config.get('template_id') and config['template_id']!=workflow.get('template_id'):
        raise ValueError('Selected task template and explicit workflow disagree')
    if workflow['success']['kind']=='pick-place':
        declared=config.get('posture_profile');embedded=workflow.get('posture_profile')
        if declared and embedded and declared!=embedded:raise ValueError('Selected task posture declarations disagree')
        workflow['posture_profile']=declared or embedded or CUSTOM_23_MEASURED_PLACEMENT_POSTURE
    instruction=config.get('instruction')
    side=instruction_side(instruction) if instruction else None
    if side and workflow['success'].get('side') and side!=workflow['success']['side']:
        raise ValueError('Selected task instruction arm contradicts its physical workflow')
    workflow=normalize_workflow(workflow,instruction=instruction)
    conditions=task['conditions']
    for name in ('timeout_sim_s','xy_tolerance_mm','minimum_lift_mm','continuous_stable_s','maximum_penetration_mm'):
        value=conditions[name]
        if type(value) not in (int,float) or not math.isfinite(value):raise ValueError('Task completion conditions must be finite numeric values')
    values=dict(timeout_seconds=conditions['timeout_sim_s'],tolerance_m=conditions['xy_tolerance_mm']/1000,
        min_lift_m=conditions['minimum_lift_mm']/1000,hold_seconds=conditions['continuous_stable_s'],
        max_penetration_m=conditions['maximum_penetration_mm']/1000)
    for name,value in values.items():
        if type(value) not in (int,float) or not math.isfinite(value):raise ValueError('Task completion conditions must be finite numeric values')
        if name in workflow['success']:workflow['success'][name]=value
    return workflow


def physical_semantics(task):
    workflow=copy.deepcopy(resolve_workflow(task))
    workflow.pop('goal',None) # Display label, never a physical target.
    workflow['success'].pop('description',None)
    for name in COMPLETION_FIELDS:workflow['success'].pop(name,None)
    # Dataset generation mode/count do not change what a loaded policy does.
    # Seed, variation, template, side, object, target, pose and posture remain.
    workflow['collection'].pop('method',None)
    workflow['collection'].pop('target_episodes',None)
    side=instruction_side(task.get('instruction'))
    if side and workflow['success'].get('side') and side!=workflow['success']['side']:
        raise ValueError('Task instruction arm contradicts its physical workflow')
    return workflow


def require_same_physical_task(source,selected):
    expected=physical_semantics(source);actual=physical_semantics(selected)
    def differences(left,right,prefix='workflow'):
        if isinstance(left,dict) and isinstance(right,dict):
            return [path for key in sorted(set(left)|set(right)) for path in differences(left.get(key),right.get(key),prefix+'.'+key)]
        return [] if left==right else [prefix]
    changed=differences(expected,actual)
    if changed:raise ValueError('Selected physical task differs from model source: '+', '.join(changed))
    return actual
