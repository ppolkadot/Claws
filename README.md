# Claws

<img src="src-tauri/icons/128x128.png" alt="" width="72" height="72">

**Save just the part you came for.** Claws is a Windows desktop app for saving
video, audio, or captions from sites supported by yt-dlp. It also exports
Wallpaper Engine Workshop items from your Steam library.

[Download for Windows](https://github.com/ppolkadot/Claws/releases/latest) · [What’s new](https://github.com/ppolkadot/Claws/releases) · [User guide](docs/USER_GUIDE.md)

[![Windows CI](https://github.com/ppolkadot/Claws/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ppolkadot/Claws/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue)](LICENSE)

## Download and start

Claws needs **Windows 11 x64** and Microsoft Edge **WebView2**, which is included
with Windows 11. The installer is unsigned, so Windows SmartScreen may warn.

1. Download the x64 installer and its SHA-256 file from the release page.
   Compare the checksum before running the installer. If you’re upgrading,
   quit Claws from its notification-area icon first.
2. Open Claws. If it’s missing tools, choose **Set up everything** to install
   yt-dlp, FFmpeg, and Deno.
3. In **Download**, paste a link and choose what to save. Finished media
   downloads appear in **Library**. The default folder is **Downloads\Claws**.

## Pick what to keep

- **Only need the captions?** Save them without downloading the video. Claws
  exports captions the source already provides; it doesn’t transcribe audio.
- **Prefer a file that’s easy to open?** Choose **Compatible** for H.264 video
  and AAC audio in MP4 when the site offers them. Choose **Original** to keep
  the source streams. Available formats depend on the site and [yt-dlp](https://github.com/yt-dlp/yt-dlp).
- **Have a playlist or a handful of links?** Pick individual playlist entries
  or paste one link per line. Pause, resume, or retry from **Queue**.
- **Starting from a Spotify track?** Claws offers YouTube matches for you to
  preview and pick. The audio comes from YouTube and can be a different recording.
- **Exporting a wallpaper?** Paste a Wallpaper Engine Workshop item link.
  Steam must have downloaded the item on this PC. Save the project as a ZIP
  or use the available video, image, or recording options. See the
  [Wallpaper Engine guide](docs/USER_GUIDE.md#wallpaper-engine) for format limits.

## Privacy and help

Claws keeps its queue, settings, and files on your PC and sends no telemetry.
It connects to media sites and the services needed for tool downloads,
Workshop lookups, and track matching. SponsorBlock is optional and off by
default. See [Privacy and security](docs/USER_GUIDE.md#privacy-and-security)
for details. Only save content you have permission to download.

If a job fails, open its details in **Queue** and check the error before retrying.
See [Troubleshooting](docs/USER_GUIDE.md#troubleshooting) or
[report an issue](https://github.com/ppolkadot/Claws/issues).

## Build from source

Claws uses Rust, Tauri, and TypeScript. On Windows, install stable Rust,
Node.js 24, WebView2, and the Microsoft C++ build tools. From the repository root:

```powershell
npm ci
npm run tauri dev
npm run tauri build -- --bundles nsis -- --locked
```

[Build and test guide](docs/USER_GUIDE.md#building-from-source) · [Developer handoff](docs/HANDOFF.md) · [Documentation index](docs/README.md)

Claws is [MIT licensed](LICENSE). See the [project credits](docs/USER_GUIDE.md#acknowledgements-and-license).
