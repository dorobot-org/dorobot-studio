//! What a real robot gate (`GateCore`) and a real RNC/1 driver (`Rnc1G1Node`) sent in 27 scenarios,
//! recorded in one process on a simulated clock, with a simulated arm behind the driver.
//!
//! Each line is a time in ms and what happened then:
//! - `state`: a `robot.state` of the gate, with `gate_state`, `phase`, `robot_state`, `arm_mode`,
//!   `handback` (id:status:reason), `mode.pending`, `mode.granted`, `robot.status_age_ms`,
//!   `robot.freeze`, `robot.fault`, `robot.recoverable`, the recovery prompt's id,
//!   `robot.stop_confirmed`, `robot.stop_request` and the ms of `robot.sent`. `-` is null. Ids are
//!   shortened here (the gate got them as Studio makes them), and fields that Studio does not read
//!   are left out.
//! - `event`: a `robot.safety_event`, with its `mode_id` and reason.
//! - `asked`: somebody asked for a stop, not for the same one again. `answered`: the gate got a
//!   report that the driver made after it had received an `estop` sent since then. The recorder
//!   knows both from the wires, not from what the gate or the driver say.
//! - `note`: what happened to the robot.
//! - the others: what Studio asked for, and how it ended; a stop with its id, also the one that a
//!   failed Stand / Reset sent.
//!
//! The wires take no time, but for the last seven scenarios after the first stop: there 20 ms to the
//! driver and 300 ms back. So a report about that stop reaches the gate after the next one, and the
//! answer to left X after a Stand / Reset.
//!
//! Made by dorobot's `tests/_studio_recordings.py`; its `tests/test_studio_recordings.py` keeps the
//! same file in `tests/fixtures/studio/recorded.rs`. Change neither by hand.

pub const RECORDED: &str = "\
# driver_killed_following
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note driver killed
2960 state TELEOP FOLLOW RUNNING arm_sdk - - m1 420 - - no - no - 2960
3460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 920 - - no - no - 3460
3560 state TELEOP NONE RUNNING arm_sdk - - m1 1020 - - no - no - 3560
3560 event mode_lost m1 robot_status_stale
3560 state LEASED NONE RUNNING arm_sdk - - - 1020 - - no - no - 3560
4060 state LEASED NONE RUNNING arm_sdk - - - 1520 - - no - no - 4060
4560 state LEASED NONE RUNNING arm_sdk - - - 2020 - - no - no - 4560
5060 state LEASED NONE RUNNING arm_sdk - - - 2520 - - no - no - 5060
5105 stop plain s1
5105 asked
5105 state ESTOPPED NONE RUNNING arm_sdk - - - 2565 - - no - no s1 5105
5620 state ESTOPPED NONE RUNNING arm_sdk - - - 3080 - - no - no s1 5620
6105 stop_ended unconfirmed s1
6120 state ESTOPPED NONE RUNNING arm_sdk - - - 3580 - - no - no s1 6120
6620 state ESTOPPED NONE RUNNING arm_sdk - - - 4080 - - no - no s1 6620
7120 state ESTOPPED NONE RUNNING arm_sdk - - - 4580 - - no - no s1 7120
7605 reset
7605 state ESTOPPED NONE RUNNING arm_sdk - - - 5065 - - no - no s1 7605
7605 asked
7605 state ESTOPPED NONE RUNNING arm_sdk - - - 5065 - - no - no s2 7605
8120 state ESTOPPED NONE RUNNING arm_sdk - - - 5580 - - no - no s2 8120
8605 reset_ended failed s2
8620 state ESTOPPED NONE RUNNING arm_sdk - - - 6080 - - no - no s2 8620
9120 state ESTOPPED NONE RUNNING arm_sdk - - - 6580 - - no - no s2 9120
9620 state ESTOPPED NONE RUNNING arm_sdk - - - 7080 - - no - no s2 9620
10105 note driver restarted
10120 answered
10120 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s2 10120
10120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 10120
10120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 10120
10620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 10620
11120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 11120
11620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 11620
12105 stop plain s3
12105 asked
12105 answered
12105 state ESTOPPED NONE ESTOPPED - - - - 185 - - no - no s3 12105
12105 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s3 12105
12105 stop_ended confirmed s3
12620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s3 12620
13105 reset
13105 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s3 13105
13105 state IDLE NONE HOLDING - - - - 0 - - no - no s3 13105
13105 state LEASED NONE HOLDING - - - - 0 - - no - no s3 13105
13105 reset_ended ok
13620 state LEASED NONE HOLDING - - - - 100 - - no - no s3 13620
# driver_killed_after_confirmed_stop
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
4105 note driver killed
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4120
4620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 600 confirmed - no - yes s1 4620
5040 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1020 confirmed - no - no s1 5040
5540 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1520 confirmed - no - no s1 5540
6040 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2020 confirmed - no - no s1 6040
6540 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2520 confirmed - no - no s1 6540
6605 reset
6605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2585 confirmed - no - no s1 6605
6605 reset_ended failed
7120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3100 confirmed - no - no s1 7120
# gate_killed
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note gate killed
2905 lease_lost
6405 stop plain s1
8405 stop_ended unconfirmed s1
# cable_pulled
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note cable pulled
2700 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no - no - 2700
3200 state TELEOP FOLLOW HOLDING arm_sdk - - m1 100 - - no - no - 3200
3700 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no - no - 3700
4100 event mode_lost m1 fault
4100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no - 4100
4600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no - 4600
5100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no - 5100
5600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no - 5600
6100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no - 6100
6600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no - 6600
6605 stop plain s1
6605 asked
6605 answered
6605 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed telemetry_lost no - no s1 6605
6605 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 6605
7120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 7120
7605 stop_ended unconfirmed s1
7620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 7620
8120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 8120
8620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 8620
9105 note cable back
9120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 9120
9620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost yes p1 no s1 9620
10120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost yes p1 no s1 10120
10605 stop naming s2
10605 asked
10605 answered
10605 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed telemetry_lost yes p1 no s2 10605
10605 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost yes - no s2 10605
10605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 10605
10605 stop_ended confirmed s2
11120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s2 11120
11605 reset
11605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 185 confirmed - no - yes s2 11605
11605 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 11605
11605 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 11605
11605 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 11605
11605 reset_ended ok
12120 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s2 12120
# remote_then_estop
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note remote damping
2960 state TELEOP FOLLOW RUNNING arm_sdk - - m1 20 - - no - no - 2960
3000 event mode_lost m1 fault
3000 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no - 3000
3500 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no - 3500
4000 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no - 4000
4105 stop plain s1
4105 asked
4105 answered
4105 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed fsm_left_allowlist:1 no - no s1 4105
4105 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4105
4620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 4620
5105 stop_ended unconfirmed s1
5120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 5120
5620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5620
6120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 6120
6620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 6620
7120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 7120
7605 note mode allowed again
7620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 7620
8120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 8120
8620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 8620
9120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 9120
9605 stop plain s2
9605 asked
9605 answered
9605 state ESTOPPED NONE FAULT arm_sdk - - - 85 unconfirmed fsm_left_allowlist:1 no - no s2 9605
10120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 10120
10605 stop_ended unconfirmed s2
10620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s2 10620
11120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 11120
11605 reset
11605 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed fsm_left_allowlist:1 no - no s2 11605
11605 asked
11605 answered
11605 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed fsm_left_allowlist:1 no - no s3 11605
12120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s3 12120
12605 reset_ended failed s3
12620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s3 12620
13120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s3 13120
# estop_then_remote
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
4105 note remote damping
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4120
4500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4500
5000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5000
5500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 5500
6000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 6000
6500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 6500
6605 stop plain s2
6605 asked
6605 answered
6605 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed fsm_left_allowlist:1 no - no s2 6605
7120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 7120
7605 stop_ended unconfirmed s2
7620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s2 7620
8120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 8120
8605 reset
8605 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed fsm_left_allowlist:1 no - no s2 8605
8605 asked
8605 answered
8605 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed fsm_left_allowlist:1 no - no s3 8605
9120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s3 9120
9605 reset_ended failed s3
9620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s3 9620
10120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s3 10120
# headset_lost
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note tracking lost
2620 state TELEOP NONE RUNNING arm_sdk - - m1 80 - - no - no - 2620
2720 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 2720
2800 event mode_lost m1 stream_lost
2800 state LEASED NONE HOLDING arm_sdk - - - 80 - - no - no - 2800
2800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2800
3300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no - no - 3300
3800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 3800
4105 note tracking back
4300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no - no - 4300
4800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 4800
5105 reset
5105 reset_ended ok
5300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no - no - 5300
5800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 5800
6105 enable
6105 state LEASED NONE HOLDING arm_sdk - m2 - 105 - - no - no - 6105
6105 state TELEOP NONE HOLDING arm_sdk - - m2 0 - - no - no - 6105
6105 enable_pending m2
6110 enable_confirmed m2
6120 state TELEOP APPROACH HOLDING arm_sdk - - m2 15 - - no - no - 6120
6140 state TELEOP APPROACH RUNNING arm_sdk - - m2 0 - - no - no - 6140
6640 state TELEOP APPROACH RUNNING arm_sdk - - m2 100 - - no - no - 6640
7140 state TELEOP APPROACH RUNNING arm_sdk - - m2 0 - - no - no - 7140
7460 state TELEOP FOLLOW RUNNING arm_sdk - - m2 120 - - no - no - 7460
# headset_stream_gone
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 note no frames
2720 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no - no - 2720
2720 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 2720
2800 event mode_lost m1 stream_lost
2800 state LEASED NONE HOLDING arm_sdk - - - 80 - - no - no - 2800
2800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2800
3300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no - no - 3300
3800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 3800
# handback_done_then_driver_killed
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2605
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no - no - 3105
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no - no - 3105
3105 note hand-back True
3620 state LEASED NONE HOLDING releasing h1:pending:- - - 100 - - no - no - 3620
3640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no - no - 3640
4140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no - no - 4140
4640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no - no - 4640
5105 note hand-back over
5105 note driver killed
5140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no - no - 5140
5640 state LEASED NONE HOLDING - h1:done:- - - 600 - - no - no - 5640
6140 state LEASED NONE HOLDING - h1:done:- - - 1100 - - no - no - 6140
6640 state LEASED NONE HOLDING - h1:done:- - - 1600 - - no - no - 6640
7105 stop plain s1
7105 asked
7105 state ESTOPPED NONE HOLDING - h1:done:- - - 2065 - - no - no s1 7105
7620 state ESTOPPED NONE HOLDING - h1:done:- - - 2580 - - no - no s1 7620
8105 stop_ended unconfirmed s1
8120 state ESTOPPED NONE HOLDING - h1:done:- - - 3080 - - no - no s1 8120
# handback_interrupted
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2605
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no - no - 3105
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no - no - 3105
3105 note hand-back True
3305 stop plain s1
3305 asked
3305 answered
3305 state ESTOPPED NONE HOLDING releasing h1:interrupted:vendor - - 200 - - no - no s1 3305
3305 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - yes s1 3305
3305 stop_ended confirmed s1
3820 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 100 confirmed - no - yes s1 3820
4320 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - yes s1 4320
4805 reset
4805 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 85 confirmed - no - yes s1 4805
4805 state ESTOPPED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s1 4805
4805 state IDLE NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s1 4805
4805 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s1 4805
4805 reset_ended ok
5320 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 100 confirmed - no - no s1 5320
5805 state LEASED NONE HOLDING arm_sdk h2:pending:- - - 185 confirmed - no - no s1 5805
5805 state LEASED NONE HOLDING releasing h2:pending:- - - 0 - - no - no s1 5805
5805 note hand-back True
6320 state LEASED NONE HOLDING releasing h2:pending:- - - 100 - - no - no s1 6320
6340 state LEASED NONE HOLDING - h2:done:- - - 0 - - no - no s1 6340
6840 state LEASED NONE HOLDING - h2:done:- - - 100 - - no - no s1 6840
# handback_then_remote
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2605
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no - no - 3105
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no - no - 3105
3105 note hand-back True
3305 note remote damping
3500 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no - 3500
4000 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no - no - 4000
4500 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no - 4500
4805 stop plain s1
4805 asked
4805 answered
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 105 unconfirmed fsm_left_allowlist:1 no - no s1 4805
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4805
5320 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5320
5805 stop_ended unconfirmed s1
5820 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 5820
6320 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 6320
6820 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 6820
# vr_stop_healthy
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 asked
2605 note VR stop
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes - 2605
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
4105 reset
4105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - yes s1 4105
4105 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s1 4105
4105 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s1 4105
4105 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s1 4105
4105 reset_ended ok
4620 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s1 4620
# enable_refused_by_driver
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 note idle
1300 state LEASED NONE HOLDING - - - - 80 - - no - no - 1300
1800 state LEASED NONE HOLDING - - - - 180 - - no - no - 1800
1800 enable
1800 state LEASED NONE HOLDING - - m1 - 180 - - no - no - 1800
1800 event enable_refused m1 fsm_not_allowed:1
1800 state LEASED NONE HOLDING - - - - 0 - - no - no - 1800
1800 enable_pending m1
2300 state LEASED NONE HOLDING - - - - 100 - - no - no - 2300
2800 state LEASED NONE HOLDING - - - - 0 - - no - no - 2800
2800 note enable never granted
3300 state LEASED NONE HOLDING - - - - 100 - - no - no - 3300
3600 note driver killed
3800 state LEASED NONE HOLDING - - - - 200 - - no - no - 3800
4300 state LEASED NONE HOLDING - - - - 700 - - no - no - 4300
4800 state LEASED NONE HOLDING - - - - 1200 - - no - no - 4800
5300 state LEASED NONE HOLDING - - - - 1700 - - no - no - 5300
# stopped_before_the_first_enable
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 stop plain s1
1100 asked
1100 answered
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no - no s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1100
1100 stop_ended confirmed s1
1600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 1600
2100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 2100
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 2600
2600 reset
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 2600
2600 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s1 2600
2600 state IDLE NONE HOLDING - - - - 0 - - no - no s1 2600
2600 state LEASED NONE HOLDING - - - - 0 - - no - no s1 2600
2600 reset_ended ok
3100 state LEASED NONE HOLDING - - - - 100 - - no - no s1 3100
3600 state LEASED NONE HOLDING - - - - 0 - - no - no s1 3600
3600 asked
3600 note VR stop
3600 answered
3600 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s1 3600
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 3600
3600 stop plain s2
3600 asked
3600 answered
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - no s2 3600
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 3600
3600 stop_ended confirmed s2
4100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 4100
4600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 4600
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 5100
5100 reset
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 5100
5100 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s2 5100
5100 state IDLE NONE HOLDING - - - - 0 - - no - no s2 5100
5100 state LEASED NONE HOLDING - - - - 0 - - no - no s2 5100
5100 reset_ended ok
5600 state LEASED NONE HOLDING - - - - 100 - - no - no s2 5600
# stopped_after_a_handback
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no - no - 2605
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no - no - 3105
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no - no - 3105
3105 note hand-back True
3620 state LEASED NONE HOLDING releasing h1:pending:- - - 100 - - no - no - 3620
3640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no - no - 3640
4140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no - no - 4140
4605 note hand-back over
4605 stop plain s1
4605 asked
4605 answered
4605 state ESTOPPED NONE HOLDING - h1:done:- - - 165 - - no - no s1 4605
4605 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - yes s1 4605
4605 stop_ended confirmed s1
5120 state ESTOPPED NONE ESTOPPED - h1:done:- - - 100 - - no - yes s1 5120
5620 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - yes s1 5620
6105 reset
6105 state ESTOPPED NONE ESTOPPED - h1:done:- - - 85 - - no - yes s1 6105
6105 state ESTOPPED NONE HOLDING - h1:done:- - - 0 - - no - no s1 6105
6105 state IDLE NONE HOLDING - h1:done:- - - 0 - - no - no s1 6105
6105 state LEASED NONE HOLDING - h1:done:- - - 0 - - no - no s1 6105
6105 reset_ended ok
6620 state LEASED NONE HOLDING - h1:done:- - - 100 - - no - no s1 6620
# stopped_after_a_refused_enable
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 note mode not allowed
1300 state LEASED NONE HOLDING - - - - 80 - - no - no - 1300
1800 state LEASED NONE HOLDING - - - - 180 - - no - no - 1800
1800 enable
1800 state LEASED NONE HOLDING - - m1 - 180 - - no - no - 1800
1800 event enable_refused m1 fsm_not_allowed:1
1800 state LEASED NONE HOLDING - - - - 0 - - no - no - 1800
1800 enable_pending m1
2300 state LEASED NONE HOLDING - - - - 100 - - no - no - 2300
2800 state LEASED NONE HOLDING - - - - 0 - - no - no - 2800
2800 note enable never granted
3300 state LEASED NONE HOLDING - - - - 100 - - no - no - 3300
3600 stop plain s1
3600 asked
3600 answered
3600 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s1 3600
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 3600
3600 stop_ended confirmed s1
4100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 4100
4600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 4600
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 5100
5100 reset
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 5100
5100 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s1 5100
5100 state IDLE NONE HOLDING - - - - 0 - - no - no s1 5100
5100 state LEASED NONE HOLDING - - - - 0 - - no - no s1 5100
5100 reset_ended ok
5600 state LEASED NONE HOLDING - - - - 100 - - no - no s1 5600
# driver_killed_while_latched_then_estop
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4120
4305 note driver killed
4455 stop plain s2
4455 asked
4455 state ESTOPPED NONE ESTOPPED arm_sdk - - - 235 confirmed - no - no s2 4455
4960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 740 confirmed - no - no s2 4960
5455 stop_ended unconfirmed s2
5460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1240 confirmed - no - no s2 5460
5960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1740 confirmed - no - no s2 5960
6460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2240 confirmed - no - no s2 6460
6960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2740 confirmed - no - no s2 6960
7460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3240 confirmed - no - no s2 7460
# gate_restarted_and_driver_killed_while_latched
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
4105 note gate restarted
4120 state IDLE NONE - - - - - - - - no - no - 4120
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 4220
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 4220
4720 state IDLE NONE ESTOPPED arm_sdk - - - 100 confirmed - no - no - 4720
5220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 5220
5305 note driver killed
5355 stop plain s2
5355 asked
5355 state ESTOPPED NONE ESTOPPED arm_sdk - - - 135 confirmed - no - no s2 5355
5860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 640 confirmed - no - no s2 5860
6355 stop_ended unconfirmed s2
6360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1140 confirmed - no - no s2 6360
6860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1640 confirmed - no - no s2 6860
7360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2140 confirmed - no - no s2 7360
7860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2640 confirmed - no - no s2 7860
8360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3140 confirmed - no - no s2 8360
# driver_killed_while_latched_before_the_first_enable
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 stop plain s1
1100 asked
1100 answered
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no - no s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1100
1100 stop_ended confirmed s1
1600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 1600
2100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 2100
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 2600
2800 note driver killed
2950 stop plain s2
2950 asked
2950 state ESTOPPED NONE ESTOPPED - - - - 250 - - no - no s2 2950
3460 state ESTOPPED NONE ESTOPPED - - - - 760 - - no - no s2 3460
3950 stop_ended unconfirmed s2
3960 state ESTOPPED NONE ESTOPPED - - - - 1260 - - no - no s2 3960
4460 state ESTOPPED NONE ESTOPPED - - - - 1760 - - no - no s2 4460
4960 state ESTOPPED NONE ESTOPPED - - - - 2260 - - no - no s2 4960
5460 state ESTOPPED NONE ESTOPPED - - - - 2760 - - no - no s2 5460
5960 state ESTOPPED NONE ESTOPPED - - - - 3260 - - no - no s2 5960
# stopped_again_by_others
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3620
3905 asked
3905 note VR stop
3905 answered
3905 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - no s1 3905
3905 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3905
4420 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4420
4920 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 4920
5105 note another client stops
5105 asked
5105 answered
5105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 185 confirmed - no - no theirs 5105
5105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes theirs 5105
5620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes theirs 5620
6120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes theirs 6120
6505 note driver killed
6620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 300 confirmed - no - yes theirs 6620
6635 asked
6635 note VR stop
6635 state ESTOPPED NONE ESTOPPED arm_sdk - - - 315 confirmed - no - no theirs 6635
7140 state ESTOPPED NONE ESTOPPED arm_sdk - - - 820 confirmed - no - no theirs 7140
7640 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1320 confirmed - no - no theirs 7640
8140 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1820 confirmed - no - no theirs 8140
8640 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2320 confirmed - no - no theirs 8640
# late_report_then_estop_driver_dead
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3620 note driver killed
3660 stop plain s2
3660 asked
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s2 3660
3920 note driver heard once more
4160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s2 4160
4660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 740 confirmed - no - no s2 4660
4660 stop_ended unconfirmed s2
5160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1240 confirmed - no - no s2 5160
5660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1740 confirmed - no - no s2 5660
6160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2240 confirmed - no - no s2 6160
6660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2740 confirmed - no - no s2 6660
7160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3240 confirmed - no - no s2 7160
# late_report_then_left_x_driver_dead
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3620 note driver killed
3660 asked
3660 note VR stop
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s1 3660
3920 note driver heard once more
4160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s1 4160
4660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 740 confirmed - no - no s1 4660
5160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1240 confirmed - no - no s1 5160
5660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1740 confirmed - no - no s1 5660
6160 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2240 confirmed - no - no s1 6160
# late_report_then_two_clicks_driver_dead
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3620 note driver killed
3660 stop plain s2
3660 asked
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s2 3660
3700 stop plain s3
3700 asked
3700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 280 confirmed - no - no s3 3700
3920 note driver heard once more
4200 state ESTOPPED NONE ESTOPPED arm_sdk - - - 280 confirmed - no - no s3 4200
4700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 780 confirmed - no - no s3 4700
5200 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1280 confirmed - no - no s3 5200
5660 stop_ended unconfirmed s3
5700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1780 confirmed - no - no s3 5700
6200 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2280 confirmed - no - no s3 6200
6700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2780 confirmed - no - no s3 6700
7200 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3280 confirmed - no - no s3 7200
7700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3780 confirmed - no - no s3 7700
# late_report_then_estop
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3660 stop plain s2
3660 asked
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s2 3660
3980 answered
3980 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 3980
3980 stop_ended confirmed s2
4480 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s2 4480
4980 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 4980
5480 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s2 5480
# late_report_then_left_x
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3660 asked
3660 note VR stop
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s1 3660
3980 answered
3980 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3980
4480 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4480
4980 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 4980
# late_report_then_two_clicks
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3660 stop plain s2
3660 asked
3660 state ESTOPPED NONE ESTOPPED arm_sdk - - - 240 confirmed - no - no s2 3660
3700 stop plain s3
3700 asked
3700 state ESTOPPED NONE ESTOPPED arm_sdk - - - 280 confirmed - no - no s3 3700
4020 answered
4020 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s3 4020
4020 stop_ended confirmed s3
4520 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s3 4520
5020 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s3 5020
5520 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s3 5520
# left_x_just_before_a_reset
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no - no - 1100
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no - no - 1100
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no - no - 1120
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 1140
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no - no - 1640
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no - no - 2140
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no - no - 2460
2605 note following
2605 stop plain s1
2605 asked
2605 answered
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 stop_ended confirmed s1
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3120
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 200 confirmed - no - yes s1 3620
3905 asked
3905 note VR stop
3905 state ESTOPPED NONE ESTOPPED arm_sdk - - - 485 confirmed - no - no s1 3905
4005 reset
4005 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - no s1 4005
4005 reset_ended failed
4225 answered
4225 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 4225
4740 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4740
5005 reset
5005 asked
5005 state ESTOPPED NONE ESTOPPED arm_sdk - - - 165 confirmed - no - no s2 5005
5325 answered
5325 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 5325
5645 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 5645
5645 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 5645
5645 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 5645
5645 reset_ended ok
6160 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s2 6160
";
