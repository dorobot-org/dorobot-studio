"""Reproduce the authored 200 Hz cycle and constrained torques with CPU tools."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil

import numpy as np
import zealot_walk23_stack as stack


def load_generator(name):
    path = stack.SOURCE / (name+'_generator.py')
    spec = importlib.util.spec_from_file_location('zealot_walk23_'+name,path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def generate(output):
    """Write into a new output directory. Runtime always uses the frozen assets."""
    from importlib.metadata import version
    output = Path(output).resolve()
    if output.is_relative_to(stack.DATA) or output.is_relative_to(stack.SOURCE):
        raise ValueError('Supply a separate empty working directory')
    output.mkdir(parents=True,exist_ok=True)
    if any(output.iterdir()):
        raise ValueError('Generation output directory must be empty')
    body = stack.base.ROOT/'data/robot_profiles/g1-23dof/g1_23dof_rev_1_0.urdf'
    generated = load_generator('asset').convert(stack.base.ROOT,body,output)
    locked_body = json.loads((stack.DATA/'g1-23-import.json').read_bytes())
    if generated['joint_order'] != locked_body['joint_order'] or abs(generated['source_mass_kg']-locked_body['mass_kg'])>1e-6:
        raise ValueError('Imported body differs from the locked official 23-joint asset')
    shutil.copyfile(stack.DATA/'g1-23-import.json',output/'g1-23-import.json')
    params = np.load(stack.DATA/'gait-parameters.npz',allow_pickle=False)
    motion = load_generator('gait').generate(output,params['pelvis'],params['waist'])
    sphere,points = load_generator('sole').verified(body,output)
    locked = json.loads((stack.DATA/'source-foot-spheres.json').read_bytes())
    for name,values in sphere['sphere_transforms'].items():
        np.testing.assert_allclose(values,locked['sphere_transforms'][name],rtol=0,atol=1e-12)
    if sphere['max_world_center_error_m'] >= 1e-12:
        raise ValueError('Source sole sphere centers differ from converted geometry')
    # The retained historical collision manifest also records its original FK witness.
    shutil.copyfile(stack.DATA/'source-foot-spheres.json',output/'source-foot-spheres.json')
    torque = load_generator('torque').generate(output,points)
    expected_q = json.loads((stack.DATA/'walk23-reference.json').read_bytes())
    expected_tau = json.loads((stack.DATA/'torque-contract.json').read_bytes())
    for key in ('q','qd','root','root_v','feet','bodies','body_v','support'):
        np.testing.assert_allclose(motion[key],expected_q[key],rtol=0,atol=2e-8,err_msg=key)
    for key in ('kp','kd','effort','position_limits','tau_walk','tau_static'):
        np.testing.assert_allclose(torque[key],expected_tau[key],rtol=0,atol=2e-5,err_msg=key)
    for key in ('joint_names','body_names'):
        if motion[key] != expected_q[key]:
            raise ValueError(f'Reference bindings differ for {key}')
    result = dict(versions={k:version(k) for k in ('numpy','mujoco','scipy','osqp')},
                  asset=generated,sphere_max_error_m=sphere['max_world_center_error_m'],
                  max_torque_difference_nm=float(np.max(np.abs(np.array(torque['tau_walk'])-expected_tau['tau_walk']))),
                  reproduced_sha256={k:stack.sha(output/k) for k in
                      ('g1-23-zealot.xml','walk23-reference.json','torque-contract.json')})
    return result


if __name__=='__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output',type=Path)
    print(json.dumps(generate(parser.parse_args().output),indent=2))
