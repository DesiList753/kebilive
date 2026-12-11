<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="KebiLive icon">
</p>

<h1 align="center">KebiLive</h1>

<p align="center">
  <b>Go live everywhere at once, light on your PC.</b><br>
  A native alternative to OBS for Windows, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/DesiList753/kebilive/releases/latest"><b>Download for Windows</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

> [!NOTE]
> KebiLive is a Windows-only app based on [Midulive](https://github.com/midudev/midulive) by midudev. It is an independent project, not affiliated with or endorsed by midudev. Coming from Midulive? The first time KebiLive opens it imports your Midulive settings and leaves the original untouched.

## Features

- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X, Facebook or any RTMP server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch, YouTube and Kick built in**: sign in and the stream key sets itself. Twitch, YouTube and Kick chats in one panel, title, category, tags and the rest of each platform's stream info without leaving the app, Twitch Enhanced Broadcasting.
- **Sources**: screen, window, camera, mic, PC audio, images, video, text, countdowns, web pages and on-screen chat.
- **Camera background removal** without a green screen, with Windows ML on the graphics card (needs an up-to-date Windows 11).
- **Recording** to MP4 straight from the stream, no second encode. The file stays playable even if your PC loses power.
- **Built for long streams**: adaptive bitrate when your upload struggles, and cameras, mics and captures that recover by themselves.
- **Updates from the app**: when a new version is out, an **Update** button in the title bar downloads it, installs it and restarts KebiLive. The new version then shows what's new since the one you had.
- In **English and Spanish**.

## Light by design

Screen and window capture (Windows.Graphics.Capture), compositing (Direct3D 11) and the conversion to the encoder's format all run on the GPU, and the graphics card's own encoder (NVENC, AMF or Quick Sync, through Media Foundation) compresses the video: the CPU only hands it finished frames. When nothing on screen changes, nothing is redrawn. No Electron, no ffmpeg; web overlays use the WebView2 that comes with Windows.

## Install

1. Download the latest `KebiLive-…-windows-x64-setup.exe` from [Releases](https://github.com/DesiList753/kebilive/releases/latest) and run it. It installs for your user, without administrator rights, and the next version installs over it. The `.zip` next to it runs without installing.
2. Neither is signed yet, so the first time SmartScreen asks you to confirm: **More info → Run anyway**.
3. Open KebiLive, add your stream keys in **Settings → Stream** (`Ctrl+,`) and hold **Start Streaming**.

Requires Windows 10 version 2004 or later, or Windows 11, on x64. Browser sources need the WebView2 Runtime, included in Windows 11.

## Build from source

You need stable Rust with the MSVC toolchain: see [Development](docs/DEVELOPMENT.md).

```sh
git clone https://github.com/DesiList753/kebilive && cd kebilive
cargo run --release
```

Signing in to Twitch, YouTube or Kick needs your own app credentials in `.env.local`: see [Development](docs/DEVELOPMENT.md#platform-credentials).

## Thanks

To [midudev](https://github.com/midudev), who created [Midulive](https://github.com/midudev/midulive) and made it free software: this project is built on that work.

To [OBS Studio](https://obsproject.com) and everyone who has built it over the years. For more than a decade they have made live streaming free and open for everyone, and their work is the bar every streaming app is measured against. KebiLive is an independent project that shares no code with OBS Studio, but it owes a lot to the path they opened. Thank you.

## License

Based on Midulive by midudev (https://github.com/midudev/midulive).

Free software under the [GNU GPL v3](LICENSE), with two [additional terms](NOTICE.md):

- **Credit**: anything built from Midulive must say *"Based on Midulive by midudev"* in its About window.
- **Name and icon**: forks need their own name and icon. See [TRADEMARKS.md](TRADEMARKS.md).

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Platform logos are trademarks of their owners.
