# Claws

Claws is a Windows desktop app that saves video, audio, and captions from sites supported by yt-dlp. It also exports Wallpaper Engine Workshop items from your Steam library.

**[Download for Windows](https://github.com/ppolkadot/Claws/releases/latest)** · [User guide](docs/USER_GUIDE.md) · [Source and build instructions](#build-from-source)

Windows 11 x64 · WebView2 required · Unsigned installer with a SHA-256 checksum on GitHub Releases

## Get started

1. Download the x64-setup.exe from GitHub Releases and verify it against the .sha256 file. If you're upgrading, quit Claws from its notification-area icon before running the installer.
2. Open Claws. If tools are missing, choose **Set up everything** to install yt-dlp, FFmpeg, and Deno.
3. Paste a link in **Download**, select a format or caption track, and start the job. Finished media downloads appear in **Library**. The default folder is `Downloads\Claws`.

## What you can save

- **Video, audio, and captions.** Pick from the formats the source offers. Use **Compatible** for H.264 video and AAC audio in MP4 when the site offers them, or **Original** to keep the source streams. Export captions without downloading the video. Site support depends on [yt-dlp](https://github.com/yt-dlp/yt-dlp).
- **Playlists and batches.** Pick individual playlist entries or paste several links, one per line. Pause or cancel jobs in the queue.
- **Spotify track links.** Claws searches YouTube and lets you choose a match. The audio comes from YouTube and may be a different recording.
- **Wallpaper Engine.** Save individual Workshop items that Steam has already downloaded. Claws can save the project as ZIP, copy or convert video wallpapers, and record supported scene and web wallpapers. Steam and Wallpaper Engine must be installed. Exports run separately from the media queue and go to your Claws download folder. See the [Wallpaper Engine guide](docs/USER_GUIDE.md#wallpaper-engine) for requirements and limits.

## Where your data goes

The queue, settings, and files stay on your PC. Claws has no telemetry. It connects to source sites, GitHub for tools, Valve for Workshop details, and Spotify and YouTube for track matching. SponsorBlock is off by default and contacts `sponsor.ajay.app` when enabled. See [privacy and security](docs/USER_GUIDE.md#privacy-and-security) for details.

Only save content you have permission to download.

## Build from source

Claws uses Rust, Tauri, and plain TypeScript. On Windows, install stable Rust, Node.js 24, WebView2, and the Microsoft C++ build tools.

```powershell
npm ci
npm run tauri dev
npm run tauri build -- --bundles nsis -- --locked
```

Start at the repository root. See the [test commands](docs/USER_GUIDE.md#building-from-source), [developer handoff](docs/HANDOFF.md), and [documentation index](docs/README.md).

[MIT license](LICENSE) · [Project credits](docs/USER_GUIDE.md#acknowledgements-and-license)
