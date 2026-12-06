"""Independent task workbenches; props do not imply a specialized skill."""
from copy import deepcopy

_CELLS=[
    dict(id='blocks',title={'zh-CN':'积木工作台','en':'Blocks workbench'},environment_id='g1-nearbench-blocks',
        available=True,reason='',reason_en='',capabilities=['contact-pick-place','manual-capture','rigid-scene']),
    dict(id='cloth',title={'zh-CN':'衣物工作台','en':'Garment workbench'},environment_id='workcell-garment',
        available=True,reason='静态衣物参照；布料变形、抓取和折叠判定尚未接入',
        reason_en='Static garment reference; deformation, cloth grasping and folding scoring are not integrated',capabilities=['manual-capture','rigid-scene']),
    dict(id='screw',title={'zh-CN':'螺丝工作台','en':'Screw workbench'},environment_id='workcell-screw',
        available=True,reason='可采集刚体示教；螺纹、扭矩和拧紧判定尚未接入',
        reason_en='Rigid-body demonstrations; thread, torque and tightening scoring are not integrated',capabilities=['manual-capture','rigid-scene']),
    dict(id='scale',title={'zh-CN':'称重工作台','en':'Weighing workbench'},environment_id='workcell-weighing',
        available=True,reason='可采集容器示教；粉末流动、秤读数和称重判定尚未接入',
        reason_en='Container demonstrations; powder, scale readings and weighing scoring are not integrated',capabilities=['manual-capture','rigid-scene']),
]


def catalogue(scan=None,robot_profile_id=None):
    if robot_profile_id is not None:
        rows=[]
        for item in _CELLS:
            try:rows.append(resolve(item['id'],robot_profile_id))
            except ValueError as error:rows.append(dict(deepcopy(item),available=False,reason=str(error),reason_en=str(error)))
        return rows
    if scan is None:return [resolve(value['id']) for value in _CELLS]
    rows=[]
    for item in _CELLS:
        identifier=item['id']
        rows+=scan.rows('workstations','workstation/'+identifier,lambda:[resolve(identifier)],identifier=identifier,fallback=item)
    return rows
def resolve(identifier,robot_profile_id=None):
    value=next((item for item in _CELLS if item['id']==identifier),None)
    if value is None:raise ValueError('Unknown workbench')
    value=deepcopy(value)
    from robot_profiles import UR3_HAND_E_ID
    if robot_profile_id==UR3_HAND_E_ID:
        if identifier!='blocks':raise ValueError('Hand-E is qualified only for its blocks workbench; other workstation combinations are unavailable')
        from environment_catalog import UR3_HAND_E_BLOCKS
        value['environment_id']=UR3_HAND_E_BLOCKS
        value['capabilities']=['manual-capture','rigid-scene']
        value.update(reason='手动采样可用；自动示教与模型任务效果尚未验收',
            reason_en='Manual capture available; automatic teaching and learned task quality are unqualified')
    if value['environment_id'].startswith('workcell-'):
        value['environment_id']+='-safe-v2'
    from environment_catalog import catalog_contract
    value['environment_contract']=catalog_contract(value['environment_id'])
    return value
def for_environment(identifier):
    from environment_catalog import UR3_HAND_E_BLOCKS
    if identifier==UR3_HAND_E_BLOCKS:return 'blocks'
    return next((value['id'] for value in _CELLS if identifier in (value['environment_id'],value['environment_id']+'-safe-v2')),None)


def require_scene_robot(robot,environment_id):
    from robot_profiles import UR3_HAND_E_ID
    from environment_catalog import UR3_HAND_E_BLOCKS
    if (robot==UR3_HAND_E_ID)!=(environment_id==UR3_HAND_E_BLOCKS):
        raise ValueError('Selected robot and workbench layout are not a supported combination')
