"""Frozen Agent/orchestration validation and observable simulation tool calls."""
import json
import os
import urllib.parse
import urllib.request
import uuid


def validate_rules(rules):
    if not isinstance(rules,dict):raise ValueError('Conditions must be a structured rule object')
    if 'all' in rules or 'any' in rules:
        if len(rules)!=1:raise ValueError('Condition groups accept only all or any')
        values=rules.get('all',rules.get('any'))
        if not isinstance(values,list) or not values:raise ValueError('Condition group must contain rules')
        for child in values:validate_rules(child)
        return
    if set(rules)!={'source','path','operator','value'}:raise ValueError('A condition needs source/path/operator/value')
    # The measured task assessment applies the selected Task.conditions. A
    # language model may compose these results, never replace their thresholds.
    if (rules['source']!='task_observation' or rules['path']!='assessment.success'
            or rules['operator']!='eq' or rules['value'] is not True):
        raise ValueError('Use task_observation assessment.success == true; task thresholds stay in Task.conditions')


def observe_path(value,path):
    for name in path.split('.'):
        if isinstance(value,dict) and name in value:value=value[name]
        elif isinstance(value,list) and name.isdigit() and int(name)<len(value):value=value[int(name)]
        else:return None
    return value


def evaluate_rules(rules,sources):
    validate_rules(rules)
    if 'all' in rules or 'any' in rules:
        key='all' if 'all' in rules else 'any'
        values=[evaluate_rules(child,sources) for child in rules[key]]
        if key=='all':return False if False in values else None if None in values else True
        return True if True in values else None if None in values else False
    value=observe_path(sources.get(rules['source']),rules['path'])
    return None if value is None else value is rules['value']


def endpoint_reply(agent,messages,tools=None):
    endpoint=agent['endpoint'].rstrip('/')
    if not endpoint.endswith('/chat/completions'):endpoint+='/chat/completions'
    config=agent.get('parameters') or {};key=os.environ.get(config.get('api_key_env','DOROBOT_ROBOTICS_LLM_API_KEY'))
    payload=dict(model=agent['model'],messages=messages)
    if tools:payload.update(tools=tools,tool_choice='auto')
    headers={'Content-Type':'application/json'}
    if key:headers['Authorization']='Bearer '+key
    call=urllib.request.Request(endpoint,data=json.dumps(payload,ensure_ascii=False).encode(),headers=headers)
    with urllib.request.urlopen(call,timeout=float(config.get('timeout_seconds',60))) as response:reply=json.load(response)
    return reply['choices'][0]['message']


def orchestration_issues(document,resources):
    from studio_runtime import resource
    config=document.get('parameters') or {};issues=[]
    if set(config)-{'bindings','retry_limit','timeout_sim_s','cancel_propagates'}:issues.append('Unsupported orchestration execution settings; per_step branches are not implemented')
    retries=config.get('retry_limit',0);timeout=config.get('timeout_sim_s',30)
    if type(retries) is not int or not 0<=retries<=3:issues.append('retry_limit must be 0..3')
    if type(timeout) not in (int,float) or not 0<timeout<=3600:issues.append('timeout_sim_s must be positive and at most 3600')
    if config.get('cancel_propagates',True) is not True:issues.append('Simulation orchestration requires cancellation propagation')
    count=len(document['steps'])
    for binding in config.get('bindings',[]):
        if set(binding)!={'from_step','from_path','to_step','to_argument'}:issues.append('Bindings need from_step/from_path/to_step/to_argument');continue
        if (type(binding['from_step']) is not int or type(binding['to_step']) is not int
            or not 0<=binding['from_step']<binding['to_step']<count):issues.append('Bindings must refer to an earlier completed step')
        if not isinstance(binding['from_path'],str) or not isinstance(binding['to_argument'],str):issues.append('Binding paths must be strings')
    if retries:
        for step in document['steps']:
            if step.get('simulation_stub'):continue
            skill=resource(resources,'skill_instances',step['skill']);definition=resource(resources,'skill_definitions',skill['definition'])
            task=resource(resources,'tasks',definition['task'])
            if not (task.get('configuration') or {}).get('retry_safe'):issues.append('Retry requires the task explicit retry_safe contract')
    return issues


def validate_arguments(schema,value):
    if not isinstance(value,dict):raise ValueError('Tool arguments must be an object')
    properties=schema.get('properties',{})
    for key in schema.get('required',[]):
        if key not in value:raise ValueError('Missing tool argument '+key)
    if schema.get('additionalProperties') is False and set(value)-set(properties):raise ValueError('Unknown tool argument')
    for key,item in value.items():
        rule=properties.get(key,{})
        expected=rule.get('type')
        types={'string':str,'object':dict,'array':list,'number':(float,int),'integer':int,'boolean':bool}
        if expected in types and (not isinstance(item,types[expected]) or expected in ('number','integer') and isinstance(item,bool)):
            raise ValueError('Tool argument type mismatch: '+key)
        if 'enum' in rule and item not in rule['enum']:raise ValueError('Tool argument enum mismatch: '+key)


def dependency_issues(resources,skills):
    from studio_runtime import resource
    from studio_skill_gate import skill_is_enabled
    issues=[]
    for reference in skills:
        try:
            skill=resource(resources,'skill_instances',reference)
            if not skill_is_enabled(resources,reference):raise ValueError('Skill is disabled by its canonical activation gate')
            definition=resource(resources,'skill_definitions',skill['definition'])
            task=resource(resources,'tasks',definition['task'])
            scene=resource(resources,'scenes',task['scene'])
            device=resource(resources,'devices',skill['device'])
            contracts=[definition['contract'],task['contract'],scene['contract'],device['contract']]
            if skill.get('model'):contracts.append(resource(resources,'models',skill['model'])['contract'])
            if any(contract!=contracts[0] for contract in contracts[1:]):raise ValueError('Skill contracts are incompatible')
            if not definition.get('call_schema') or not isinstance(definition['call_schema'],dict):raise ValueError('Missing input call schema')
            conditions=task['conditions']
            if not (task.get('configuration') or {}).get('native_operation') and not conditions.get('observables'):
                raise ValueError('Task needs observable completion conditions before Agent use')
        except (ValueError,KeyError) as error:issues.append(str(error))
    return issues


def run_sequence(owner,context,document):
    from studio_runtime import resource,json_copy
    from studio_skill_gate import skill_is_enabled
    resources=context['resources'];results=[]
    config=document.get('parameters') or {}
    prior_budget=owner.execution_budget
    owner.execution_budget=dict(started_sim=float(owner.runtime.sim.time) if owner.runtime else 0.,timeout_sim_s=config.get('timeout_sim_s',30))
    try:
        for index,step in enumerate(document['steps']):
            owner.check()
            if step.get('simulation_stub'):
                results.append(dict(step=index,simulation_stub=True,success=None,observed=False,message='Logical navigation stub only'))
                continue
            skill=resource(resources,'skill_instances',step['skill']);definition=resource(resources,'skill_definitions',skill['definition'])
            arguments=json_copy(step['arguments'])
            for binding in config.get('bindings',[]):
                if binding['to_step']==index:
                    value=observe_path(results[binding['from_step']],binding['from_path'])
                    if value is None:raise ValueError('Binding observation is missing: '+binding['from_path'])
                    arguments[binding['to_argument']]=value
            validate_arguments(definition['call_schema'],arguments)
            nested=json_copy(context);nested['request'].update(operation='invoke_skill',skill=step['skill'],parameters=dict(arguments=arguments))
            for attempt in range(config.get('retry_limit',0)+1):
                owner.check()
                if not skill_is_enabled(context['resources'],step['skill']):raise ValueError('Skill is disabled by its canonical activation gate')
                success,evidence,message=owner.execute(nested)
                # A single call may consume the final budget. Check after it,
                # before a retry/next step and before declaring final success.
                owner.check()
                if success is not False:break
            results.append(dict(step=index,success=success,evidence=evidence,message=message))
            if success is False:return False,dict(steps=results),'Orchestration stopped at failed measured task'
        owner.check()
        return True if results and all(item.get('success') is True for item in results) else None,dict(steps=results),'Orchestration finished; unassessed steps remain unassessed'
    finally:owner.execution_budget=prior_budget


def execute_agent_operation(owner,context):
    from studio_runtime import resource,ref_key,json_copy
    request=context['request'];resources=context['resources'];operation=request['operation'];parameters=request.get('parameters') or {}
    if operation in ('validate_agent','validate_orchestration'):
        validation=context.get('validation')
        if not validation:raise ValueError('Validation needs the service frozen subject fingerprint')
        kind=validation['kind'];subject=validation['subject']
        document=resource(resources,'agents' if kind=='agent' else 'orchestrations',subject)
        if kind=='agent' and parameters.get('stage')=='compile':
            instruction=(document.get('parameters') or {}).get('instruction',parameters.get('instruction',''))
            prompt=('Translate the requested completion condition into JSON only. Allowed rule is '+
                '{"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]}. '+
                'Use all/any compositions only; do not invent observations or change task thresholds. Return {"rules":...,"unresolved":[]}. Request: '+instruction)
            reply=endpoint_reply(document,[dict(role='user',content=prompt)])
            content=reply.get('content','').strip()
            if content.startswith('```'):content=content.split('\n',1)[1].rsplit('```',1)[0]
            draft=json.loads(content)
            validate_rules(draft['rules'])
            return None,dict(condition_draft=draft,source_instruction=instruction,requires_user_review=True),'Condition draft generated; save a reviewed Agent version before validation'
        skills=document['skills'] if kind=='agent' else [step['skill'] for step in document['steps'] if not step.get('simulation_stub')]
        issues=dependency_issues(resources,skills)
        if kind=='agent':
            endpoint=urllib.parse.urlparse(document['endpoint'])
            if endpoint.scheme not in ('https','http') or not endpoint.hostname:issues.append('Agent endpoint must be an explicit HTTP(S) model API')
            if not document.get('model'):issues.append('Select an endpoint model')
            try:validate_rules((document.get('parameters') or {}).get('rules'))
            except ValueError as error:issues.append(str(error))
        else:issues+=orchestration_issues(document,resources)
        receipt=dict(id='validation-'+uuid.uuid4().hex,kind=kind,subject=subject,subject_fingerprint=validation['fingerprint'],
            valid=not issues,message='Contracts and observable conditions validated' if not issues else 'Validation needs corrections',issues=issues)
        owner.emit(context,'validated',receipt=receipt)
        return None,dict(validation=receipt),'Validation completed; no business action executed'
    if operation=='run_orchestration':
        document=resource(resources,'orchestrations',request['orchestration'])
        issues=orchestration_issues(document,resources)
        if issues:raise ValueError('; '.join(issues))
        return run_sequence(owner,context,document)
    agent=resource(resources,'agents',request.get('agent'))
    issues=dependency_issues(resources,agent['skills'])
    if issues:raise ValueError('; '.join(issues))
    from studio_octos import run_octos_agent
    return run_octos_agent(owner,context,agent)
