<div align="center">

<img src="assets/icon.svg" width="128" alt="Camkeep icon">

# Camkeep

**Watch, record and back up your CP Plus ezyLiv+ cameras from your computer.**

[![CI](https://github.com/rohit-ludbe/camkeep/actions/workflows/ci.yml/badge.svg)](https://github.com/rohit-ludbe/camkeep/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/rohit-ludbe/camkeep)](https://github.com/rohit-ludbe/camkeep/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![macOS, Windows, Linux](https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-555)

[Download](#download) · [Set up](#set-up) · [Questions](#questions) · [Build it yourself](#build-it-yourself) · [Contribute](CONTRIBUTING.md)

<img src="docs/images/live.jpg" width="800" alt="Live view of a camera, with a record button and three cameras in the sidebar">

<sub>The pictures on this page use invented cameras and recordings.</sub>

</div>

> [!NOTE]
> Camkeep is an unofficial project. It is not made, supported or endorsed by CP Plus. Use it only with cameras you own or are allowed
> to use.

## Why Camkeep

CP Plus's website plays the recordings on your camera's SD card, but we found no way to download them there. Camkeep downloads a whole
day, or several days, and keeps the recordings on your own computer as ordinary MP4 files.

## Features

| | |
|---|---|
| **SD card downloads** | Pick one day or several, select all or some, and filter by time, length or motion. Recordings you already have are skipped |
| **Automatic downloads** | Every hour, every 6 hours or once a day, while Camkeep is open |
| **Live view** | Standard or best-quality picture |
| **Recording** | Straight to your computer, in a folder for each day |
| **One video per day** | Joins a day's recordings without losing quality |
| **Several cameras** | Each with its own folder |
| **Works from anywhere** | Your computer doesn't have to be on the camera's network |

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/sd-card-dark.png">
  <img src="docs/images/sd-card-light.png" width="800" alt="The SD Card page: a day's recordings, with filters and buttons to download all, one day as one video, or several days">
</picture>
</div>

## Download

Get the newest version from the **[Releases page](https://github.com/rohit-ludbe/camkeep/releases/latest)**.

| System | File | State |
|---|---|---|
| macOS, Apple silicon and Intel | `macos-universal.zip` | Used with a real camera on Apple silicon |
| Windows, 64-bit | `windows-x64.zip` | Built and tested automatically. Nobody has reported using it yet |
| Linux, 64-bit | `linux-x64.tar.gz` | Built and tested automatically on Ubuntu 24.04. Nobody has reported using it yet |

You also need [ffmpeg](https://ffmpeg.org), which handles the video:

```sh
brew install ffmpeg        # macOS
winget install ffmpeg      # Windows
sudo apt install ffmpeg    # Debian and Ubuntu
```

<details>
<summary><b>The first time you open it</b></summary>

The downloads aren't signed with a paid developer certificate, so your system warns you once.

- **macOS:** move `Camkeep.app` to Applications and open it. When macOS blocks it, go to **System Settings > Privacy & Security** and
  choose **Open Anyway**.
- **Windows:** if SmartScreen appears, choose **More info > Run anyway**.

To check that a file is complete, compare it with `SHA256SUMS.txt` on the release page.

</details>

## Set up

1. In Chrome or Edge, sign in at [web.ezyliv.com](https://web.ezyliv.com).
2. Press F12 (⌥⌘I on a Mac), choose the **Network** tab, then reload the page.
3. Type `getDeviceList` in the **Filter** box.
4. Right-click the result and choose **Copy > Copy response**.
5. In Camkeep, open **Settings** and press **Add Cameras from Clipboard**.

> [!WARNING]
> Never share the copied text. Anyone who has it can open your cameras. Don't paste it into a chat or a GitHub issue.

## How it works

```mermaid
flowchart LR
    camera[Camera and SD card] <-->|internet| relay[CP Plus's servers]
    relay <-->|encrypted| camkeep[Camkeep]
    camkeep --> files[MP4 files on your computer]
```

Camkeep connects the way CP Plus's own web player does, then hands the video to ffmpeg. There is no Camkeep account and no Camkeep server.

| What | Where it is kept |
|---|---|
| Recordings | `Camkeep` in your Movies or Videos folder. You can change it in Settings |
| Settings | macOS: `~/Library/Application Support/Camkeep`<br>Windows: `%APPDATA%\Camkeep`<br>Linux: `~/.config/Camkeep` |
| Camera details | `private` in the settings folder, **not encrypted**. On macOS and Linux only your user account can read it, but other programs you run can too |

## Questions

<details>
<summary><b>Which cameras work?</b></summary>

It has been used with one ezyLiv+ camera so far. Other ezyLiv+ models may work too. Please
[tell us](https://github.com/rohit-ludbe/camkeep/issues/new/choose) how it goes with yours.

</details>

<details>
<summary><b>Why do downloads run one after the other?</b></summary>

The tested camera sends only one SD card recording at a time. In our test it managed about 0.5 MB a second.

</details>

<details>
<summary><b>Can it damage or empty my SD card?</b></summary>

Camkeep only reads from the card. It has no function to delete recordings or format the card.

</details>

<details>
<summary><b>Is "Motion detected" always right?</b></summary>

It depends on how the camera marks its recordings, and is a best guess.

</details>

<details>
<summary><b>Does it keep running when I close the window?</b></summary>

On a Mac, yes: downloads and recordings continue, and live view pauses. Press ⌘Q to quit. On Windows and Linux, closing the window
quits Camkeep.

</details>

<details>
<summary><b>It stopped connecting. What now?</b></summary>

Check that the camera is online in the ezyLiv+ app, then add your cameras again in Settings. Camkeep relies on CP Plus's servers, so a
change there can break it.

</details>

## Build it yourself

You need [Rust](https://rustup.rs) and ffmpeg. On a Mac you also need Xcode, and on Windows the Visual Studio C++ build tools. On Debian
and Ubuntu, run `./scripts/linux-packages.sh` first.

```sh
git clone https://github.com/rohit-ludbe/camkeep.git
cd camkeep
cargo run --release
```

[CONTRIBUTING.md](CONTRIBUTING.md) explains the tests and where to find things in the code.

## Contribute

[Report a problem or suggest something](https://github.com/rohit-ludbe/camkeep/issues/new/choose), or open a pull request. Reports from
Windows, Linux and other camera models help most.

## Thanks

- [hiseeu-c90-unchained](https://github.com/levvy0g/hiseeu-c90-unchained) and
  [eseecloud-hass-integration](https://github.com/MLA-FR/eseecloud-hass-integration) worked out the camera protocol
- [GPUI](https://www.gpui.rs) draws the window, and [ffmpeg](https://ffmpeg.org) handles the video
- [Lucide](https://lucide.dev), [Geist](https://github.com/vercel/geist-font) and IBM Plex are the icons and fonts

## Licence

[MIT](LICENSE). The licences of the projects above are in [NOTICE](NOTICE).
