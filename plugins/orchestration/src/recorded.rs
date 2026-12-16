//! What a real robot gate (`GateCore`) and a real RNC/1 driver (`Rnc1G1Node`) sent in 19 scenarios,
//! recorded in one process on a simulated clock, with a simulated arm behind the driver.
//!
//! Each line is a time in ms and what happened then:
//! - `state`: a `robot.state` of the gate, with `gate_state`, `phase`, `robot_state`, `arm_mode`,
//!   `handback` (id:status:reason), `mode.pending`, `mode.granted`, `robot.status_age_ms`,
//!   `robot.freeze`, `robot.fault`, `robot.recoverable` and the recovery prompt's id. `-` is null.
//!   Ids are shortened, and fields that Studio does not read are left out.
//! - `event`: a `robot.safety_event`, with its `mode_id` and reason.
//! - `note`: what happened to the robot.
//! - the others: what Studio asked for, and how it ended.

pub const RECORDED: &str = "\
# driver_killed_following
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note driver killed
2960 state TELEOP FOLLOW RUNNING arm_sdk - - m1 420 - - no -
3460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 920 - - no -
3560 state TELEOP NONE RUNNING arm_sdk - - m1 1020 - - no -
3560 event mode_lost m1 robot_status_stale
3560 state LEASED NONE RUNNING arm_sdk - - - 1020 - - no -
4060 state LEASED NONE RUNNING arm_sdk - - - 1520 - - no -
4560 state LEASED NONE RUNNING arm_sdk - - - 2020 - - no -
5060 state LEASED NONE RUNNING arm_sdk - - - 2520 - - no -
5105 stop plain
5105 state ESTOPPED NONE RUNNING arm_sdk - - - 2565 - - no -
5620 state ESTOPPED NONE RUNNING arm_sdk - - - 3080 - - no -
6095 stop_ended unconfirmed
6120 state ESTOPPED NONE RUNNING arm_sdk - - - 3580 - - no -
6620 state ESTOPPED NONE RUNNING arm_sdk - - - 4080 - - no -
7120 state ESTOPPED NONE RUNNING arm_sdk - - - 4580 - - no -
7595 reset
7595 state ESTOPPED NONE RUNNING arm_sdk - - - 5055 - - no -
8100 state ESTOPPED NONE RUNNING arm_sdk - - - 5560 - - no -
8585 reset_ended failed
8600 state ESTOPPED NONE RUNNING arm_sdk - - - 6060 - - no -
9100 state ESTOPPED NONE RUNNING arm_sdk - - - 6560 - - no -
9600 state ESTOPPED NONE RUNNING arm_sdk - - - 7060 - - no -
10085 note driver restarted
10100 state ESTOPPED NONE HOLDING - - - - 0 - - no -
10100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
10100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
10600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
11100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
11600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
12085 stop plain
12085 stop_ended confirmed
12100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
12600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
13085 reset
13090 state ESTOPPED NONE HOLDING - - - - 0 - - no -
13090 state IDLE NONE HOLDING - - - - 0 - - no -
13090 state LEASED NONE HOLDING - - - - 0 - - no -
13090 reset_ended ok
13600 state LEASED NONE HOLDING - - - - 100 - - no -
# driver_killed_after_confirmed_stop
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 stop plain
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
2605 stop_ended confirmed
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4105 note driver killed
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
4620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 600 confirmed - no -
5120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1100 confirmed - no -
5620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1600 confirmed - no -
6120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2100 confirmed - no -
6605 reset
6605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2585 confirmed - no -
7120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3100 confirmed - no -
7600 reset_ended failed
7620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3600 confirmed - no -
8120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 4100 confirmed - no -
# gate_killed
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note gate killed
2905 lease_lost
6405 stop plain
8405 stop_ended unconfirmed
# cable_pulled
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note cable pulled
2700 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no -
3200 state TELEOP FOLLOW HOLDING arm_sdk - - m1 100 - - no -
3700 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no -
4100 event mode_lost m1 fault
4100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
4600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
5100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
5600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
6100 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
6600 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
6605 stop plain
6605 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed telemetry_lost no -
6605 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
7120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
7585 stop_ended unconfirmed
7620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
8120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
8620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no -
9085 note cable back
9120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no -
9600 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost yes p1
10100 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost yes p1
10585 stop naming
10590 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed telemetry_lost yes -
10590 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
10590 stop_ended confirmed
11100 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
11590 reset
11590 state ESTOPPED NONE ESTOPPED arm_sdk - - - 190 confirmed - no -
11595 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no -
11595 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no -
11595 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no -
11595 reset_ended ok
12100 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no -
# remote_then_estop
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note remote damping
2960 state TELEOP FOLLOW RUNNING arm_sdk - - m1 20 - - no -
3000 event mode_lost m1 fault
3000 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
3500 state LEASED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
4000 state LEASED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
4105 stop plain
4105 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed fsm_left_allowlist:1 no -
4105 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
4620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
5065 stop_ended unconfirmed
5120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
5620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
6120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
6620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
7120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
7565 note mode allowed again
7620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
8000 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 yes p1
8500 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 yes p1
9000 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 yes p1
9500 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 yes p1
9565 stop naming
9570 state ESTOPPED NONE FAULT arm_sdk - - - 165 unconfirmed fsm_left_allowlist:1 yes -
9570 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
9570 stop_ended confirmed
10080 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
10570 reset
10570 state ESTOPPED NONE ESTOPPED arm_sdk - - - 190 confirmed - no -
10575 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no -
10575 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no -
10575 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no -
10575 reset_ended ok
11080 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no -
# estop_then_remote
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 stop plain
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
2605 stop_ended confirmed
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4105 note remote damping
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
4500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
5000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
5500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
6000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
6500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
6605 stop plain
7000 state ESTOPPED NONE FAULT arm_sdk - - - 180 unconfirmed fsm_left_allowlist:1 no -
7500 state ESTOPPED NONE FAULT arm_sdk - - - 80 unconfirmed fsm_left_allowlist:1 no -
7570 stop_ended unconfirmed
8000 state ESTOPPED NONE FAULT arm_sdk - - - 180 unconfirmed fsm_left_allowlist:1 no -
8500 state ESTOPPED NONE FAULT arm_sdk - - - 80 unconfirmed fsm_left_allowlist:1 no -
8570 reset
8570 state ESTOPPED NONE FAULT arm_sdk - - - 150 unconfirmed fsm_left_allowlist:1 no -
9080 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
9525 reset_ended failed
9580 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no -
10080 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no -
# headset_lost
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note tracking lost
2620 state TELEOP NONE RUNNING arm_sdk - - m1 80 - - no -
2720 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
2800 event mode_lost m1 stream_lost
2800 state LEASED NONE HOLDING arm_sdk - - - 80 - - no -
2800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
3300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no -
3800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
4105 note tracking back
4300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no -
4800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
5105 reset
5105 reset_ended ok
5300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no -
5800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
6105 enable
6105 state LEASED NONE HOLDING arm_sdk - m2 - 105 - - no -
6105 state TELEOP NONE HOLDING arm_sdk - - m2 0 - - no -
6105 enable_pending m2
6110 enable_confirmed m2
6120 state TELEOP APPROACH HOLDING arm_sdk - - m2 15 - - no -
6140 state TELEOP APPROACH RUNNING arm_sdk - - m2 0 - - no -
6640 state TELEOP APPROACH RUNNING arm_sdk - - m2 100 - - no -
7140 state TELEOP APPROACH RUNNING arm_sdk - - m2 0 - - no -
7460 state TELEOP FOLLOW RUNNING arm_sdk - - m2 120 - - no -
# headset_stream_gone
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note no frames
2720 state TELEOP FOLLOW HOLDING arm_sdk - - m1 0 - - no -
2720 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
2800 event mode_lost m1 stream_lost
2800 state LEASED NONE HOLDING arm_sdk - - - 80 - - no -
2800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
3300 state LEASED NONE HOLDING arm_sdk - - - 100 - - no -
3800 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
# handback_done_then_driver_killed
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no -
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no -
3105 note hand-back True
3620 state LEASED NONE HOLDING releasing h1:pending:- - - 100 - - no -
3640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no -
4140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no -
4640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no -
5105 note hand-back over
5105 note driver killed
5140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no -
5640 state LEASED NONE HOLDING - h1:done:- - - 600 - - no -
6140 state LEASED NONE HOLDING - h1:done:- - - 1100 - - no -
6640 state LEASED NONE HOLDING - h1:done:- - - 1600 - - no -
7105 stop plain
7105 state ESTOPPED NONE HOLDING - h1:done:- - - 2065 - - no -
7620 state ESTOPPED NONE HOLDING - h1:done:- - - 2580 - - no -
8095 stop_ended unconfirmed
8120 state ESTOPPED NONE HOLDING - h1:done:- - - 3080 - - no -
# handback_interrupted
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no -
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no -
3105 note hand-back True
3305 stop plain
3305 state ESTOPPED NONE HOLDING releasing h1:interrupted:vendor - - 200 - - no -
3305 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no -
3305 stop_ended confirmed
3820 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 100 confirmed - no -
4320 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no -
4805 reset
4805 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 85 confirmed - no -
4810 state ESTOPPED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no -
4810 state IDLE NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no -
4810 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no -
4810 reset_ended ok
5320 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 100 confirmed - no -
5810 state LEASED NONE HOLDING arm_sdk h2:pending:- - - 190 confirmed - no -
5810 state LEASED NONE HOLDING releasing h2:pending:- - - 0 - - no -
5810 note hand-back True
6320 state LEASED NONE HOLDING releasing h2:pending:- - - 100 - - no -
6340 state LEASED NONE HOLDING - h2:done:- - - 0 - - no -
6840 state LEASED NONE HOLDING - h2:done:- - - 100 - - no -
# handback_then_remote
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no -
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no -
3105 note hand-back True
3305 note remote damping
3500 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no -
4000 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no -
4500 state LEASED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no -
4805 stop plain
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 105 unconfirmed fsm_left_allowlist:1 no -
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no -
5320 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no -
5765 stop_ended unconfirmed
5820 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no -
6320 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no -
6820 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no -
# vr_stop_healthy
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 note VR stop
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
2605 stop plain
2605 stop_ended confirmed
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4105 reset
4105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no -
4110 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no -
4110 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no -
4110 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no -
4110 reset_ended ok
4620 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no -
# enable_refused_by_driver
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 note idle
1300 state LEASED NONE HOLDING - - - - 80 - - no -
1800 state LEASED NONE HOLDING - - - - 180 - - no -
1800 enable
1800 state LEASED NONE HOLDING - - m1 - 180 - - no -
1800 event enable_refused m1 fsm_not_allowed:1
1800 state LEASED NONE HOLDING - - - - 0 - - no -
1800 enable_pending m1
2300 state LEASED NONE HOLDING - - - - 100 - - no -
2800 state LEASED NONE HOLDING - - - - 0 - - no -
2800 note enable never granted
3300 state LEASED NONE HOLDING - - - - 100 - - no -
3600 note driver killed
3800 state LEASED NONE HOLDING - - - - 200 - - no -
4300 state LEASED NONE HOLDING - - - - 700 - - no -
4800 state LEASED NONE HOLDING - - - - 1200 - - no -
5300 state LEASED NONE HOLDING - - - - 1700 - - no -
# stopped_before_the_first_enable
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 stop plain
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no -
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
1100 stop_ended confirmed
1600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
2100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
2600 reset
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
2605 state ESTOPPED NONE HOLDING - - - - 0 - - no -
2605 state IDLE NONE HOLDING - - - - 0 - - no -
2605 state LEASED NONE HOLDING - - - - 0 - - no -
2605 reset_ended ok
3120 state LEASED NONE HOLDING - - - - 100 - - no -
3605 note VR stop
3605 state ESTOPPED NONE HOLDING - - - - 185 - - no -
3605 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
3605 stop plain
3605 stop_ended confirmed
4120 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
4620 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
5105 reset
5105 state ESTOPPED NONE ESTOPPED - - - - 85 - - no -
5110 state ESTOPPED NONE HOLDING - - - - 0 - - no -
5110 state IDLE NONE HOLDING - - - - 0 - - no -
5110 state LEASED NONE HOLDING - - - - 0 - - no -
5110 reset_ended ok
5620 state LEASED NONE HOLDING - - - - 100 - - no -
# stopped_after_a_handback
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 reset
2605 state LEASED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state LEASED NONE HOLDING arm_sdk - - - 0 - - no -
2605 reset_ended ok
3105 state LEASED NONE HOLDING arm_sdk h1:pending:- - - 85 - - no -
3105 state LEASED NONE HOLDING releasing h1:pending:- - - 0 - - no -
3105 note hand-back True
3620 state LEASED NONE HOLDING releasing h1:pending:- - - 100 - - no -
3640 state LEASED NONE HOLDING - h1:done:- - - 0 - - no -
4140 state LEASED NONE HOLDING - h1:done:- - - 100 - - no -
4605 note hand-back over
4605 stop plain
4605 state ESTOPPED NONE HOLDING - h1:done:- - - 165 - - no -
4605 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no -
4605 stop_ended confirmed
5120 state ESTOPPED NONE ESTOPPED - h1:done:- - - 100 - - no -
5620 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no -
6105 reset
6105 state ESTOPPED NONE ESTOPPED - h1:done:- - - 85 - - no -
6110 state ESTOPPED NONE HOLDING - h1:done:- - - 0 - - no -
6110 state IDLE NONE HOLDING - h1:done:- - - 0 - - no -
6110 state LEASED NONE HOLDING - h1:done:- - - 0 - - no -
6110 reset_ended ok
6620 state LEASED NONE HOLDING - h1:done:- - - 100 - - no -
# stopped_after_a_refused_enable
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 note mode not allowed
1300 state LEASED NONE HOLDING - - - - 80 - - no -
1800 state LEASED NONE HOLDING - - - - 180 - - no -
1800 enable
1800 state LEASED NONE HOLDING - - m1 - 180 - - no -
1800 event enable_refused m1 fsm_not_allowed:1
1800 state LEASED NONE HOLDING - - - - 0 - - no -
1800 enable_pending m1
2300 state LEASED NONE HOLDING - - - - 100 - - no -
2800 state LEASED NONE HOLDING - - - - 0 - - no -
2800 note enable never granted
3300 state LEASED NONE HOLDING - - - - 100 - - no -
3600 stop plain
3600 state ESTOPPED NONE HOLDING - - - - 0 - - no -
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
3600 stop_ended confirmed
4100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
4600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
5100 reset
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
5105 state ESTOPPED NONE HOLDING - - - - 0 - - no -
5105 state IDLE NONE HOLDING - - - - 0 - - no -
5105 state LEASED NONE HOLDING - - - - 0 - - no -
5105 reset_ended ok
5620 state LEASED NONE HOLDING - - - - 100 - - no -
# driver_killed_while_latched_then_estop
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 stop plain
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
2605 stop_ended confirmed
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
4305 note driver killed
4455 stop plain
4455 stop_ended confirmed
4620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 400 confirmed - no -
5120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 900 confirmed - no -
5620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1400 confirmed - no -
6120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1900 confirmed - no -
6620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2400 confirmed - no -
# gate_restarted_and_driver_killed_while_latched
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 enable
1100 state LEASED NONE HOLDING - - m1 - 80 - - no -
1100 state TELEOP NONE HOLDING arm_sdk - - m1 0 - - no -
1100 enable_pending m1
1105 enable_confirmed m1
1120 state TELEOP APPROACH HOLDING arm_sdk - - m1 20 - - no -
1140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
1640 state TELEOP APPROACH RUNNING arm_sdk - - m1 100 - - no -
2140 state TELEOP APPROACH RUNNING arm_sdk - - m1 0 - - no -
2460 state TELEOP FOLLOW RUNNING arm_sdk - - m1 120 - - no -
2605 note following
2605 stop plain
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no -
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
2605 stop_ended confirmed
3120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
3620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4105 note gate restarted
4120 state IDLE NONE - - - - - - - - no -
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
4720 state IDLE NONE ESTOPPED arm_sdk - - - 100 confirmed - no -
5220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no -
5305 note driver killed
5355 stop plain
5355 state ESTOPPED NONE ESTOPPED arm_sdk - - - 135 confirmed - no -
5860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 640 confirmed - no -
6355 stop_ended unconfirmed
6360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1140 confirmed - no -
6860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1640 confirmed - no -
7360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2140 confirmed - no -
7860 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2640 confirmed - no -
8360 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3140 confirmed - no -
# driver_killed_while_latched_before_the_first_enable
20 state IDLE NONE HOLDING - - - - 0 - - no -
20 state IDLE NONE HOLDING - - - - 0 - - no -
520 state IDLE NONE HOLDING - - - - 100 - - no -
800 state LEASED NONE HOLDING - - - - 180 - - no -
1100 stop plain
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no -
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
1100 stop_ended confirmed
1600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
2100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no -
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no -
2800 note driver killed
2950 stop plain
2950 stop_ended confirmed
3100 state ESTOPPED NONE ESTOPPED - - - - 400 - - no -
3600 state ESTOPPED NONE ESTOPPED - - - - 900 - - no -
4100 state ESTOPPED NONE ESTOPPED - - - - 1400 - - no -
4600 state ESTOPPED NONE ESTOPPED - - - - 1900 - - no -
5100 state ESTOPPED NONE ESTOPPED - - - - 2400 - - no -
";
