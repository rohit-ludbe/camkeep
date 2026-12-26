# Camkeep

A desktop app for **CP Plus ezyLiv+ cameras**: watch live, record to your computer, and download recordings from the camera's
SD card in bulk. Written in Rust.

> Camkeep is an unofficial project. It is not made, supported or endorsed by CP Plus. Use it only with cameras you own or are allowed to use.

## What it does

- **Live view** with a standard or best-quality picture.
- **Recording** to your computer, in a folder for each day.
- **SD card downloads:** pick a day or several days, select all or only some recordings, and filter by time, length or motion.
  Recordings you already have are skipped.
- **Automatic downloads** every hour, every 6 hours or once a day, while Camkeep is open.
- **One video per day:** joins a day's recordings without losing quality.
- **Several cameras,** each with its own folder.

Your computer doesn't have to be on the camera's network, because the connection goes through CP Plus's servers. It uses internet data.

## Does it work with my computer and camera?

| System | State |
|---|---|
| macOS | Used and tested |
| Windows | The code compiles in a check, but it has never been run |
| Linux | Not built or run yet. The `Dockerfile` is a starting point |

It has been used with one ezyLiv+ camera so far. Other models may behave differently. Reports are welcome, but please leave out your
camera's details.

## Install

There are no ready-made downloads yet, so you build it yourself.

1. Install [Rust](https://rustup.rs) and ffmpeg:
   - macOS: `brew install ffmpeg`. Xcode is needed too.
   - Windows: `winget install ffmpeg`. The Visual Studio C++ build tools are needed too.
   - Linux: install ffmpeg and the packages listed in the [Dockerfile](Dockerfile).
2. In this folder, run:

```sh
cargo run --release
```

## Add your cameras

1. In Chrome or Edge, sign in at [web.ezyliv.com](https://web.ezyliv.com).
2. Press F12 (⌥⌘I on a Mac), choose the **Network** tab, then reload the page.
3. Type `getDeviceList` in the **Filter** box.
4. Right-click the result and choose **Copy > Copy response**.
5. In Camkeep, open **Settings** and press **Add Cameras from Clipboard**.

**Never share the copied text.** Anyone who has it can open your cameras. Don't paste it into a chat or a GitHub issue.

## Where things are kept

| What | Where |
|---|---|
| Recordings | `Camkeep` in your Movies or Videos folder. You can change it in Settings |
| Settings | macOS: `~/Library/Application Support/Camkeep`, Windows: `%APPDATA%\Camkeep`, Linux: `~/.config/Camkeep` |
| Camera details | `private` in the settings folder |

The camera details are stored without encryption. On macOS and Linux, only your user account can read the file, but other programs you
run can read it too. Camkeep never changes or deletes anything on the SD card.

## Good to know

- The tested camera sends only one SD card recording at a time, so downloads run one after the other.
- "Motion detected" depends on how the camera marks its recordings, and is a best guess.
- On a Mac, closing the window keeps downloads and recordings going. Press ⌘Q to quit.
- Camkeep relies on CP Plus's servers, so a change there can break it.

## Tests

```sh
cargo test                        # quick tests
cargo test -- --include-ignored   # also those that need ffmpeg
```

The tests use a simulated camera. One of them also needs [MediaMTX](https://github.com/bluenviron/mediamtx).

## Thanks

The camera protocol was worked out by these projects:
[hiseeu-c90-unchained](https://github.com/levvy0g/hiseeu-c90-unchained) and
[eseecloud-hass-integration](https://github.com/MLA-FR/eseecloud-hass-integration). Their licences, and those of the fonts, are in [NOTICE](NOTICE).

## Licence

[MIT](LICENSE)
