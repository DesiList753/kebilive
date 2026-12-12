# KebiLive guide

## Getting started

1. Open **Settings → Stream** (`Ctrl+,`), paste the stream key of each platform and turn it on. For Twitch, YouTube and Kick, **Connect** fills it in for you.
2. Add sources with **+** in the Sources panel. Drag them in the preview to move and resize (they snap to edges and center; hold `Shift` to resize freely, or `Alt` on a corner to crop).
3. Hold **Start Streaming** until it fills up (or press `Ctrl+Shift+S`). Stopping works the same way.

Windows doesn't ask for permission to use the screen, camera or microphone, unless camera or microphone access is turned off in **Settings → Privacy & security**.

## Shortcuts

| Keys | Action |
| --- | --- |
| `Ctrl+Shift+S` | Start / stop streaming |
| `Ctrl+Shift+R` | Start / stop recording |
| `Ctrl+1` … `Ctrl+9` | Switch scene (hold `Ctrl` to see each scene's number) |
| `Ctrl+,` | Settings |
| `Ctrl+Z` / `Ctrl+Y` or `Ctrl+Shift+Z` | Undo / redo |
| `Ctrl+C` / `Ctrl+V` | Copy / paste a scene or source |
| Arrows | Nudge the selected source |
| `Ctrl++` / `Ctrl+-` | Chat text size |

These work with the KebiLive window in front. For shortcuts that work from inside a game, see **Keyboard shortcuts that work everywhere** under [In the background](#in-the-background).

## Destinations

| Platform | Where to find the key | Notes |
| --- | --- | --- |
| YouTube | **Connect to YouTube**, or YouTube Studio → Go live | Supports HEVC |
| Twitch | **Connect to Twitch**, or Creator Dashboard → Settings → Stream | Up to 8500 kbps. Enhanced Broadcasting optional |
| Kick | **Connect to Kick**, or Dashboard → Settings → Stream URL & Key | Use the server URL Kick gives you |
| Instagram | instagram.com → Create → Live video | Vertical. Audio is sent at 44.1 kHz, as Instagram requires |
| TikTok | LIVE Studio / LIVE Producer | Needs RTMP access on your account; paste the server URL too |
| X | Media Studio → Producer → Sources | Requires Premium |

The **Destinations** switches work mid-stream: turning one on joins it right away, turning one off asks first and the rest keep streaming. A destination that drops retries after 1, 2, 4 and 8 s, then every 10 s.

## Vertical canvas

Turn it on in **Settings → Video** (1080×1920, 720×1280 or 4:5). It has its own position, crop and visibility for every source, and is encoded separately. In **Settings → Stream**, pick which destinations get it (Instagram and TikTok switch to it automatically). The top bar switches which canvas the preview shows and edits. Recording always uses the main canvas.

**YouTube horizontal and vertical at once**: **Settings → Stream → Add YouTube vertical** creates a second YouTube output with its own key. It can go out as a separate live stream (YouTube shows it in the Shorts feed) or as part of the same one: in YouTube Studio's vertical preview, choose **Encoder** and that second key, then click **Go live** once both signals arrive. Chat follows both streams in the same panel, your messages go to both and viewer counts add up.

## Twitch

- **Connect to Twitch** (Settings → Stream → Twitch) opens the browser to authorize KebiLive; no password is ever typed in the app. The stream key, chat and stream info (title, category, tags, language) appear in the side panel.
- **Enhanced Broadcasting**: Twitch picks the qualities it wants for your graphics card; KebiLive encodes them all with the card's hardware encoder (NVENC, AMF or Quick Sync) and sends them over one connection. With **Dual Format** it also sends the vertical canvas.
- **Test mode**: Twitch receives the stream (Enhanced Broadcasting included) but doesn't publish it or notify followers. Check the result in Twitch Inspector.
- Chat moderation commands (`/ban`, `/slow`, `/raid`…) autocomplete as you type.

## YouTube

**Connect to YouTube** (Settings → Stream → YouTube) signs in with your Google account, fills in the server and key, and adds the live chat to the side panel while a stream is live.

In the side panel, **Stream info → YouTube** edits the current broadcast (live, scheduled or your always-on one): title, description, category, tags and visibility. With several broadcasts, pick which one at the top.

## Kick

**Connect to Kick** (Settings → Stream → Kick) opens the browser to authorize the app, fills in the server and key, and adds the channel's chat to the side panel, where you can also write to it. Accounts connected before version 0.6 must reconnect once to be allowed to write. Builds from source without a built-in Kick app ask for your own first: the settings show where to create one and the redirect URL to paste. In the side panel, **Stream info → Kick** changes the title, category (type to search) and up to 10 tags. Language and mature content can only be changed in Kick's dashboard; the panel links to it.

## Stream info

When more than one platform is connected, the **Stream info** tab shows a button for each one. Saving one platform doesn't touch the others, and changes apply right away, also mid-stream.

## Chat

- Click a message to show it on stream, with its author's picture and emojis. Click it again (or its ✕ in the preview) to hide it.
- The **Chat** source shows the latest Twitch, YouTube and Kick messages on the canvas, in one of several styles (bubbles, panel, transparent, light) with adjustable text, colors and spacing. Without a live chat, the preview shows sample messages that never go out on stream.
- Messages removed by moderators disappear from the canvas too.
- Add your trusted moderators in **Settings → Stream → Chat**. When one of them mentions your channel (`@your_channel`), the message is highlighted and stays pinned above the chat until you see it.

## Effects and sources

- **Effects** for any source with an image: rounded or circular mask, border, shadow and **background removal** for cameras (no green screen). Background removal runs with Windows ML on the graphics card and needs an up-to-date Windows 11; on older versions the camera stays whole.
- **Scenes** switch with a cut, fade or fade through black, from 150 ms to 1.5 s.
- **Scene templates** (the ✨ button above the scene list) create a ready-made scene: starting soon (with countdown), screen and camera, just chatting, be right back and ending. They use your main screen and first camera.
- **Folders** keep a long source list tidy. The folder button above the list creates one, with the selected source inside; drag more sources onto it, or right-click a source and choose **Move to**. The eye of a folder hides all its sources at once and later brings back the ones that were showing, and its lock locks them all. Drag a folder, or select it and use the arrows, to move it whole in front of or behind other sources; with the arrows a single source walks into an open folder, through it and out the other side. The arrow at the left of a folder collapses its rows. Right-click a folder to rename it, ungroup it (the sources stay) or delete it with its sources. Folders only organise the list: every source keeps its own position, size and effects, and the stream looks the same.
- **Browser source**: any `http(s)` URL or local HTML file, with a transparent background and custom CSS, at 10–60 fps, through the WebView2 Runtime (included in Windows 11). It only runs while visible in some scene. Its sound goes to the stream as the **Web pages** channel of the mixer, with its own volume (you also hear it on your speakers).
- **Spout2 source**: the image an app shares on the graphics card (VSeeFace, VTube Studio, Warudo, Resolume, TouchDesigner and others), with its transparent background and without capturing its window. Turn on Spout2 in the app; the source picks the active one or the one you choose. Apps that are sharing also show up first when you add a window capture, and the properties of a window capture offer to switch to Spout2 when its app shares. Both apps must use the same graphics card. An OBS game capture with "Allow transparency" and the OBS Spout2 plugin are imported as this source.
- **Window capture** shows only the contents of the window: a game in windowed mode appears without its title bar or frame. Turn on **With its title bar** in the source's properties to get the whole window. It can also hide the mouse pointer (**Show cursor** in its properties). Windows 10 draws a yellow border around a captured window and does not let apps hide it (Windows 11 does, and KebiLive hides it there). On Windows 10 the properties of the source offer **No yellow border**, which copies the window's image another way: no border and no title bar, at 30 fps at most. Some full screen games show up black with it; turn it off for those. A window capture follows its app: when the app closes and opens again (a game launcher, a client that restarts), or after restarting KebiLive, the source finds the new window by itself within a couple of seconds, so there is no need to add it again.
- **PC audio** captures everything that plays through the default output device.
- **App audio**: the **+** button of the mixer adds the sound of one app (a game, the music player, the browser) as its own channel, with its volume and mute, whatever device it plays on. Mute PC audio (or leave it off) to stream only the apps you add: a voice call or a notification stays out. The channel waits for the app if it is closed and follows it when it restarts. While PC audio is on and not muted, the app and web page channels pause, since PC audio already carries them. A game and its client count as one program (League of Legends and its client, for instance): the list shows them together, and the channel carries both, so you can add it from the client before a match starts. The power button at the right of the microphone, PC audio and web page channels turns that channel off completely; muting only silences it. Needs Windows 10 version 2004 or later. An OBS "Application Audio Capture" is imported as one of these channels.
- **Alerts** shows subscriptions, gifts and hosts. Twitch ones only reach the Twitch stream; Kick ones (green cards) reach every destination. Each kind can be turned off in the source.

## Recording

`Ctrl+Shift+R` records to MP4 or FLV, reusing the stream's encoded video (no second encode). The MP4 is finalized every few minutes, so a crash or power cut keeps everything up to that point. Recording stops cleanly if less than 2 GB of disk space is left.

## Staying live

- **Adaptive bitrate**: if your upload can't keep up, the bitrate drops until the network recovers, then climbs back. A single slow destination drops frames without hurting the others.
- Cameras, microphones, screen and PC audio captures reopen by themselves if Windows stops them or a device is unplugged. A lost encoder session is recreated without cutting the stream.
- **Pre-flight checks** warn about a muted or silent mic, a black source or a destination without a key.
- **Controls → Resync audio and video** flushes the send queues and restarts from a keyframe.
- The status bar shows GPU usage and whether compositing and encoding really run on the graphics card. Click it for details and one-click fixes.
- On laptops and PCs with two graphics cards, **Settings → Video → Graphics card** picks the one that composites and captures (it applies when you reopen KebiLive). Encoding stays on the same card when it can.
- If the graphics card restarts (its driver fails, Windows resets it or it gets updated), KebiLive opens everything again on it by itself: the image freezes for a moment and the stream and the recording carry on. With Twitch Enhanced Broadcasting, Twitch reconnects. A notice tells you it happened; if it happens often, update the driver or try the other card.

## In the background

KebiLive does not need its window to keep streaming.

- **The icon next to the clock** shows a red dot while you stream or record. Click it to open the window. Right-click it to switch scenes, mute the microphone, stop the stream or the recording, hide the window (at any time, also when you are not live) or quit.
- **Closing the window while you are live** (or recording) hides it instead of stopping: the stream carries on and the icon stays. To quit, right-click the icon → **Quit**, or press `Ctrl+Q`; KebiLive asks before stopping the stream. With nothing running, the X closes the app as usual. **Settings → General → In the background** turns this off.
- **Instant replay.** Turn on **Settings → Recording → Instant replay** and pick how much it remembers (15 seconds to 5 minutes). While you stream or record, KebiLive keeps the latest output in memory; **Save replay**, in the Controls panel or with a keyboard shortcut, writes it as a video in the recordings folder. Nothing is encoded again, so it costs no extra graphics card. It holds what you were already streaming or recording: with nothing running there is nothing to save.
- **Automatic scenes.** In **Settings → General → Automatic scenes**, press **Add program**, pick a program and choose a scene for when it opens and another for when it closes. A game's match is usually a separate program from its client, so this takes you to the game scene when the loading screen appears and back to the waiting scene when the match ends. League of Legends and VALORANT matches are offered in the list even with no match open; any other program appears while it is running. Each program has its own switch, and **Only while streaming or recording** keeps scenes still the rest of the time. KebiLive looks at which programs are running, not at which window is in front, so alt-tabbing during a match changes nothing.
- **Keyboard shortcuts that work everywhere.** In **Settings → General → Keyboard shortcuts**, press **Add shortcut**, press the keys, and pick what they do: switch scene, mute the microphone or PC audio, start or stop streaming or recording, show or hide KebiLive. They work while you are inside a game or any other app. Function keys (`F1`…`F24`) and numeric keypad keys can be used alone; letters and digits need `Ctrl`, `Alt` or `Win`. A shortcut stops doing what it did in other apps, so choose one your game does not use. If Windows or another app already owns the combination, Settings says so. When a shortcut starts or stops the stream or the recording and KebiLive is not in front, a notice next to the clock confirms it; a switch in the same place turns the notices off.
- Opening KebiLive again while it is hidden shows the window you already have instead of starting a second copy.
- **The preview pauses by itself when you can't see it**: with the window hidden, minimized or completely covered by another one (a full screen game), KebiLive stops drawing the preview and the graphics card is left for the game and the stream. It comes back as soon as the window shows. The setting is in the same place.
- **Pause the preview yourself** with the eye button at the top right of the preview, for when the window stays visible on another monitor and you don't need to look at it. The stream and the recording do not change.

## Importing from OBS

With KebiLive closed, from PowerShell in the folder where KebiLive is (`%LOCALAPPDATA%\Programs\KebiLive` if you used the installer, or wherever you unzipped it). `| Out-Host` makes PowerShell wait until it finishes:

```powershell
.\KebiLive.exe --import-obs --dry-run | Out-Host   # preview
.\KebiLive.exe --import-obs | Out-Host             # import
```

Imports the active OBS profile and scene collection: canvas, encoder, bitrates, recording folder, stream service, Aitum Multistream outputs, microphone and the main canvas's scenes and sources. Your previous settings are backed up first, and a report lists anything without an equivalent. `--obs-dir <folder>` reads another OBS installation.

## Files

- Settings: `%APPDATA%\KebiLive\config.json`. It holds your stream keys: don't share it. If it doesn't exist yet, KebiLive starts from Midulive's (`%APPDATA%\Midulive\config.json`) and leaves that one untouched.
- Log: `%LOCALAPPDATA%\KebiLive\Logs\kebilive.log`.

## Reporting a problem

**Settings → General → Send report** sends what happened to KebiLive's developer, with an optional contact and, if you leave it on, the end of the app's log and a summary of your PC (Windows, CPU, GPU, RAM, scene). The log has no keys or passwords, and your Windows user name is removed before sending. If KebiLive starts using too much memory, it reopens its sources to free it and offers to send a report.
