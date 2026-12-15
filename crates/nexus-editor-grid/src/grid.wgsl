// One depth-tested plane, with analytical pixel coverage and continuous LOD.
struct Uniforms { view_projection:mat4x4<f32>,major:vec4<f32>,minor:vec4<f32>,axis_x:vec4<f32>,axis_y:vec4<f32>,params:vec4<f32> }
@group(0) @binding(0) var<uniform> u:Uniforms;
struct Vertex { @builtin(position) position:vec4<f32>,@location(0) world:vec2<f32>,@location(1) view_depth:f32 }
@vertex fn vs_main(@builtin(vertex_index) index:u32)->Vertex {
    let corners=array<vec2<f32>,6>(vec2(-6.,-6.),vec2(6.,-6.),vec2(6.,6.),vec2(-6.,-6.),vec2(6.,6.),vec2(-6.,6.));
    let xy=corners[index];var p=u.view_projection*vec4(xy,.0015,1.);
    // Match the host renderer's projection convention, including its depth.
    let depth=p.w;
    return Vertex(p,xy,depth);
}
fn periodic_coverage(xy:vec2<f32>,footprint:vec2<f32>,spacing:f32,width:f32)->f32 {
    let g=xy/spacing;let fw=max(footprint/spacing,vec2(1e-6));
    let d=abs(fract(g+.5)-.5);
    // Integrate the line over the pixel footprint. Subpixel lines retain
    // their energy instead of becoming a half-opaque pixel at each centre.
    let w=vec2(width/spacing);
    let a=clamp((w+fw)*.5-d,vec2(0.),min(w,fw))/fw;
    // Fade each family independently before its spacing becomes sub-pixel.
    let fade=vec2(1.)-smoothstep(vec2(.12),vec2(.4),fw);
    return max(a.x*fade.x,a.y*fade.y);
}
struct Fragment { @location(0) accum:vec4<f32>,@location(1) reveal:f32 }
@fragment fn fs_main(v:Vertex)->Fragment {
    // Derivatives are evaluated in uniform control flow, before any discard.
    let fw=max(fwidth(v.world),vec2(1e-6));
    let edge=1.-smoothstep(5.5,6.,max(abs(v.world.x),abs(v.world.y)));
    let major=periodic_coverage(v.world,fw,1.,.008)*edge;
    let minor=periodic_coverage(v.world,fw,.5,.004)*edge
        *(1.-smoothstep(2.5,3.,max(abs(v.world.x),abs(v.world.y))))
        *(1.-smoothstep(4.,7.,u.params.x));
    let ax=clamp((.006+fw.y)*.5-abs(v.world.y),0.,min(.006,fw.y))/fw.y*edge;
    let ay=clamp((.006+fw.x)*.5-abs(v.world.x),0.,min(.006,fw.x))/fw.x*edge;
    let wy=ay;let wx=ax*(1.-wy);let wm=major*(1.-wy)*(1.-ax);
    let wn=minor*(1.-major)*(1.-wy)*(1.-ax);
    let sum=wy+wx+wm+wn;
    let alpha=clamp(sum*.7,0.,.7);
    let rgb=(u.axis_y.rgb*wy+u.axis_x.rgb*wx+u.major.rgb*wm+u.minor.rgb*wn)/max(sum,1e-6);
    if alpha<.001 { discard; }
    let z=abs(v.view_depth);let weight=clamp(10./(1e-5+pow(z/5.,2.)+pow(z/200.,6.)),1e-2,3e3);
    return Fragment(vec4(rgb*alpha,alpha)*weight,alpha);
}
