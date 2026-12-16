//! What a real robot gate (`GateCore`) and a real RNC/1 driver (`Rnc1G1Node`) sent in 20 scenarios,
//! recorded in one process on a simulated clock, with a simulated arm behind the driver.
//!
//! Each line is a time in ms and what happened then:
//! - `state`: a `robot.state` of the gate, with `gate_state`, `phase`, `robot_state`, `arm_mode`,
//!   `handback` (id:status:reason), `mode.pending`, `mode.granted`, `robot.status_age_ms`,
//!   `robot.freeze`, `robot.fault`, `robot.recoverable`, the recovery prompt's id,
//!   `robot.stop_confirmed`, `robot.stop_request` and the ms of `robot.sent`. `-` is null. Ids are
//!   shortened, and fields that Studio does not read are left out.
//! - `event`: a `robot.safety_event`, with its `mode_id` and reason.
//! - `note`: what happened to the robot.
//! - the others: what Studio asked for, and how it ended; a stop with its id, also the one that a
//!   failed Stand / Reset sent.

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
5105 state ESTOPPED NONE RUNNING arm_sdk - - - 2565 - - no - no s1 5105
5620 state ESTOPPED NONE RUNNING arm_sdk - - - 3080 - - no - no s1 5620
6105 stop_ended unconfirmed s1
6120 state ESTOPPED NONE RUNNING arm_sdk - - - 3580 - - no - no s1 6120
6620 state ESTOPPED NONE RUNNING arm_sdk - - - 4080 - - no - no s1 6620
7120 state ESTOPPED NONE RUNNING arm_sdk - - - 4580 - - no - no s1 7120
7605 reset
7605 state ESTOPPED NONE RUNNING arm_sdk - - - 5065 - - no - no s1 7605
7610 state ESTOPPED NONE RUNNING arm_sdk - - - 5065 - - no - no s2 7605
8120 state ESTOPPED NONE RUNNING arm_sdk - - - 5580 - - no - no s2 8120
8600 reset_ended failed s2
8620 state ESTOPPED NONE RUNNING arm_sdk - - - 6080 - - no - no s2 8620
9120 state ESTOPPED NONE RUNNING arm_sdk - - - 6580 - - no - no s2 9120
9620 state ESTOPPED NONE RUNNING arm_sdk - - - 7080 - - no - no s2 9620
10100 note driver restarted
10120 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s2 10120
10120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 10120
10120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 10120
10620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 10620
11120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 11120
11620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s2 11620
12100 stop plain s3
12100 state ESTOPPED NONE ESTOPPED - - - - 180 - - no - no s3 12100
12100 stop_ended confirmed s3
12120 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s3 12120
12620 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s3 12620
13100 reset
13100 state ESTOPPED NONE ESTOPPED - - - - 180 - - no - no s4 13100
13105 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s4 13105
13105 state IDLE NONE HOLDING - - - - 0 - - no - no s4 13105
13105 state LEASED NONE HOLDING - - - - 0 - - no - no s4 13105
13105 reset_ended ok
13620 state LEASED NONE HOLDING - - - - 100 - - no - no s4 13620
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
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
4105 note driver killed
4320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 300 confirmed - no - yes s1 4320
4820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 800 confirmed - no - yes s1 4820
5040 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1020 confirmed - no - no s1 5040
5540 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1520 confirmed - no - no s1 5540
6040 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2020 confirmed - no - no s1 6040
6540 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2520 confirmed - no - no s1 6540
6605 reset
6605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2585 confirmed - no - no s1 6605
6610 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2585 confirmed - no - no s2 6605
7120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3100 confirmed - no - no s2 7120
7600 reset_ended failed s2
7620 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3600 confirmed - no - no s2 7620
8120 state ESTOPPED NONE ESTOPPED arm_sdk - - - 4100 confirmed - no - no s2 8120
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
6605 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed telemetry_lost no - no s1 6605
6605 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 6605
7120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 7120
7585 stop_ended unconfirmed s1
7620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 7620
8120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 8120
8620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost no - no s1 8620
9085 note cable back
9120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost no - no s1 9120
9600 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost yes p1 no s1 9600
10100 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed telemetry_lost yes p1 no s1 10100
10585 stop naming s2
10585 state ESTOPPED NONE FAULT arm_sdk - - - 185 unconfirmed telemetry_lost yes p1 no s2 10585
10590 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed telemetry_lost yes - no s2 10585
10590 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 10590
10590 stop_ended confirmed s2
11100 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s2 11100
11590 reset
11590 state ESTOPPED NONE ESTOPPED arm_sdk - - - 190 confirmed - no - yes s2 11590
11590 state ESTOPPED NONE ESTOPPED arm_sdk - - - 190 confirmed - no - no s3 11590
11595 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 11595
11595 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 11595
11595 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 11595
11595 reset_ended ok
12100 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s3 12100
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
4105 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed fsm_left_allowlist:1 no - no s1 4105
4105 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4105
4620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 4620
5075 stop_ended unconfirmed s1
5120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 5120
5620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5620
6120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 6120
6620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 6620
7120 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 7120
7575 note mode allowed again
7620 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 7620
8000 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 yes p1 no s1 8000
8500 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 yes p1 no s1 8500
9000 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 yes p1 no s1 9000
9500 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 yes p1 no s1 9500
9575 stop naming s2
9575 state ESTOPPED NONE FAULT arm_sdk - - - 175 unconfirmed fsm_left_allowlist:1 yes p1 no s2 9575
9580 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 yes - no s2 9575
9580 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 9580
9580 stop_ended confirmed s2
10080 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s2 10080
10580 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 10580
10580 reset
10580 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s2 10580
10580 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s3 10580
10585 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 10585
10585 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 10585
10585 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s3 10585
10585 reset_ended ok
11100 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s3 11100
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
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
4105 note remote damping
4320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4320
4500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4500
5000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5000
5500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 5500
6000 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 6000
6500 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 6500
6605 stop plain s2
6605 state ESTOPPED NONE FAULT arm_sdk - - - 105 unconfirmed fsm_left_allowlist:1 no - no s2 6605
7120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 7120
7580 stop_ended unconfirmed s2
7620 state ESTOPPED NONE FAULT arm_sdk - - - 0 unconfirmed fsm_left_allowlist:1 no - no s2 7620
8120 state ESTOPPED NONE FAULT arm_sdk - - - 100 unconfirmed fsm_left_allowlist:1 no - no s2 8120
8580 reset
8580 state ESTOPPED NONE FAULT arm_sdk - - - 160 unconfirmed fsm_left_allowlist:1 no - no s2 8580
8585 state ESTOPPED NONE FAULT arm_sdk - - - 160 unconfirmed fsm_left_allowlist:1 no - no s3 8580
9080 state ESTOPPED NONE FAULT arm_sdk - - - 80 unconfirmed fsm_left_allowlist:1 no - no s3 9080
9550 reset_ended failed s3
9580 state ESTOPPED NONE FAULT arm_sdk - - - 180 unconfirmed fsm_left_allowlist:1 no - no s3 9580
10080 state ESTOPPED NONE FAULT arm_sdk - - - 80 unconfirmed fsm_left_allowlist:1 no - no s3 10080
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
7105 state ESTOPPED NONE HOLDING - h1:done:- - - 2065 - - no - no s1 7105
7620 state ESTOPPED NONE HOLDING - h1:done:- - - 2580 - - no - no s1 7620
8100 stop_ended unconfirmed s1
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
3305 state ESTOPPED NONE HOLDING releasing h1:interrupted:vendor - - 200 - - no - no s1 3305
3305 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - yes s1 3305
3305 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s1 3305
3305 stop_ended confirmed s1
3520 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - yes s1 3520
4020 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 100 confirmed - no - yes s1 4020
4520 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 0 confirmed - no - yes s1 4520
4805 reset
4805 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 85 confirmed - no - yes s1 4805
4805 state ESTOPPED NONE ESTOPPED arm_sdk h1:interrupted:vendor - - 85 confirmed - no - no s2 4805
4810 state ESTOPPED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s2 4810
4810 state IDLE NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s2 4810
4810 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 0 confirmed - no - no s2 4810
4810 reset_ended ok
5320 state LEASED NONE HOLDING arm_sdk h1:interrupted:vendor - - 100 confirmed - no - no s2 5320
5810 state LEASED NONE HOLDING arm_sdk h2:pending:- - - 190 confirmed - no - no s2 5810
5810 state LEASED NONE HOLDING releasing h2:pending:- - - 0 - - no - no s2 5810
5810 note hand-back True
6320 state LEASED NONE HOLDING releasing h2:pending:- - - 100 - - no - no s2 6320
6340 state LEASED NONE HOLDING - h2:done:- - - 0 - - no - no s2 6340
6840 state LEASED NONE HOLDING - h2:done:- - - 100 - - no - no s2 6840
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
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 105 unconfirmed fsm_left_allowlist:1 no - no s1 4805
4805 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 0 unconfirmed fsm_left_allowlist:1 no - no s1 4805
5320 state ESTOPPED NONE FAULT arm_sdk h1:interrupted:interrupted:fault - - 100 unconfirmed fsm_left_allowlist:1 no - no s1 5320
5770 stop_ended unconfirmed s1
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
2605 note VR stop
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no - 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes - 2605
2605 stop plain s1
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
4105 reset
4105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - yes s1 4105
4105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - no s2 4105
4110 state ESTOPPED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 4110
4110 state IDLE NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 4110
4110 state LEASED NONE HOLDING arm_sdk - - - 0 confirmed - no - no s2 4110
4110 reset_ended ok
4620 state LEASED NONE HOLDING arm_sdk - - - 100 confirmed - no - no s2 4620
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
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no - no s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - no s1 1100
1100 stop_ended confirmed s1
1300 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1300
1800 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 1800
2300 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 2300
2600 reset
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 2600
2600 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - no s2 2600
2605 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s2 2605
2605 state IDLE NONE HOLDING - - - - 0 - - no - no s2 2605
2605 state LEASED NONE HOLDING - - - - 0 - - no - no s2 2605
2605 reset_ended ok
3120 state LEASED NONE HOLDING - - - - 100 - - no - no s2 3120
3605 note VR stop
3605 state ESTOPPED NONE HOLDING - - - - 185 - - no - no s2 3605
3605 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s2 3605
3605 stop plain s3
3605 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - no s3 3605
3605 stop_ended confirmed s3
3820 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s3 3820
4320 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s3 4320
4820 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s3 4820
5105 reset
5105 state ESTOPPED NONE ESTOPPED - - - - 85 - - no - yes s3 5105
5105 state ESTOPPED NONE ESTOPPED - - - - 85 - - no - no s4 5105
5110 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s4 5110
5110 state IDLE NONE HOLDING - - - - 0 - - no - no s4 5110
5110 state LEASED NONE HOLDING - - - - 0 - - no - no s4 5110
5110 reset_ended ok
5620 state LEASED NONE HOLDING - - - - 100 - - no - no s4 5620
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
4605 state ESTOPPED NONE HOLDING - h1:done:- - - 165 - - no - no s1 4605
4605 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - yes s1 4605
4605 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - no s1 4605
4605 stop_ended confirmed s1
4820 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - yes s1 4820
5320 state ESTOPPED NONE ESTOPPED - h1:done:- - - 100 - - no - yes s1 5320
5820 state ESTOPPED NONE ESTOPPED - h1:done:- - - 0 - - no - yes s1 5820
6105 reset
6105 state ESTOPPED NONE ESTOPPED - h1:done:- - - 85 - - no - yes s1 6105
6105 state ESTOPPED NONE ESTOPPED - h1:done:- - - 85 - - no - no s2 6105
6110 state ESTOPPED NONE HOLDING - h1:done:- - - 0 - - no - no s2 6110
6110 state IDLE NONE HOLDING - h1:done:- - - 0 - - no - no s2 6110
6110 state LEASED NONE HOLDING - h1:done:- - - 0 - - no - no s2 6110
6110 reset_ended ok
6620 state LEASED NONE HOLDING - h1:done:- - - 100 - - no - no s2 6620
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
3600 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s1 3600
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 3600
3600 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - no s1 3600
3600 stop_ended confirmed s1
3800 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 3800
4300 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 4300
4800 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 4800
5100 reset
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 5100
5100 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - no s2 5100
5105 state ESTOPPED NONE HOLDING - - - - 0 - - no - no s2 5105
5105 state IDLE NONE HOLDING - - - - 0 - - no - no s2 5105
5105 state LEASED NONE HOLDING - - - - 0 - - no - no s2 5105
5105 reset_ended ok
5620 state LEASED NONE HOLDING - - - - 100 - - no - no s2 5620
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
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
4320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4320
4405 note driver killed
4555 stop plain s2
4555 state ESTOPPED NONE ESTOPPED arm_sdk - - - 335 confirmed - no - no s2 4555
4555 stop_ended confirmed s2
5060 state ESTOPPED NONE ESTOPPED arm_sdk - - - 840 confirmed - no - no s2 5060
5560 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1340 confirmed - no - no s2 5560
6060 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1840 confirmed - no - no s2 6060
6560 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2340 confirmed - no - no s2 6560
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
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
4105 note gate restarted
4120 state IDLE NONE - - - - - - - - no - no - 4120
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 4220
4220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 4220
4720 state IDLE NONE ESTOPPED arm_sdk - - - 100 confirmed - no - no - 4720
5220 state IDLE NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no - 5220
5405 note driver killed
5455 stop plain s2
5455 state ESTOPPED NONE ESTOPPED arm_sdk - - - 235 confirmed - no - no s2 5455
5960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 740 confirmed - no - no s2 5960
6455 stop_ended unconfirmed s2
6460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1240 confirmed - no - no s2 6460
6960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1740 confirmed - no - no s2 6960
7460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2240 confirmed - no - no s2 7460
7960 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2740 confirmed - no - no s2 7960
8460 state ESTOPPED NONE ESTOPPED arm_sdk - - - 3240 confirmed - no - no s2 8460
# driver_killed_while_latched_before_the_first_enable
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
20 state IDLE NONE HOLDING - - - - 0 - - no - no - 20
520 state IDLE NONE HOLDING - - - - 100 - - no - no - 520
800 state LEASED NONE HOLDING - - - - 180 - - no - no - 800
1100 stop plain s1
1100 state ESTOPPED NONE HOLDING - - - - 80 - - no - no s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1100
1100 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - no s1 1100
1100 stop_ended confirmed s1
1300 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 1300
1800 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 1800
2300 state ESTOPPED NONE ESTOPPED - - - - 0 - - no - yes s1 2300
2800 state ESTOPPED NONE ESTOPPED - - - - 100 - - no - yes s1 2800
2900 note driver killed
3050 stop plain s2
3050 state ESTOPPED NONE ESTOPPED - - - - 150 - - no - no s2 3050
3050 stop_ended confirmed s2
3560 state ESTOPPED NONE ESTOPPED - - - - 660 - - no - no s2 3560
4060 state ESTOPPED NONE ESTOPPED - - - - 1160 - - no - no s2 4060
4560 state ESTOPPED NONE ESTOPPED - - - - 1660 - - no - no s2 4560
5060 state ESTOPPED NONE ESTOPPED - - - - 2160 - - no - no s2 5060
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
2605 state ESTOPPED NONE RUNNING arm_sdk - - - 65 - - no - no s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2605
2605 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - no s1 2605
2605 stop_ended confirmed s1
2820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 2820
3320 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 3320
3820 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 3820
3905 note VR stop
3905 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - no s1 3905
4020 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 4020
4520 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes s1 4520
5020 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes s1 5020
5105 note another client stops
5105 state ESTOPPED NONE ESTOPPED arm_sdk - - - 85 confirmed - no - no theirs 5105
5220 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes theirs 5220
5720 state ESTOPPED NONE ESTOPPED arm_sdk - - - 100 confirmed - no - yes theirs 5720
6220 state ESTOPPED NONE ESTOPPED arm_sdk - - - 0 confirmed - no - yes theirs 6220
6505 note driver killed
6635 note VR stop
6635 state ESTOPPED NONE ESTOPPED arm_sdk - - - 215 confirmed - no - no theirs 6635
7140 state ESTOPPED NONE ESTOPPED arm_sdk - - - 720 confirmed - no - no theirs 7140
7640 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1220 confirmed - no - no theirs 7640
8140 state ESTOPPED NONE ESTOPPED arm_sdk - - - 1720 confirmed - no - no theirs 8140
8640 state ESTOPPED NONE ESTOPPED arm_sdk - - - 2220 confirmed - no - no theirs 8640
";
