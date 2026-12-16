# makepad-hal, vendored

Makepad's platform layer: windows, input, GPU. A copy of `platform/hal` from
[OctoSense-org/makepad](https://github.com/OctoSense-org/makepad) at
`44d8220f12acfa46157019267e119e0866dd6b05`, the revision that all of Studio's
Makepad crates are pinned to. Studio uses it through `[patch]` in the root
`Cargo.toml`. Licence: `LICENSE`, from the root of that repository.

## Differences to upstream

`Cargo.toml`: every path dependency is the same crate as a git dependency on
that revision, so no Makepad crate is built twice. The crate is a workspace of
its own.

Left out, because neither the build nor the remaining tests need it:
`examples/`, `scripts/`, `ci.toml`, and the tests that read files from elsewhere
in Makepad's repository (`tests/font.rs`, `tests/font_metal.rs` and the test
target `linux_atspi`).

## Tests

    cd vendor/makepad-hal && cargo test --lib

The tests in `tests/` with `gl` or `vulkan` in their name need a GPU driver.
Cargo does not run any of this from Studio's workspace. `Cargo.lock` serves
these tests only.

## Moving Studio to another Makepad revision

`rev` is written in `Cargo.toml` here too. Copy the crate again from the new
revision.
