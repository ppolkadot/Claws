# Developer handoff

Start with [current status](CURRENT_DEVELOPMENT_STATUS.md) and the [1.0.10 release notes](releases/1.0.10.md). The handoff describes how to work on Claws; release chronology is recorded in `releases/` and git history.

## Architecture and scope

Claws is a Windows Tauri 2 desktop app with plain TypeScript/CSS. Rust invokes yt-dlp and FFmpeg with argument arrays, never a shell. See the [user guide](USER_GUIDE.md); product and visual constraints are in [PRODUCT](../PRODUCT.md) and [DESIGN](../DESIGN.md).

| Responsibility | Owning modules |
| --- | --- |
| Queue, execution and lifecycle | `downloader.rs`, `download_policy.rs`, `transfer_progress.rs` |
| Owned files and durable recovery | `download_files.rs`, `queue_writer.rs`, `store.rs`, `history.rs`, `history_mutation.rs` |
| Space accounting and previews | `disk_budget.rs`, `estimate.rs` |
| Probing, saved links and transcripts | `probe.rs`, `links.rs`, `transcript.rs` |
| Spotify identity and YouTube search/ranking | `spotify.rs`, `spotify_match.rs`; frontend `spotify-match.ts` and its view |
| Wallpaper Engine Workshop lookup, Steam library (the only source), ZIP/MP4/GIF export, leftover-folder cleanup | `workshop.rs`, `steam.rs` (folders, libraries, VDF/ACF, read only), `workshop_media.rs`, `signature.rs`, `leftovers.rs`; frontend `workshop-link.ts`, `workshop-session.ts` and `views/workshop.ts` |
| Tools and desktop integration | `tools.rs`, `desktop.rs`, `file_drag.rs`, `window.rs`, `commands.rs` |
| Frontend state and navigation | `store.ts`, `api.ts`, `views/`, pure helpers and `ui/` |

## Contracts to preserve

- Keep the application ID `dev.claws.downloader`. Settings, queue, history, caches and managed tools live under `%APPDATA%\dev.claws.downloader`. Preserve the owner's profile; use temporary profiles/output for tests.
- Settings schema is 2; queue schema is 3. Preserve newer/corrupt data and ambiguous backups rather than guessing or starting an empty writable queue. Keep migrations and recovery journals durable.
- A job freezes output/template/processing choices before first execution. Retry/resume uses that execution and source; current cookie/tool locations may change. Cancellation cleanup is scoped to the verified attempt's work folder.
- Download into an owned `.claws-work` folder, then publish verified outputs without overwriting existing files. A recorded path alone is not permission to delete; keep file identities, publication evidence, history mutations and kept-file recovery intact.
- `max_concurrent` counts transferring jobs. Up to `max_processing` jobs in final processing hold no transfer slot; each one beyond that does, so at most the two limits added together run at once. A merge already running inside yt-dlp is never held back.
- A speed limit is read when a download starts and is passed only to downloads, never to lookups or previews. yt-dlp applies `--limit-rate` to each fragment connection, so a limited start runs with one fragment; the job's frozen `fragment_concurrency` is not rewritten.
- Tools are installed only when the user asks (the setup panel or Settings); there is no update check at launch. Every tool archive is checked against its publisher's SHA-256 before it is opened. Deno publishes PowerShell `Get-FileHash` output rather than a checksum listing; `tools::checksum_in` reads both and requires the `Path` line to name the archive. The Deno that Claws installs is passed to yt-dlp as `--js-runtimes deno:<path>`.
- **Move to Top** raises a job's saved `priority`; `pump` starts the waiting job with the highest one, then list order, and the interface lists by priority, then creation time. The processing `stage` is transient: sent to the interface, never written to the queue file. Both are defaulted fields, so queue schema stays 3.
- The bulk commands (`pause_all`, `resume_all`, `retry_failed`) go through the per-job `pause` and `requeue`, so they keep every per-job rule.
- Notifications are sent from Rust (`desktop::notify_finished`) only when the setting is on and the window is hidden, minimized or unfocused. The capability file grants only `core:window:allow-set-progress-bar` beyond what was there; add nothing that is not used.
- SponsorBlock is part of a job's frozen options, off by default, and the only feature that contacts `sponsor.ajay.app`; keep it opt-in per download and say so in the interface. It counts as a rewrite pass (`ProcessingPolicy::rewrites_output`), Fast Save turns it off, and a removal lowers an exact size preview to approximate. Only the categories in `SPONSORBLOCK_CATEGORIES` reach the command line.
- A playlist folder is a prefix (`download_policy::playlist_prefix`) stored on the job and put in front of the filename template when the job first starts. It is sanitized to one plain folder name and escaped for the template. Publication is unchanged: the same ownership and no-overwrite rules as any template with a folder.
- Chapters are embedded by the metadata pass (`--embed-metadata --embed-chapters`), never by a pass of their own.
- Progress reaches 100% only after publication. Late telemetry cannot undo Processing. Queue event revisions prevent older replies from reverting state.
- Settings are saved on a blocking thread (`commands::persist_settings`), so the interface keeps running behind a slow disk. The window, tray, shortcut and login effects run afterwards on the main thread, with no lock held and the settings in force by then. `store.enqueue` in the frontend waits for a pending settings save, because the backend no longer orders the two; after 10 s it adds nothing and says so.
- Quitting (`downloader::shutdown`) settles downloads and the wallpaper export side by side on their own threads; the main thread waits at most `QUIT.total` (20 s) and then lets the process end. A check or deletion on a drive that does not answer is given up, never taken for a yes: the files stay, or are deleted at the next start from `cleanup.json`. The waits are bounded, the file-system calls inside them are not. The next start follows the same rule: a cancel that was never settled only deletes a work folder whose marker proves that nothing was moved out of it.
- Every work folder has an owner on disk: the queue, or `cleanup.json` once a deletion is recorded there. A cancelled job stays in the saved queue until it is (`owes_cleanup`), so clearing, retrying, removing or quitting cannot forget its folder, and a removal is recorded before the job leaves the queue. The partial files that versions without work folders named in the job (`partial_files`) are kept there under the same rule. If both name a download that was not cancelled, the queue wins and the files stay. An entry is in `AppState::pending_cleanup` only once `cleanup.json` has it, or once the saved queue has settled that it goes. The start deletes only the list it took in `restore_queue`, before the queue could change; what the queue still names is taken out of a record there, folder and names each on their own. A record stays until its work folder is deleted and its partial files are reported.
- Claws never deletes a partial file next to the output. Only versions without work folders left any, and all that is known of them is the name of the file they belong to (`PendingCleanup::legacy`), which another program may be using by now. `report_partials` tells the user which files have such a name, and that settles it. While Claws is quitting or their folder cannot be read, the names stay in `cleanup.json` for a later start. Do not bring back a deletion by name, or one by an identity that is looked up later: neither says that the file is the download's.
- A cancel deletes a work folder only if its marker, read once no worker has the download, proves that nothing was moved out of it (`CancelledFiles`). `cancel` reads it without a lock, so it acts only if the job is still the one it read it for, and otherwise looks again; `finish` reads it before it settles a cancelled job. A published download keeps its recovery for the Library, and one whose marker says `Publishing` or cannot be read becomes `Failed` with `NOT_CANCELLED` and can be tried again. Removing a download from the list still deletes its work folder. A cancel belongs to the attempt it was pressed for and does nothing to a later one.
- A worker starts its tool only while its job is active and names the work folder that this worker prepared (`Running::may_start`). One whose download was cancelled meanwhile, and maybe tried again, or removed ends without running anything. The cancel could not ask it, and may not have known the folder. So `finish` records it, also when `prepare` failed after opening it. A job has one worker at a time: `WorkerSlot` is its claim in `live_jobs`, and gives it up once, before the worker pumps.
- A work folder is deleted, and its record dropped, only when nothing can use it any more (`in_use`, asked by `cleanup_now`): the download cannot go on in that attempt, and no worker has been given it. An attempt that was cancelled, removed or completed never runs again, so that answer is final, and a cleanup that ends late cannot drop the record of a folder that is there again. Otherwise the record stays. A worker deletes what it leaves, and what others recorded meanwhile, after it has given up its claim (`clean_up_after`).
- Try Again on a cancelled job that still owes its cleanup records that on a blocking thread first (`retry_once_recorded`). `AppState::retrying` holds that press meanwhile, by a token of its own: pausing, cancelling, removing and the end of quitting take it out while they hold `running`, and then no new attempt begins, also when a later press has taken its place. `queue_again` never queues a job that still owes its cleanup.
- A tool is created suspended and let run by one `ResumeThread` after it is in its job. A previous count of 1 is the normal case. More than 1 means that another program suspended it too, as those do that load code into every new process (Windhawk): Claws waits up to 500 ms for that program to let go and never does so in its place. It waits without `running` or `probes`, so stopping the tool, or another one, does not wait too. Everything else (it was running already, it has a second thread, a call failed, it is still suspended) is refused, and the tool is ended.
- `OwnedChild::wait` and `kill` succeed only when the tool's job is empty, and fail after 4 s otherwise. A failure means that something may still be running and use the files: stop reading its output, publish nothing and delete nothing. A download's work folder is then quarantined (`AppState::quarantined`) until Claws starts again: `prepare` refuses to use it and `cleanup_now` to delete it, and those two are the only ways to do either, whatever the user presses and also while quitting. `cleanup.json` still remembers a cancelled one, and the next start deletes it. A wallpaper export's helpers pass the failure on as `Unsettled` (never as "no", and never into a cache), which ends the export. `Run` keeps every tool it registered until that is gone (`Run::settled`): meanwhile the unfinished file is neither saved nor deleted and no other export starts. The next export, or the next start, removes the file. Whoever starts a tool checks `shutting_down` again when it registers it, because closing may have begun meanwhile.
- The window is borderless with its own traffic lights. tao still gives it `WS_SYSMENU`, and the glass/Acrylic/Mica frame extension (`window::apply_backdrop`) makes DWM paint Windows' own minimize/restore/close glyphs over the top-right corner when the window is maximized. `window::hide_system_buttons` removes `WS_SYSMENU` through a subclass that edits every `WM_STYLECHANGING`, because tao rewrites the style whenever a window flag changes. Alt+Space and the taskbar's system menu are the cost; snap, Win+Arrow, minimize and maximize still work. Do not extend the frame again without checking a maximized window.
- The sidebar shows the installed build: `package.json` `buildName` (for example `1.0.9b`) is compiled in by `vite.config.ts` and shown when it starts with the version the running app reports (`1.0.9`). Update `buildName` with each named installer; the version files stay semver.
- Keep size preview, admission and processing policy consistent. Processing monitoring is best effort; a preview is not a reservation or a strict gate before every FFmpeg launch.
- yt-dlp calls include `--encoding utf-8`; environment variables alone did not preserve printed Unicode paths on Windows.
- A Spotify URL identifies a song, not downloadable Spotify audio. Preserve explicit user selection, fresh same-video audio evidence, canonical YouTube sources and separate persistent provenance. Maintain HTTP allowlists, body/redirect/time limits and inert metadata parsing.
- Outgoing drag uses a Library ID and verified file location, never a frontend-supplied path. Shell/OLE work runs on a dedicated STA worker; an unresponsive receiver cannot safely be forcibly terminated.
- Preserve the four bundled Polaris weights and font license. Keep fingerprinted assets and the private font alias; do not restore a `local()` font fallback.
- The desktop supplies the glass background. Follow the existing material tokens, focus behavior and reduced-motion/transparency rules rather than adding a background image or decorative effects.
- **Wallpaper Engine exports.** The Steam library is the only source; Claws never writes into a Steam or Wallpaper Engine folder and never changes Wallpaper Engine's settings. One export runs at a time (`RunGuard`). Output is written to `.claws-wallpaper-<uuid>.partial` in the download folder, published without overwriting (`publish_media`, `save_project`) and removed on cancel and on every error; startup sweeps stale partials. Settings keep `workshopSpeeds` (conversion speeds by `mp4-2160` style key): optional, written only by the backend (`save_settings` keeps the stored value), schema stays 2.
- **The export progress contract.** The backend sends `workshop-progress` events `{ url, stage, done, total, unit, etaMs, approximate, elapsedMs, bytes }` (stages `checking, opening, loading, recording, finishing, copying, converting, zipping`; units `seconds` or `bytes`) through `export_progress::Tracker`: at most four a second plus every change of stage, `done` never back within a stage, and a number only when it can be backed (copy and zip time left from the 3 s rate held between half and twice the stage average after 1 s; conversion time left from FFmpeg's speed after 3 s; recording counted by the clock with an approximate time left, held 0.2 s short of the end). `download_wallpaper` ends in `WallpaperOutcome::Saved { filename, path, elapsedMs, stages, note }`. The interface's `barFraction` never shows more than 99% while running; 100% is `Saved`. `estimate_wallpaper_export` answers `{ seconds, approximate, bytes }` with `seconds: null` until a conversion has been measured.
- **Recording runs Wallpaper Engine only after Windows verifies its signature** (`workshop_record::find_engine`, signer exactly `Skutta Software GmbH`, a regular file found through `libraryfolders.vdf` and `appmanifest_431960.acf`). The window is found by exact title and by the program that owns it, made borderless, placed beyond every monitor, kept out of the taskbar, never activated or minimised, and closed from `WindowGuard`'s drop on every exit; `Run.window` lets `downloader::shutdown` close it. The client size is checked with `GetClientRect` and a mismatch fails before FFmpeg starts: a recording is never stretched. A scene that moves but records without change is a failure.
- **Untrusted Wallpaper Engine input is bounded.** `scene.pkg`: version string at most 32 bytes, at most 100,000 entries, names at most 1 KB, every offset and length inside the file, `scene.json` at most 4 MB, texture headers only. `project.json` at most 64 KB; VDF and ACF files at most 16 MB. Wallpaper Engine renders scene scripts and web wallpapers during recording; application wallpapers are never run. Steam's folders are only read.
- **Item state** (`steam::locate_item`): installed, downloading (bytes on disk against Valve's size) or update pending (Valve's `time_updated` newer than the ACF's), from `appworkshop_431960.acf` and the downloads folder. Item-specific `NeedsUpdate` and `NeedsDownload` entries are treated as hints. Global ACF flags do not identify an item and cannot by themselves prove that this item is downloading.
- The SteamCMD folder an earlier Claws installed is offered for removal in Settings and removed only after confirmation, never if it holds a link or junction, and never anything outside `<tools folder>\steamcmd`. Old settings files with the removed Steam fields load and drop them.

## Build and checks

Run from the repository root:

```powershell
npm ci
npm run test:fonts
npm run test:spotify
npm run test:logic
npm run test:queue
npm run test:motion
python scripts/test_font_metrics.py
npm run build
cargo build --locked --manifest-path src-tauri/Cargo.toml --features test-tools --bin claws-fixture-tool
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets --features test-tools -- -D warnings
git diff --check
```

`npm run dev` uses labelled synthetic data when no native backend is present; open it with `?setup=fresh` to see first-run setup with sample installs. `npm run tauri dev` runs the native app and can access its profile; isolate data before testing lifecycle actions. Native fixture tests use disposable data. Real-tool fixture tests require Python, yt-dlp and, where applicable, FFmpeg/ffprobe; see `CLAWS_TEST_YTDLP` and `CLAWS_TEST_FFMPEG_DIR` in `download_tests.rs`. The three live Spotify tests are opt-in and are not exercised by the default suite.

Repository-wide `cargo fmt --check` has pre-existing drift. Keep unrelated formatting out of focused edits.

For an authorized installer build, synchronize `package.json`, `package-lock.json` (root and package entries), `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock` and `src-tauri/tauri.conf.json`, then run `npm run tauri build -- --bundles nsis`. Output is under `src-tauri/target/release/bundle/nsis/`. Record the source commit or snapshot, installer hash, extracted version and embedded asset checks in `releases/`. GitHub Releases normally carry the installer and checksum. When asked for a build on `main`, add the named installer and checksum to `installers/` explicitly. Keep every tracked installer immutable.

`.github/workflows/ci.yml` runs the frontend tests, the build, the backend tests and Clippy on `windows-latest` for every push and pull request. Tests that need a real yt-dlp or FFmpeg skip there, so run them locally before a release.

## Development tools

- `node scripts/dev/spotify-bench.mjs --out .test-build/spotify-bench/report.json` drives the actual frontend with synthetic IPC in an isolated headless Edge profile. Queue, batch and motion benchmarks use the same approach.
- `node scripts/dev/shell-bench.mjs --browser <chromium exe> --out file.json` measures navigation, the sidebar toggle, Library card movement and the lookup skeleton, with the sample queue and with 500 more rows. The benches default to Edge's usual path; pass `--browser` when it is elsewhere.
- `scripts/dev/download-fixtures.py` supplies controlled localhost transfer faults. `download-bench.mjs` measures integrity and transfer behavior; `processing-bench.mjs` measures processing. Raw evidence is in `docs/performance/`.
- `scripts/dev/phases.mjs <yt-dlp> <info.json> <outdir> [args]` times transfer and processing phases.
- `npx tauri dev --config scripts/dev/debug-config.json` enables the local WebView2 debugging port; that overlay does not isolate the production profile. Supply a separate test identifier/profile and output before native lifecycle tests. `node scripts/dev/cdp.mjs eval`, `wait` and `shot` control the view; inspect script arguments before use. A minimized renderer can throttle screenshots.
- `scripts/dev/glass-shot.ps1 -Out image.png` captures the native DWM composite and rejects overlapping windows. Preserve that guard when checking transparency. `blur-probe.ps1` tests DWM independently of Tauri.
- `owned_process::tests::what_other_programs_do_to_new_tools` measures how often another program suspends a new tool: run it by name with `--ignored --nocapture` and `CLAWS_STARTS=1500`. `CLAWS_START_JOB=1` puts all of it in one more job, `CLAWS_START_TOOL` names another copy of the fixture tool (such programs often leave some folders alone). A refused start prints `START REFUSED` with everything known about it, in every test run.
- Stop only test processes and clean only test-owned data. Do not clean the owner's Downloads or Library to reset a test.
- Opt-in live tests for Wallpaper Engine (each skips unless its variable is set; all write only to temporary folders and open and close only their own pop-out window): `CLAWS_TEST_LIBRARY_VIDEO=<ids;ids>` (copy of real library videos, with how well the time left predicts it), `CLAWS_TEST_SCENES=all|<ids>` (reads real `scene.pkg` files), `CLAWS_TEST_WALLPAPER_ENGINE=<id>` (3 s recording), `CLAWS_TEST_WALLPAPER_ENGINE_PNG=<id>`, `CLAWS_TEST_WALLPAPER_ENGINE_4K=<id>`, `CLAWS_TEST_WALLPAPER_ENGINE_CANCEL=<id>` (cancel while opening, loading, recording and like a shutdown) and `CLAWS_TEST_EXPORT="id;format;length;height;fps|..."` (the whole export, with Valve's public API). `node scripts/dev/workshop-shots.mjs <outDir>` photographs every tracker state from the dev mock in headless Chrome (start `npm run dev` first).

## Manual acceptance

Use disposable output and profiles. For native drag, keep the original Library file and verify its bytes after each case:

1. Copy from Library and completed Queue rows into Explorer; test an existing destination name without altering the source.
2. Import into an editor; record editor/version/container/codec and actual import separately from an OLE drop result.
3. Exercise Escape, self-drop, quick release and missing-file errors; repeat a drag and normal UI actions afterward.
4. Check Unicode, spaces, long paths, UNC/network locations and unavailable shares; the UI must remain responsive.
5. Check swapped primary buttons, receiver dialogs, keyboard reveal, touch/pen and thumbnail non-drag behavior.
6. Exercise a stalled receiver on supported Windows versions without starting unlimited workers or forcibly terminating COM calls.

Not yet exercised against a real download: SponsorBlock marking and removal, chapters in the saved file, and a playlist folder end to end (yt-dlp accepts the arguments and the prefixed template in a simulated run).

Other outstanding acceptance: clean install/upgrade, native reduced-motion behavior, real WebView2/OS-IME editing, real Spotify share links, live selected-source failures and constrained-disk processing. See [current status](CURRENT_DEVELOPMENT_STATUS.md) for scope and [Spotify verification](spotify-track-matching-verification.md) for the existing evidence.

## Deferred: dropping a link onto the window

Not built. Read from the code, not measured: the window is created with Tauri's native drag-and-drop handler, which on Windows replaces HTML5 drop events in the WebView and reports only dropped file paths, not a dragged link's text. Accepting dropped links would mean turning that handler off (`dragDropEnabled: false`), and `file_drag.rs` relies on its `DragDrop` event (`note_window_drop`) to tell a drag that began in Claws and ended on it from an export. That change cannot be accepted without the outgoing-drag manual acceptance list above, which needs a real desktop session. Paste (Ctrl+V anywhere) and Quick Open cover the same need today.

## Documentation maintenance

Use [the documentation index](README.md). Keep current guidance here, verification in the owning report and per-build provenance in release records. Dated plans/reviews are historical specifications, not competing task lists. Do not append another session transcript or repeat old release/test totals in this file.
