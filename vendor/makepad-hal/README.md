# makepad-hal, vendored

Makepad's platform layer: windows, input, GPU. A copy of `platform/hal` from
[OctoSense-org/makepad](https://github.com/OctoSense-org/makepad) at
`44d8220f12acfa46157019267e119e0866dd6b05`, the revision that all of Studio's
Makepad crates are pinned to. Studio uses it through `[patch]` in the root
`Cargo.toml`. Licence: `LICENSE`, from the root of that repository.

## What we changed, and why

A finger on E-Stop must stop the robot, and a touch that the system takes away
must not confirm a recovery. Upstream fails both on Linux.

- **Wayland, landings and lifts** (`src/backend/linux/wayland/input.rs`). Touch
  events wait for the compositor's `frame`, one per finger, and a later event
  replaced the waiting one. A finger that landed on a button and slid off within
  one frame was reported only as a move elsewhere. Now a frame is reported as
  several updates if it has to be, so that no landing or lift is replaced.
- **Cancelled touches** (the same file, `src/backend/linux/x11.rs` and
  `x11/touch.rs`). `wl_touch.cancel`, a touchscreen that goes away, and an X11
  window that loses the focus or closes were reported as lifts. Now they use the
  HAL's `touch_cancel` event. On Wayland, a lift in the frame of the cancel counts
  as cancelled, because the system may have taken the gesture before it.
- **Wayland, mouse buttons** (`wayland/input.rs`). Without window decorations
  from the compositor, as on GNOME, the app is asked about every press, and
  later buttons wait for its answer. They were then reported where the pointer
  had gone in the meantime, or not at all once it had left the window. Now each
  keeps its own place. The move that follows them goes to the window that the
  pointer is on.

The tests are in `wayland/input/tests.rs` and `x11/touch/tests.rs`. For them,
`Touch::contact` is split off `Touch::event`, and `x11/selection.rs` has a
test-only constructor.

Makepad's JIT runner (`tools/run_jit.sh`) has its own `makepad-hal`, without these
fixes.

Remove this copy and its `[patch]` entry once Studio is pinned to a Makepad
revision that has these fixes.

## Other differences to upstream

`Cargo.toml`: every path dependency is the same crate as a git dependency on
that revision, so no Makepad crate is built twice. The crate is a workspace of
its own.

Left out, because neither the build nor the remaining tests need it:
`examples/`, `scripts/`, `ci.toml`, and the tests that read files from elsewhere
in Makepad's repository (`tests/font.rs`, `tests/font_metal.rs` and the test
target `linux_atspi`).

## Tests

    cd vendor/makepad-hal && cargo test --locked --lib

CI runs this too; Studio's own workspace tests leave it out. The tests in
`tests/` with `gl` or `vulkan` in their name need a GPU driver. `Cargo.lock`
serves these tests only.

## Moving Studio to another Makepad revision

`rev` is written in `Cargo.toml` here too. Copy the crate again from the new
revision and apply the changes above, unless it has them. This shows them all,
given a checkout of Makepad at the current revision:

    diff -r <makepad>/platform/hal vendor/makepad-hal

Cargo keeps such a checkout in `~/.cargo/git/checkouts/makepad-*/44d8220`.
