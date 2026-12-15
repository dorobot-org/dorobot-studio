// Included in the separate diagnostic copy of BipedNexusBatchEnv.
use serde_json::json;
use nexus3d::rbd::shaders::dynamics::{
    MultibodyLinkStatic, WS_COORDS, WS_JOINT_ROT, WS_KIN_ACC, WS_LTW, WS_QUADS, WS_RB_VELS,
};

type Quads = Vec<glamx::Vec4>;

struct BeforeSolve {
    state: Vec<f32>,
    quads: Quads,
    links: Vec<MultibodyLinkStatic>,
}

impl BipedNexusBatchEnv {
    async fn trace_workspace(&mut self) -> Quads {
        let buffer = self.state.multibodies_mut().links_workspace_buffer().buffer();
        let mut quads = vec![glamx::Vec4::ZERO; buffer.len()];
        self.gpu.slow_read_buffer(buffer, &mut quads).await.unwrap();
        quads
    }

    async fn trace_begin(&mut self) -> BeforeSolve {
        assert_eq!(self.n, 1);
        let buffer = self.state.multibodies_mut().dof_state().buffer();
        let mut state = vec![0.0; buffer.len()];
        self.gpu.slow_read_buffer(buffer, &mut state).await.unwrap();
        let links = self.dbg_links_static().await;
        let quads = self.trace_workspace().await;
        BeforeSolve { state, links, quads }
    }

    async fn inferred_torque(&mut self, before: BeforeSolve)->Vec<f64> {
        let nlinks = self.mjcf.len();
        let ndof = self.idx.dofs_per_batch as usize;
        let stride = self.state.multibodies_mut().dofs_per_batch_count() as usize;
        let ws = self.trace_workspace().await;
        let buffer = self.state.multibodies_mut().gen_accelerations().buffer();
        let mut accel = vec![0.; buffer.len()];
        self.gpu.slow_read_buffer(buffer, &mut accel).await.unwrap();
        let jac = self.dbg_body_jacobians().await;

        let mut actuator_effort = vec![0.0f64; ndof];
        // Explicit dynamics are assembled once at the start of this 5ms step.
        // J, LTW, RB_VELS and KIN_ACC are the solver's actual linearization.
        // Joint coords and DOF velocity advance during the eight 0.625ms iterations.
        for (k,s) in before.links.iter().take(nlinks).enumerate() {
            let off = k * WS_QUADS as usize;
            let quad = |field: u32| ws[off+field as usize];
            let p = &s.local_mprops;
            let mass = 1. / p.inv_mass.x;
            let rotation = Rotation::from_array(quad(WS_LTW).to_array());
            let com = quad(WS_LTW+1).truncate() + rotation * p.com;
            let frame = rotation * p.inertia_ref_frame;
            let inertia = |w: Vec3| frame * ((frame.conjugate()*w) / p.inv_principal_inertia);
            let vel = quad(WS_RB_VELS).truncate();
            let omega = quad(WS_RB_VELS+1).truncate();
            let mut lin_accel = quad(WS_KIN_ACC).truncate() - Vec3::new(0.,0.,-9.81);
            let mut ang_accel = quad(WS_KIN_ACC+1).truncate();
            let mut vel_check = [Vec3::ZERO;2];
            let row = |d: usize, r: usize| {
                let j = (k * ndof + d) * 6 + r;
                Vec3::new(jac[j], jac[j+1], jac[j+2])
            };
            for d in 0..ndof {
                lin_accel += row(d,0)*accel[d];
                ang_accel += row(d,3)*accel[d];
                vel_check[0] += row(d,0)*before.state[d];
                vel_check[1] += row(d,3)*before.state[d];
            }
            let f = mass * lin_accel;
            let moment = inertia(ang_accel) + omega.cross(inertia(omega));
            for d in 0..ndof {
                actuator_effort[d] += (row(d,0).dot(f) + row(d,3).dot(moment)) as f64;
            }
            if k>0{let m=&s.data.motors[5];assert_eq!((m.stiffness,m.damping),(0.,0.));}
        }
        for d in 0..ndof {
            let damping=before.state[stride+d];
            let armature=before.state[2*stride+d];
            let friction=before.state[3*stride+d];
            actuator_effort[d] += ((damping*0.000625+armature)*accel[d]+damping*before.state[d]
                +friction*if before.state[d]==0. {0.} else {before.state[d].signum()}) as f64;
        }
        actuator_effort
    }
}
