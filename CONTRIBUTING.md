# Contributing

Thank you for helping. Only the owner can change the code directly, so changes arrive as pull requests.

**Never post your camera's details**, the copied `getDeviceList` text, or pictures from your camera in an issue or pull request.

## Report a problem
Use the [issue forms](https://github.com/rohit-ludbe/camkeep/issues/new/choose).

## Change the code
1. Fork the repository and make a branch.
2. Make the change and run the tests.
3. Open a pull request. The owner starts the automatic checks after a first look.

For something large, please open an issue first.

```sh
cargo test                        # quick tests
cargo test -- --include-ignored   # also those that need ffmpeg and MediaMTX
```

The tests use a simulated camera, so you don't need a real one.

## Where things are

| File | What it does |
|---|---|
| `src/app.rs`, `src/look.rs` | The window |
| `src/engine.rs`, `src/live.rs` | Live view and recording |
| `src/sdcard.rs`, `src/auto.rs` | SD card downloads, by hand and automatic |
| `src/kp2p.rs`, `src/relay.rs` | The camera protocol, and the way through CP Plus's servers |
| `src/media.rs`, `src/ts.rs`, `src/merge.rs` | Video, with ffmpeg |
| `src/os.rs` | Everything that differs between macOS, Windows and Linux |

## Rules that keep people safe
- Connect only to CP Plus's own servers, encrypted, with the normal certificate checks.
- Keep camera details out of logs, the settings file and the arguments of other programs.
- Never delete anything from the SD card or format it.

## Release (owner only)
1. Raise `version` in `Cargo.toml` and run `cargo build`, so `Cargo.lock` follows.
2. Push both to `main`.
3. On GitHub, open **Actions > Release > Run workflow**.
