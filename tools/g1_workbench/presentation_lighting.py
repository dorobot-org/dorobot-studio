"""World-space lighting; intensities are art multipliers, not measured lux."""
import numpy as np


def workshop_lighting(environment,render_rotation):
    rotation=np.asarray(render_rotation)
    def vector(value):return (rotation@np.asarray(value,dtype=float)).tolist()
    if environment['id'] in ('g1-nearbench-blocks','dual-ur3-hande-fixed-bench-25mm-v1'):
        # Presentation only: this open workcell has no workshop window/lamp rig.
        # Give its main viewport and saved-state replay the same explicit rig;
        # the calibrated policy cameras retain their frozen sensor recipe.
        def key(color,intensity):
            return dict(kind='directional',direction=vector([.4,.65,-1.]),
                        color=color,intensity=intensity,shadows=True)
        fill=dict(kind='directional',direction=vector([-.5,-.2,-1.]),
                  color=[.82,.91,1.],intensity=.3,shadows=False)
        return dict(day=dict(lights=[key([1.,.97,.92],3.8),fill],
                             ambient=.035,environment=.3,environment_rotation=.4,
                             exposure=1.25,contrast=1.12,saturation=1.03,
                             shadow_softness=1.8,ssao_radius_m=.06,background=[.22,.26,.3]),
                    night=dict(lights=[key([.82,.9,1.],2.4)],
                               ambient=.025,environment=.16,environment_rotation=.4,
                               exposure=1.,contrast=1.08,saturation=1.,
                               shadow_softness=1.8,ssao_radius_m=.06,background=[.018,.025,.04]))
    if environment['id']!='workshop-four-stations-realistic':return None
    objects={item['id']:item for item in environment['objects']}
    def spot(position,target,intensity,range_,*,shadows=False,color=(1.,.91,.78),outer=.7):
        return dict(kind='spot',position=vector(position),direction=vector(np.asarray(target)-position),
                    color=list(color),intensity=intensity,range=range_,inner_angle=outer*.65,
                    outer_angle=outer,shadows=shadows)
    day=[dict(kind='directional',direction=vector([.25,-.8,-.55]),color=[1.,.95,.86],
              intensity=5.,shadows=True),
         dict(kind='directional',direction=vector([-.1,.8,-.5]),color=[.82,.91,1.],intensity=.4,shadows=False)]
    night=[spot([0.,5.78,2.62],[0.,.8,0.],2.8,12.,shadows=True,outer=.9)]
    for station in environment['stations']:
        suffix=station['id'];table=objects[station['table_id']]
        lamp=objects['task-diffuser-'+suffix]
        position=np.asarray(lamp['position'])+np.array([0.,0.,-.02])
        target=np.asarray(table['position'])+np.array([0.,0.,.74])
        day.append(spot(position,target,1.,2.4,color=(1.,.97,.91),shadows=True))
        night.append(spot(position,target,3.4,2.8,shadows=True))
    # Keep headroom through AgX, but do not flatten the entire room to avoid
    # highlights. A stronger window key and restrained fill retain form.
    return dict(day=dict(lights=day,ambient=.03,environment=.38,environment_rotation=.4,
                         exposure=2.,contrast=1.12,saturation=1.06,shadow_softness=1.8,
                         background=[.22,.26,.3]),
                night=dict(lights=night,ambient=.02,environment=.13,environment_rotation=.4,
                           exposure=1.,shadow_softness=1.8,background=[.018,.025,.04]))
