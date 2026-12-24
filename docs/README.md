# Documentation

Use these documents for the current project:

- [Development status](CURRENT_DEVELOPMENT_STATUS.md): packaged version, remaining work and verification limits.
- [Developer handoff](HANDOFF.md): architecture, safety contracts, build/test commands and manual acceptance.
- [User guide](USER_GUIDE.md): installation, features, settings and troubleshooting.
- [Product brief](../PRODUCT.md) and [design system](../DESIGN.md): product scope and visual rules.
- [1.0.11 release notes](releases/1.0.11.md): safer cancelling, retrying and quitting, and background tools that end with Claws.
- [1.0.10 release notes](releases/1.0.10.md): queue recovery, shared disk checks, and safer tool setup.
- [1.0.9f build notes](releases/1.0.9f.md) and the [Wallpaper Engine study](wallpaper-engine-local-library-study.md): SteamCMD removal, original-video copy, the export tracker and scene recording, with the measurements behind them. Tracker screenshots from the dev mock are in [performance/2026-11-26-export-tracker](performance/2026-11-26-export-tracker/).
- [1.0.9e build notes](releases/1.0.9e.md): SteamCMD signature fix and MP4/GIF export for video wallpapers.
- [1.0.9c build notes](releases/1.0.9c.md): SteamCMD installed by Claws, Steam account detection and the window-button fix.
- [1.0.9b build notes](releases/1.0.9b.md): Windows installer on `main`, the Steam library and SteamCMD sources, and verification.
- [1.0.9a build notes](releases/1.0.9a.md): Windows installer on `main`, Workshop downloads and verification.
- [1.0.9 release notes](releases/1.0.9.md): installer, checksum, build source and packaging evidence.
- [1.0.8 release notes](releases/1.0.8.md): installer, checksum, build source and packaging evidence.
- [Spotify verification](spotify-track-matching-verification.md): feature contract, current checks and dated live evidence.
- [Speed diagnosis](performance/speed-diagnosis.md) and [UI measurements](performance/queue-ui.md): measured results with raw data under `performance/`.

## Historical references

`releases/` preserves per-version artifact records. Earlier versions, including the historical 1.1.0 candidate, are not the current build.

The dated reliability/review reports and `superpowers/plans/` preserve implementation decisions and original reproductions. Their old version numbers, test counts and unchecked steps describe the recorded snapshot, not current defects or instructions to redo completed work. Use the current status and owning source before acting on them. The Spotify design remains under `superpowers/specs/`.

Keep current state in the status page, reusable engineering guidance in the handoff, and immutable build evidence in release records. Do not append session transcripts, duplicate test histories or superseded release summaries to the handoff.
