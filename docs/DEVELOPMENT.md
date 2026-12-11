# Development

Requires Windows 10 or 11 on x64 (developed on Windows 11; CI also tests Windows Server 2022, from the Windows 10 generation) and stable Rust with the MSVC toolchain: Visual Studio Build Tools with the C++ workload and the Windows SDK. Browser sources need the WebView2 Runtime, included in Windows 11. The scripts run from Git Bash, which comes with Git for Windows.

```sh
cargo run --release                       # run
cargo test                                # tests, including UI tests in a headless window (run them in debug)
cargo test -p kebilive-platform-windows   # tests of the Windows layer (capture, encoders, WebView2…)
./scripts/package-windows.sh              # dist/: the installer (needs Inno Setup 6), the zip and their SHA-256
./scripts/make-icon.sh                    # regenerate the icon from the Kebi layers (needs Node and Edge)
./scripts/licenses.sh                     # regenerate THIRD_PARTY_LICENSES.md after changing dependencies
```

`KEBILIVE_TEST_VIDEO=<file>` makes the platform tests also decode that video file. The `.exe` is a GUI program: `--selftest` and `--import-obs` print to the console they were started from (in PowerShell, add `| Out-Host` so it waits for them).

## Platform credentials

Twitch, YouTube and Kick sign-in need OAuth apps of your own. They are not in the code, so a fork can't present itself as this app. Put them in `.env.local` (ignored by git); `build.rs` embeds them at compile time:

```sh
KEBILIVE_TWITCH_CLIENT_ID=...
KEBILIVE_YOUTUBE_CLIENT_ID=...
KEBILIVE_YOUTUBE_CLIENT_SECRET=...
KEBILIVE_KICK_CLIENT_ID=...
```

Environment variables with the same names work too, at build time or at run time. If you create `.env.local` after a build, `touch build.rs`.

- **Twitch**: register an app at [dev.twitch.tv/console/apps](https://dev.twitch.tv/console/apps) with client type **Public** (`http://localhost` works as redirect URL). Sign-in uses the OAuth device code flow.
- **YouTube**: create an OAuth client of type **Desktop app** in [Google Cloud Console](https://console.cloud.google.com/apis/credentials), enable **YouTube Data API v3** and add your account as a test user. The secret of a desktop client is not confidential. It can also be set in **Settings → Stream**. The live chat is polled (5 quota units per request, 10,000 a day by default): every 4 s while busy, up to 12 s when quiet. Editing the stream info costs 50 units per save.
- **Kick**: create an app at [kick.com/settings/developer](https://kick.com/settings/developer) with redirect URL `http://localhost:47615/callback` and the scopes to read the user, read and write the channel and read the stream key. Kick requires the client secret on every token request, and anything inside the `.exe` can be read, so the build only embeds the Client ID: the code exchange and the refreshes go through Kebi's server (`https://api.bitdock.dev/kebilive/kick/token` and `/refresh`), which holds the secret and counts installations and Kick accounts (as HMACs, no tokens). `KEBILIVE_KICK_SERVER` points the app at another server. A build without the Client ID asks for an app of your own (ID and secret) in **Settings → Stream → Kick**, and that one exchanges directly with Kick.

## Continuous integration

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) builds and tests on the latest Windows and on Windows Server 2022 on every push and pull request. GitHub's machines have no GPU: Direct3D falls back to software rendering (WARP), so the tests convert and encode video on the CPU.

## Releases

1. Bump `version` in `Cargo.toml` and run `cargo check` so `Cargo.lock` follows.
2. Commit it as `chore(release): vX.Y.Z` and push it.
3. Publish the release on GitHub with the tag `vX.Y.Z`, for example with `gh release create vX.Y.Z --generate-notes`.

When a release is published, [`.github/workflows/release-windows.yml`](../.github/workflows/release-windows.yml) checks out its tag on a Windows runner, installs Inno Setup, runs `scripts/package-windows.sh` and attaches `KebiLive-X.Y.Z-windows-x64-setup.exe`, `KebiLive-X.Y.Z-windows-x64.zip` , their SHA-256 files, the installer's signature (`.sig`) and `latest.json` to the release, about 20 minutes later. It stops if the tag and the version in `Cargo.toml` don't match. It needs the repository secret `KEBILIVE_TWITCH_CLIENT_ID` (the value in `.env.local`) and, if YouTube sign-in should work out of the box, `KEBILIVE_YOUTUBE_CLIENT_ID` and `KEBILIVE_YOUTUBE_CLIENT_SECRET` (and `KEBILIVE_KICK_CLIENT_ID` for Kick). It also needs `KEBILIVE_UPDATE_KEY`, the private update-signing key, and fails without it. To retry it, or to add the build to a release published earlier, run the workflow by hand with the tag.

The installer ([`resources/windows/installer.iss`](../resources/windows/installer.iss)) installs for the current user in `%LOCALAPPDATA%\Programs\KebiLive`, without administrator rights, adds KebiLive to the Start menu and installs newer versions over the old one. Uninstalling keeps settings and logs. Neither the installer nor the `.exe` is signed, so SmartScreen warns the first time they are opened.

### How the app updates

The app asks GitHub for the latest release of this repository when it opens and every 6 hours (**Settings → General → Check for updates**), and when **Check now** is pressed there. GitHub's API allows 60 anonymous requests per hour per IP address, which connections that share an address run out of; when the API fails, the app reads the same description from `latest.json`, a file the release workflow attaches to each release and that is downloaded like any other asset. It only offers releases that include `KebiLive-X.Y.Z-windows-x64-setup.exe`, its SHA-256 and its signature. If one is newer, an **Update** button shows up in the title bar. In a copy put there by the installer, it downloads the installer over HTTPS to `%LOCALAPPDATA%\KebiLive\Update`, checks it against the published SHA-256 and its Ed25519 signature, closes the app, runs it silently (`/VERYSILENT`) and opens KebiLive again. The signature covers `kebilive-update
<version>
<sha256>` and must match the public key in `resources/update.pub`, so a release or asset uploaded by anyone without the private key is refused. `scripts/sign-update.mjs` signs (with the key in `KEBILIVE_UPDATE_KEY`) and creates new key pairs (`--new-key`). Keep a backup of the private key: without it, installed copies can't be updated until the user reinstalls by hand. The `.exe` itself still has no Authenticode signature, so SmartScreen may warn on the first manual install. During a stream or a recording it waits until it ends. The zip copy can't replace itself, so there the button opens the release page.

The profile remembers the last version that opened it (`last_version`). When a newer one opens it, the app reads the notes of every release in between from GitHub and shows them as a timeline, so skipping versions loses nothing. Profiles saved before that field existed count as coming from 0.4.0. Without network, it tries again the next time.

## Diagnostics

The app logs to `%LOCALAPPDATA%\KebiLive\Logs\kebilive.log` (`KEBILIVE_LOG_DIR` to change it): streams starting and stopping, every destination's connections and reconnections, adaptive bitrate changes, devices and captures that reopen, and the exact thread and location of a crash. `KEBILIVE_CONFIG_DIR` uses an alternative settings folder.

Every minute the app checks its own memory and the GPU memory it uses (`report::MemoryWatch`): it logs a line every 10 minutes, right away if it grew 512 MB, and at 3 GB (or 40 % of RAM) it reopens every capture (`Engine::restart_captures`) and offers to send a report.

**Send report** posts to `/kebilive/report` on Kebi's server (`KEBILIVE_KICK_SERVER` to change it): the message, an optional contact and the end of the log without the Windows user name (`report::attachment`). The server keeps reports for 90 days; read them with `pcchck-admin kebilive reports` and `kebilive report <id> [--log]`.

`KEBILIVE_UPDATE_FROM=0.1.0` makes the app look for updates as if it were that version.

`KEBILIVE_FAULTS` simulates failures to rehearse recovery (seconds after each capture starts; each happens once): `screen-stop`, `camera-stall`, `mic-stall`. In PowerShell:

```powershell
$env:KEBILIVE_FAULTS = "screen-stop=15,camera-stall=20,mic-stall=25"; cargo run --release
```

End-to-end test without the UI (composites, encodes, records and streams):

```sh
cargo run -- --selftest --secs 5 rtmp://127.0.0.1:1935/live
cargo run -- --selftest --list    # detected displays, windows, cameras and microphones
KEBILIVE_FRAME_TIMINGS=1 cargo run --release -- --selftest --1080p60 --secs 10   # per-frame timings
```

Selftest options: `--hevc`, `--software`, `--flv`, `--camera`, `--mic`, `--display`, `--window <id>`, `--video <path>`, `--browser <url>`, `--effects`, `--remove-bg`, `--vertical`, `--late-vertical`, `--preview-vertical`, `--transition`, `--snapshot <file.png>`.

Long-running tests:

```sh
cargo test --locked day_long_recording -- --ignored                        # 26 h of accelerated recording index
cargo test --locked repeated_publications_release_native_sessions -- --ignored   # 50 stream/record start-stops
cargo test --release ui_frame_costs -- --ignored --nocapture               # CPU per window repaint
```

## How it stays light

- Screen and window capture (Windows.Graphics.Capture) and compositing (Direct3D 11) work on GPU textures. The Direct3D video processor scales each frame and converts it to NV12 on the GPU, and only that finished frame is copied for the Media Foundation encoder, which runs on the graphics card (NVENC, AMF or Quick Sync). Without a video processor (Direct3D without a GPU, as in virtual machines) the conversion runs on the CPU.
- An unchanged scene isn't recomposited; a still web page doesn't count as a change.
- Expensive work only exists while used: the vertical encoder, person segmentation and each web page. With no preview, stream or recording, screen and camera frames aren't even copied.
- The preview renders at its on-screen size and pauses when the window is hidden. Window panels are cached views, so neither preview frames nor meters rebuild them (`vendor/gpui-pre` carries two GPUI performance patches, see its `MIDULIVE.md`).
- Text, countdowns and chat messages are rasterized with DirectWrite; chat cards are prepared off the compositing thread.
- Own RTMP/RTMPS client and MP4/FLV muxers, no ffmpeg. Each destination writes straight from the shared packet buffer.
- Chat clients and dropped destinations sleep until there is something to do.

## Architecture

```
src/
  config.rs            persistent settings (scenes, sources, destinations, output)
  i18n.rs              English / Spanish UI text
  engine/
    core.rs            compositing thread (two canvases, transitions), encoding, adaptive bitrate, stats
    enhanced.rs        Twitch Enhanced Broadcasting (multitrack Enhanced RTMP)
    audio.rs           mixer and AAC (Media Foundation)
    rtmp.rs, flv.rs    RTMP(S) client, FLV / AMF0
    output.rs          multistream fan-out with reconnection
    recorder.rs        MP4 / FLV recording
    windows/           the engine pieces that talk to Windows: compositor (Direct3D 11, with masks,
                       borders, shadows and the person cutout), devices (screen, window, camera, mic
                       and PC audio), video_encoder (Media Foundation H.264 / HEVC), segment
                       (background removal with Windows ML), browser (WebView2), media (video files)
  twitch/              OAuth (device code), Helix API, IRC chat, chat commands
  youtube/             OAuth (PKCE, local port), Data API, chat polling, stream info
  kick/                OAuth (PKCE, fixed local port), public API: channel, stream info, key
  ui/                  GPUI interface
vendor/gpui-pre/       GPUI 0.3.12 with performance patches (see its MIDULIVE.md)
crates/platform-windows/  safe wrappers over the Windows APIs: Windows.Graphics.Capture, Direct3D 11,
                       Media Foundation, WASAPI, DirectWrite, WebView2 and Windows ML. All `unsafe`
                       FFI lives here
```

The app crate has no `unsafe` code: `src/main.rs` declares `#![forbid(unsafe_code)]`. Everything that needs it (Win32 and COM calls, WinRT, texture memory) lives in `crates/platform-windows`, which the app uses under the name `platform`, with a `SAFETY` comment on every block (`cargo clippy -p kebilive-platform-windows -- -W clippy::undocumented_unsafe_blocks`).

## Translations

Every visible string carries both languages next to the code that uses it: `tr("Escenas", "Scenes")` for fixed text and `trf!("{n} fuentes", "{n} sources")` for formatted text. Tests run in Spanish. Logs and the `--selftest` / `--import-obs` command-line output are not translated.

## Third-party licenses

[`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md) lists the licenses of every Rust crate in the app, the Lucide icons (ISC), the person segmentation model (Apache-2.0) and the trademark notice for platform logos; `package-windows.sh` copies it into the app. Regenerate it with `./scripts/licenses.sh` (needs `cargo install --locked cargo-about --features cli`). `vendor/gpui-pre` is a copy of GPUI (Apache-2.0) with the changes described in its `MIDULIVE.md`.
