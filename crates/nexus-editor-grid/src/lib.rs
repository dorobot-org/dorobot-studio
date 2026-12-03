//! Overview-only analytic editor grid. Never participates in physics/sensors.
use glamx::{Pose3,Vec3};
use kiss3d::{camera::Camera3d,context::Context,light::LightCollection,
    post_processing::{OIT_ACCUM_FORMAT,OIT_REVEAL_FORMAT},
    resource::{GpuData,GpuMesh3d,Material3d,RenderContext,RenderPhase,multisample_state},
    scene::{InstancesBuffer3d,ObjectData3d}};
use serde::Deserialize;
use std::{any::Any,cell::RefCell,collections::HashMap,rc::Rc};

#[derive(Clone,Deserialize)]
pub struct GridStyle {
    pub enabled:bool,pub distance:f32,
    pub grid_major:[f32;4],pub grid_minor:[f32;4],pub axis_x:[f32;4],pub axis_y:[f32;4],
}
impl Default for GridStyle {
    fn default()->Self {Self{enabled:false,distance:2.,grid_major:[0.1,0.13,0.18,1.],grid_minor:[0.15,0.18,0.22,1.],axis_x:[0.4,0.1,0.1,1.],axis_y:[0.1,0.3,0.15,1.]}}
}
struct Empty;
impl GpuData for Empty {fn as_any(&self)->&dyn Any{self} fn as_any_mut(&mut self)->&mut dyn Any{self}}
pub struct GridMaterial {
    pub style:Rc<RefCell<GridStyle>>,
    uniform:wgpu::Buffer,group:wgpu::BindGroup,layout:wgpu::PipelineLayout,shader:wgpu::ShaderModule,
    pipelines:HashMap<u32,wgpu::RenderPipeline>,
}
impl GridMaterial {
    pub fn new(style:Rc<RefCell<GridStyle>>)->Self {
        let c=Context::get();
        let uniform=c.create_buffer(&wgpu::BufferDescriptor{label:Some("overview-grid-uniform"),size:144,usage:wgpu::BufferUsages::UNIFORM|wgpu::BufferUsages::COPY_DST,mapped_at_creation:false});
        let binding=c.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor{label:Some("overview-grid-binding"),entries:&[wgpu::BindGroupLayoutEntry{binding:0,visibility:wgpu::ShaderStages::VERTEX_FRAGMENT,ty:wgpu::BindingType::Buffer{ty:wgpu::BufferBindingType::Uniform,has_dynamic_offset:false,min_binding_size:None},count:None}]});
        let group=c.create_bind_group(&wgpu::BindGroupDescriptor{label:Some("overview-grid-group"),layout:&binding,entries:&[wgpu::BindGroupEntry{binding:0,resource:uniform.as_entire_binding()}]});
        let layout=c.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor{label:Some("overview-grid-layout"),bind_group_layouts:&[Some(&binding)],immediate_size:0});
        let shader=c.create_shader_module(Some("overview-grid-shader"),include_str!("grid.wgsl"));
        Self{style,uniform,group,layout,shader,pipelines:HashMap::new()}
    }
    fn pipeline(&mut self,samples:u32)->&wgpu::RenderPipeline {
        self.pipelines.entry(samples).or_insert_with(||{
            let add=wgpu::BlendComponent{src_factor:wgpu::BlendFactor::One,dst_factor:wgpu::BlendFactor::One,operation:wgpu::BlendOperation::Add};
            Context::get().create_render_pipeline(&wgpu::RenderPipelineDescriptor{label:Some("overview-grid-oit"),layout:Some(&self.layout),
                vertex:wgpu::VertexState{module:&self.shader,entry_point:Some("vs_main"),buffers:&[],compilation_options:Default::default()},
                fragment:Some(wgpu::FragmentState{module:&self.shader,entry_point:Some("fs_main"),targets:&[
                    Some(wgpu::ColorTargetState{format:OIT_ACCUM_FORMAT,blend:Some(wgpu::BlendState{color:add,alpha:add}),write_mask:wgpu::ColorWrites::ALL}),
                    Some(wgpu::ColorTargetState{format:OIT_REVEAL_FORMAT,blend:Some(wgpu::BlendState{color:wgpu::BlendComponent{src_factor:wgpu::BlendFactor::Zero,dst_factor:wgpu::BlendFactor::OneMinusSrc,operation:wgpu::BlendOperation::Add},alpha:wgpu::BlendComponent::REPLACE}),write_mask:wgpu::ColorWrites::RED})],compilation_options:Default::default()}),
                primitive:wgpu::PrimitiveState{cull_mode:None,..Default::default()},
                depth_stencil:Some(wgpu::DepthStencilState{format:Context::depth_format(),depth_write_enabled:Some(false),depth_compare:Some(wgpu::CompareFunction::LessEqual),stencil:Default::default(),bias:wgpu::DepthBiasState{constant:-1,slope_scale:0.,clamp:0.}}),
                multisample:multisample_state(samples),multiview_mask:None,cache:None})
        })
    }
}
impl Material3d for GridMaterial {
    fn create_gpu_data(&self)->Box<dyn GpuData>{Box::new(Empty)}
    fn renders_in_transparent_phase(&self)->bool{true}
    fn prepare(&mut self,pass:usize,transform:Pose3,_:Vec3,camera:&mut dyn Camera3d,_:&LightCollection,_:&ObjectData3d,_:&mut dyn GpuData,_:u32,_:u32){
        let(view,projection)=camera.view_transform_pair(pass);
        let mut floats=(projection*view.to_mat4()*transform.to_mat4()).to_cols_array().to_vec();
        let s=self.style.borrow();
        for rgba in [s.grid_major,s.grid_minor,s.axis_x,s.axis_y]{floats.extend(rgba);}
        floats.extend([s.distance,0.,0.,0.]);
        let bytes=floats.iter().flat_map(|x|x.to_ne_bytes()).collect::<Vec<_>>();
        Context::get().write_buffer(&self.uniform,0,&bytes);
    }
    fn render(&mut self,_:usize,_:Pose3,_:Vec3,_:&mut dyn Camera3d,_:&LightCollection,_:&ObjectData3d,_:&mut GpuMesh3d,_:&mut InstancesBuffer3d,_:&mut dyn GpuData,pass:&mut wgpu::RenderPass<'_>,context:&RenderContext){
        if context.phase!=RenderPhase::Transparent{return;}
        self.pipeline(context.sample_count);
        pass.set_pipeline(&self.pipelines[&context.sample_count]);pass.set_bind_group(0,&self.group,&[]);pass.draw(0..6,0..1);
    }
}
