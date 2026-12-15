# SO-101 follower model

The URDF and its 13 STL files come from the LeRobot robot-urdfs dataset at revision
[1b184a0e9ea822b8f8bfd1382f3ae0b28e1bfad3](https://huggingface.co/datasets/lerobot/robot-urdfs/tree/1b184a0e9ea822b8f8bfd1382f3ae0b28e1bfad3/so101).
The assets originate with [TheRobotStudio's SO-ARM100 project](https://github.com/TheRobotStudio/SO-ARM100/tree/main/Simulation/SO101)
and are distributed under the accompanying Apache 2.0 license. Keep the STL files
under `assets/` so the relative URDF references resolve.

Trailing whitespace on one URDF line was removed locally.

## Jaw collision meshes

The Nexus session turns every collision mesh into one convex hull. The fixed jaw is part of
`wrist_roll_follower_so101_v1.stl`, whose hull joins the jaw to the wrist and fills the
space between the jaws with a wedge (the inner face slopes about 0.4 m/m from the
fingertip instead of standing flat at the gripper frame's x = 0); in simulation a closing
gripper pushed a cube out past the fingertips instead of holding it. The `gripper_link`
and `moving_jaw_so101_v1_link` collisions therefore use the meshes under `collision/`:
the fixed jaw and the wrist body as two hulls, and the moving jaw as three overlapping
slabs along its length. They are the convex hulls of the original STL vertices, written
by `tools/split_so101_jaw_colliders.py` (it also rewrites the two links' collision
elements; running it again gives the same files). The visual meshes are unchanged.
