// SPDX-License-Identifier: Apache-2.0
//! Unified [`StudioSimClient`] combining the `DSIM` TCP Data Plane and the
//! `SimControlV1` HTTP Control Plane with fail-closed `FAULT_DISCONNECTED` latching.

use std::fmt;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::dsim::{
    decode_wire_image_meta, decode_wire_joint_state, decode_wire_time, read_frame,
    read_frame_with_first_byte, write_frame, DsimError, DsimFrame, WireImageMeta, WireJointState,
    TAG_IMAGE, TAG_JOINT_STATE, TAG_TIME,
};
use crate::sim_control::{
    BackendDescriptor, ControlAction, ControlResponse, ControlSnapshot, SimControlClient,
    SimControlError,
};

/// Connection & safety state of [`StudioSimClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientState {
    Connected,
    /// Fail-closed latch entered immediately on EOF, socket disconnect, or malformed frame.
    FaultDisconnected { reason: String },
}

/// Errors produced by [`StudioSimClient`].
#[derive(Debug)]
pub enum ClientError {
    FaultDisconnected(String),
    Dsim(DsimError),
    Control(SimControlError),
    NonMonotonicSimTime { previous_ns: i64, got_ns: i64 },
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FaultDisconnected(reason) => write!(f, "FAULT_DISCONNECTED: {reason}"),
            Self::Dsim(e) => write!(f, "{e}"),
            Self::Control(e) => write!(f, "{e}"),
            Self::NonMonotonicSimTime {
                previous_ns,
                got_ns,
            } => write!(
                f,
                "non-monotonic sim_time_ns: got {got_ns} < previous {previous_ns}"
            ),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<SimControlError> for ClientError {
    fn from(err: SimControlError) -> Self {
        Self::Control(err)
    }
}

/// Unified client combining `DSIM` TCP framing + `SimControlV1` HTTP control.
pub struct StudioSimClient {
    host: String,
    data_port: u16,
    control: SimControlClient,
    descriptor: BackendDescriptor,
    data_stream: Option<TcpStream>,
    state: ClientState,
    latest_joint_state: Option<WireJointState>,
    latest_time_ns: Option<i64>,
    latest_image: Option<(WireImageMeta, Vec<u8>)>,
    frames_received: u64,
}

impl StudioSimClient {
    /// Connect to a `SimControlV1` + `DSIM` backend:
    /// 1. `GET /capabilities` to discover capabilities and validate backend metadata
    /// 2. `GET /status` to synchronize `ack`
    /// 3. Connect TCP `DSIM` data stream (using `data_port`, or descriptor's `data_port` if `0`)
    pub fn connect(
        host: impl Into<String>,
        data_port: u16,
        control_port: u16,
        timeout: Duration,
    ) -> Result<Self, ClientError> {
        let host = host.into();
        let mut control = SimControlClient::new(host.clone(), control_port).with_timeout(timeout);
        let descriptor = control.get_capabilities()?;
        let _initial_status = control.get_status()?;

        let resolved_data_port = if data_port != 0 {
            data_port
        } else {
            descriptor.data_port
        };

        let addr_str = format!("{host}:{resolved_data_port}");
        let addr = addr_str
            .to_socket_addrs()
            .map_err(|e| ClientError::Dsim(DsimError::Io(e)))?
            .next()
            .ok_or_else(|| {
                ClientError::FaultDisconnected(format!("cannot resolve DSIM address {addr_str}"))
            })?;

        let stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| ClientError::FaultDisconnected(format!("DSIM TCP connect failed: {e}")))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| ClientError::Dsim(DsimError::Io(e)))?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| ClientError::Dsim(DsimError::Io(e)))?;
        let _ = stream.set_nodelay(true);

        Ok(Self {
            host,
            data_port: resolved_data_port,
            control,
            descriptor,
            data_stream: Some(stream),
            state: ClientState::Connected,
            latest_joint_state: None,
            latest_time_ns: None,
            latest_image: None,
            frames_received: 0,
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn data_port(&self) -> u16 {
        self.data_port
    }

    pub fn descriptor(&self) -> &BackendDescriptor {
        &self.descriptor
    }

    pub fn state(&self) -> &ClientState {
        &self.state
    }

    pub fn is_faulted(&self) -> bool {
        matches!(self.state, ClientState::FaultDisconnected { .. })
    }

    pub fn fault_reason(&self) -> Option<&str> {
        match &self.state {
            ClientState::FaultDisconnected { reason } => Some(reason.as_str()),
            ClientState::Connected => None,
        }
    }

    pub fn frames_received(&self) -> u64 {
        self.frames_received
    }

    pub fn latest_joint_state(&self) -> Option<&WireJointState> {
        self.latest_joint_state.as_ref()
    }

    pub fn latest_time_ns(&self) -> Option<i64> {
        self.latest_time_ns
    }

    pub fn latest_image(&self) -> Option<(&WireImageMeta, &[u8])> {
        self.latest_image
            .as_ref()
            .map(|(m, b)| (m, b.as_slice()))
    }

    pub fn control(&self) -> &SimControlClient {
        &self.control
    }

    pub fn control_mut(&mut self) -> &mut SimControlClient {
        &mut self.control
    }

    pub fn get_status(&mut self) -> Result<ControlSnapshot, ClientError> {
        Ok(self.control.get_status()?)
    }

    pub fn send_control(&mut self, action: ControlAction) -> Result<ControlResponse, ClientError> {
        let resp = self.control.send_command(action)?;
        if matches!(action, ControlAction::Reset) && resp.ok {
            // Simulator clock legitimately resets to 0 on a new reset_id.
            self.latest_time_ns = None;
        }
        Ok(resp)
    }

    pub fn reset(&mut self) -> Result<ControlResponse, ClientError> {
        self.send_control(ControlAction::Reset)
    }

    pub fn pause(&mut self) -> Result<ControlResponse, ClientError> {
        Ok(self.control.pause()?)
    }

    pub fn resume(&mut self) -> Result<ControlResponse, ClientError> {
        Ok(self.control.resume()?)
    }

    pub fn step(&mut self, steps: u32) -> Result<ControlResponse, ClientError> {
        Ok(self.control.step(steps)?)
    }

    pub fn estop(&mut self) -> Result<ControlResponse, ClientError> {
        Ok(self.control.estop()?)
    }

    fn latch_fault(&mut self, reason: String) -> ClientError {
        self.data_stream = None;
        self.state = ClientState::FaultDisconnected {
            reason: reason.clone(),
        };
        ClientError::FaultDisconnected(reason)
    }

    /// Poll for one `DSIM` frame with a short read timeout suitable for UI supervisor loops.
    ///
    /// Only the initial byte wait uses `poll_timeout`: if no byte arrives, returns `Ok(None)`
    /// cleanly without consuming any bytes or latching a fault. Once the first byte of a frame
    /// arrives, the full stream timeout is immediately restored before reading the rest of the
    /// header, metadata, and blob so large payloads on loaded hosts or LAN links can never be
    /// torn by a short poll timeout. Any true peer EOF, broken pipe, reset, or malformed header/
    /// payload immediately latches `ClientState::FaultDisconnected` fail-closed.
    pub fn try_read_next_frame(
        &mut self,
        poll_timeout: Duration,
    ) -> Result<Option<DsimFrame>, ClientError> {
        use std::io::Read;

        if let ClientState::FaultDisconnected { reason } = &self.state {
            return Err(ClientError::FaultDisconnected(reason.clone()));
        }

        let read_result = match self.data_stream.as_mut() {
            Some(stream) => {
                let prev = stream.read_timeout().ok().flatten();
                let _ = stream.set_read_timeout(Some(poll_timeout));
                let mut first = [0u8; 1];
                let first_res = loop {
                    match stream.read(&mut first) {
                        Ok(0) => break Err(DsimError::UnexpectedEof),
                        Ok(_) => break Ok(first[0]),
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => break Err(DsimError::Io(err)),
                    }
                };
                // Always restore full blocking read timeout before reading the remaining frame bytes.
                let _ = stream.set_read_timeout(prev);
                match first_res {
                    Ok(first_byte) => read_frame_with_first_byte(stream, first_byte),
                    Err(err) => Err(err),
                }
            }
            None => Err(DsimError::UnexpectedEof),
        };

        let frame = match read_result {
            Ok(f) => f,
            Err(DsimError::Io(ref io_err))
                if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(err) => {
                return Err(self.latch_fault(err.to_string()));
            }
        };

        self.ingest_frame(frame).map(Some)
    }

    /// Read and decode one `DSIM` frame from the live TCP stream.
    ///
    /// **Fail-closed safety invariant:** on peer EOF, socket disconnect, or any
    /// malformed/oversized DSIM header/payload, this immediately closes the socket
    /// and latches `ClientState::FaultDisconnected`. Subsequent calls continue to
    /// fail closed until an explicit reconnect.
    pub fn read_next_frame(&mut self) -> Result<DsimFrame, ClientError> {
        if let ClientState::FaultDisconnected { reason } = &self.state {
            return Err(ClientError::FaultDisconnected(reason.clone()));
        }

        let read_result = match self.data_stream.as_mut() {
            Some(stream) => read_frame(stream),
            None => Err(DsimError::UnexpectedEof),
        };

        let frame = match read_result {
            Ok(f) => f,
            Err(err) => {
                return Err(self.latch_fault(err.to_string()));
            }
        };

        self.ingest_frame(frame)
    }

    fn ingest_frame(&mut self, frame: DsimFrame) -> Result<DsimFrame, ClientError> {
        // Decode canonical payloads and enforce monotonic sim_time_ns.
        match frame.tag {
            TAG_JOINT_STATE => match decode_wire_joint_state(&frame.meta) {
                Ok(js) => self.latest_joint_state = Some(js),
                Err(err) => return Err(self.latch_fault(err.to_string())),
            },
            TAG_TIME => match decode_wire_time(&frame.meta) {
                Ok(t) => {
                    if let Some(prev) = self.latest_time_ns {
                        if t.time_ns < prev {
                            let reason = format!(
                                "non-monotonic sim_time_ns ({} < {})",
                                t.time_ns, prev
                            );
                            self.latch_fault(reason);
                            return Err(ClientError::NonMonotonicSimTime {
                                previous_ns: prev,
                                got_ns: t.time_ns,
                            });
                        }
                    }
                    self.latest_time_ns = Some(t.time_ns);
                }
                Err(err) => return Err(self.latch_fault(err.to_string())),
            },
            TAG_IMAGE => match decode_wire_image_meta(&frame.meta) {
                Ok(meta) => {
                    if let Some(expected) = meta.expected_rgb_bytes() {
                        if frame.blob.len() != expected {
                            return Err(self.latch_fault(format!(
                                "image blob length {} != expected {}",
                                frame.blob.len(),
                                expected
                            )));
                        }
                    }
                    self.latest_image = Some((meta, frame.blob.clone()));
                }
                Err(err) => return Err(self.latch_fault(err.to_string())),
            },
            _ => {}
        }

        self.frames_received += 1;
        Ok(frame)
    }

    /// Write one `DSIM` frame to the live TCP stream; refuses while faulted and
    /// latches `FAULT_DISCONNECTED` on write errors.
    pub fn send_dsim_frame(&mut self, frame: &DsimFrame) -> Result<(), ClientError> {
        if let ClientState::FaultDisconnected { reason } = &self.state {
            return Err(ClientError::FaultDisconnected(reason.clone()));
        }
        let write_result = match self.data_stream.as_mut() {
            Some(stream) => write_frame(stream, frame),
            None => Err(DsimError::UnexpectedEof),
        };
        if let Err(err) = write_result {
            return Err(self.latch_fault(err.to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn start_mock_http() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /capabilities ") {
                    r#"{"protocol_version":1,"backend_id":"mock-nexus","robot_id":"so101","joint_names":["j0"],"cameras":[],"transports":["tcp-framed"],"capabilities":{"reset":true,"pause_step":true,"record_episode":true,"export_lerobot_v3":true,"remote_host":true,"estop":true},"data_port":0}"#
                } else {
                    r#"{"version":1,"phase":"reset_required","message":"ok","ack":0,"control_epoch":1,"reset_id":0,"sim_tick":0,"paused":false,"estop_latched":false,"recorded_frames":0,"saved_episodes":0,"task_success":null}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        port
    }

    #[test]
    fn client_latches_fault_disconnected_on_eof_and_stays_latched() {
        let http_port = start_mock_http();
        let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let data_port = data_listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (conn, _) = data_listener.accept().unwrap();
            // Immediately drop connection -> abrupt peer EOF
            drop(conn);
        });

        let mut client =
            StudioSimClient::connect("127.0.0.1", data_port, http_port, Duration::from_secs(2))
                .expect("connect should succeed");
        assert_eq!(client.state(), &ClientState::Connected);
        let err = client.read_next_frame().unwrap_err();
        assert!(matches!(err, ClientError::FaultDisconnected(_)));
        assert!(client.is_faulted());

        // Subsequent calls MUST stay fail-closed
        let err2 = client
            .send_dsim_frame(&DsimFrame::new(TAG_TIME, vec![], vec![]))
            .unwrap_err();
        assert!(matches!(err2, ClientError::FaultDisconnected(_)));
        server.join().unwrap();
    }

    #[test]
    fn client_latches_fault_disconnected_on_malformed_magic() {
        let http_port = start_mock_http();
        let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let data_port = data_listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut conn, _) = data_listener.accept().unwrap();
            conn.write_all(b"NOPE000000000000").unwrap();
            conn.flush().unwrap();
        });

        let mut client =
            StudioSimClient::connect("127.0.0.1", data_port, http_port, Duration::from_secs(2))
                .expect("connect should succeed");
        let err = client.read_next_frame().unwrap_err();
        assert!(matches!(err, ClientError::FaultDisconnected(_)));
        assert!(client.fault_reason().unwrap().contains("invalid DSIM magic"));
        server.join().unwrap();
    }

    #[test]
    fn try_read_next_frame_preserves_framing_across_slow_payload() {
        use crate::dsim::encode_frame;
        let http_port = start_mock_http();
        let data_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let data_port = data_listener.local_addr().unwrap().port();

        // Build two frames: first frame dripped slowly across a 60ms pause (longer than 15ms poll!),
        // followed by a second valid frame to prove stream alignment stays intact.
        let frame1 = DsimFrame::new(0x11223344, b"meta-1".to_vec(), vec![0xAB; 4096]);
        let frame2 = DsimFrame::new(0x11223344, b"meta-2".to_vec(), vec![0xCD; 64]);
        let raw1 = encode_frame(&frame1).unwrap();
        let raw2 = encode_frame(&frame2).unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = data_listener.accept().unwrap();
            // Send first 5 bytes of header, pause 60ms (> 15ms poll_timeout), then send the rest + frame2.
            conn.write_all(&raw1[..5]).unwrap();
            conn.flush().unwrap();
            thread::sleep(Duration::from_millis(60));
            conn.write_all(&raw1[5..]).unwrap();
            conn.write_all(&raw2).unwrap();
            conn.flush().unwrap();
        });

        let mut client =
            StudioSimClient::connect("127.0.0.1", data_port, http_port, Duration::from_secs(2))
                .expect("connect should succeed");
        let got1 = client
            .try_read_next_frame(Duration::from_millis(15))
            .expect("slow payload must not fault")
            .expect("frame 1 must complete cleanly");
        assert_eq!(got1, frame1);
        let got2 = client
            .try_read_next_frame(Duration::from_millis(50))
            .expect("frame 2 must remain aligned")
            .expect("frame 2 must arrive");
        assert_eq!(got2, frame2);
        assert!(!client.is_faulted());
        server.join().unwrap();
    }
}
