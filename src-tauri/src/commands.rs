use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::{Manager, State};

use crate::{AppHandle, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

use crate::desktop;
use crate::downloader::{self, DownloadOptions, EnqueueItem, Job, JobsAdded};
use crate::links::{self, CachedLink};
use crate::error::{AppError, Result};
use crate::estimate::{self, DownloadEstimate};
use crate::file_drag;
use crate::history::{self, HistoryItem, KeptReveal, RepairReport};
use crate::history_mutation;
use crate::probe::{self, ProbeResult};
use crate::settings::Settings;
use crate::state::AppState;
use crate::store;
use crate::tools::{self, ToolsStatus};
use crate::window;

/// Tool versions are fetched separately: checking them spawns processes, and the first
/// frame must not wait for that.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bootstrap {
    pub settings: Settings,
    pub jobs: Vec<Job>,
    pub queue_watermark: u64,
    pub queue_save_status: crate::queue_writer::QueueSaveStatus,
    pub history: Vec<HistoryItem>,
    /// Startup problems to show once (damaged data files, no desktop blur).
    pub notices: Vec<String>,
}

#[tauri::command]
pub fn bootstrap(state: State<'_, AppState>) -> Bootstrap {
    let queue = downloader::queue_view_snapshot(&state);
    let queue_save_status = state.queue_writer.save_status();
    Bootstrap {
        settings: state.settings.lock().unwrap().clone(),
        jobs: queue.jobs,
        queue_watermark: queue.watermark,
        queue_save_status,
        history: state.history.lock().unwrap().clone(),
        notices: std::mem::take(&mut *state.notices.lock().unwrap()),
    }
}

#[tauri::command]
pub fn queue_view_snapshot(state: State<'_, AppState>) -> downloader::QueueViewSnapshot {
    downloader::queue_view_snapshot(&state)
}

/// Ctrl+Q: really quit, through the shutdown path.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
pub fn app_ready(app: AppHandle, window: WebviewWindow, state: State<'_, AppState>) {
    // The window is listening for notices now; show what startup recovery found meanwhile.
    crate::history_mutation::release_notices(&app);
    // Opened at login: stay in the notification area until the user asks for Claws.
    if !state.start_hidden.load(std::sync::atomic::Ordering::SeqCst) {
        let _ = window.show();
    }
}

#[tauri::command]
pub async fn probe_url(app: AppHandle, url: String) -> Result<ProbeResult> {
    probe::probe(&app, &url).await
}

#[tauri::command]
pub async fn resolve_spotify_track(app: AppHandle, url: String) -> std::result::Result<crate::spotify::SpotifyResolution, crate::spotify::SpotifyLookupError> {
    crate::spotify::resolve(&app, &url).await
}

#[tauri::command]
pub async fn search_spotify_matches(app: AppHandle, track: crate::spotify::SpotifyTrack, query: String) -> Result<Vec<crate::spotify_match::YouTubeCandidate>> {
    crate::spotify_match::search(&app, track, &query).await
}

/// A size and free-space preview for one item with these options. Display only: the
/// download still checks the actual free space when it starts.
#[tauri::command]
pub async fn estimate_download(
    app: AppHandle,
    url: String,
    playlist_index: Option<u32>,
    options: DownloadOptions,
) -> Result<DownloadEstimate> {
    estimate::estimate(&app, &url, playlist_index, options).await
}

#[tauri::command]
pub fn cached_link(app: AppHandle, url: String) -> Option<CachedLink> {
    links::lookup(&app, &url)
}

/// `source` is the link the user looked up; its details go into the link cache.
#[tauri::command]
pub fn enqueue(
    app: AppHandle,
    items: Vec<EnqueueItem>,
    options: DownloadOptions,
    source: Option<String>,
) -> Result<JobsAdded> {
    let jobs = downloader::enqueue(&app, items, options)?;
    if let Some(source) = source {
        links::remember_download(&app, &source);
    }
    Ok(jobs)
}

#[tauri::command]
pub fn pause_job(app: AppHandle, id: String) {
    downloader::pause(&app, &id);
}

#[tauri::command]
pub fn resume_job(app: AppHandle, id: String) {
    downloader::resume(&app, &id);
}

#[tauri::command]
pub fn cancel_job(app: AppHandle, id: String) {
    downloader::cancel(&app, &id);
}

#[tauri::command]
pub fn pause_all(app: AppHandle) -> usize {
    downloader::pause_all(&app)
}

#[tauri::command]
pub fn resume_all(app: AppHandle) -> usize {
    downloader::resume_all(&app)
}

#[tauri::command]
pub fn retry_failed(app: AppHandle) -> usize {
    downloader::retry_failed(&app)
}

#[tauri::command]
pub fn prioritize_job(app: AppHandle, id: String) {
    downloader::prioritize(&app, &id);
}

#[tauri::command]
pub fn remove_job(app: AppHandle, id: String) -> Result<()> {
    downloader::remove(&app, &id)
}

#[tauri::command]
pub fn clear_finished(app: AppHandle) {
    downloader::clear_finished(&app);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSettings {
    pub settings: Settings,
    /// Saved fine, but something did not take effect (such as the desktop blur).
    pub warning: Option<String>,
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, window: WebviewWindow, settings: Settings) -> Result<SavedSettings> {
    let settings = persist_settings(&app, settings).await?;
    downloader::pump(&app);
    let handle = app.clone();
    let warning = apply_current_settings(&app, move |current| {
        window::apply_theme(&window, &current.theme);
        let warnings: Vec<String> = [
            window::apply_backdrop(&window, &current.backdrop).err(),
            desktop::apply(&handle, current),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!warnings.is_empty()).then(|| warnings.join(" "))
    })
    .await;
    Ok(SavedSettings { settings, warning })
}

/// Checks the settings, saves them and puts them in force. All of it runs on a blocking
/// thread: the save waits for every other JSON write and for the disk, and a cookies file
/// can be on a slow network drive.
pub(crate) async fn persist_settings(app: &AppHandle, mut settings: Settings) -> Result<Settings> {
    let app = app.clone();
    let saving = SettingsSave::begin(&app)?;
    let saved = tokio::task::spawn_blocking(move || {
        let _saving = saving;
        // The interface always edits current-format settings.
        settings.schema_version = crate::settings::SETTINGS_SCHEMA;
        settings.validate()?;
        let state = app.state::<AppState>();
        // The remembered conversion speeds are the backend's own: a save from a window that
        // read them earlier must not bring back an older measurement.
        store::save_transaction(&state.settings_path(), || {
            settings.workshop_speeds = state.settings.lock().unwrap().workshop_speeds.clone();
            Ok(settings)
        }, |next| *state.settings.lock().unwrap() = next.clone())
    })
    .await;
    saved.map_err(|e| AppError::msg(format!("Claws could not save your settings ({e}).")))?
}

/// Runs `effects` on the main thread, which owns the window, the tray icon and the shortcut,
/// and returns what could not be applied. They get the settings in force at that moment, not
/// the ones the caller saved: if saves ever overlap, the last effects to run still match the
/// last save. No lock is held while they run, and no thread waits for them.
pub(crate) async fn apply_current_settings(
    app: &AppHandle,
    effects: impl FnOnce(&Settings) -> Option<String> + Send + 'static,
) -> Option<String> {
    let (done, applied) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let current = handle.state::<AppState>().settings.lock().unwrap().clone();
        let _ = done.send(effects(&current));
    })
    .ok()?;
    // Dropped unrun only when Claws is quitting.
    applied.await.ok().flatten()
}

/// A settings save that has begun; quitting waits for it (bounded). None begins after that.
pub(crate) struct SettingsSave(AppHandle);

impl SettingsSave {
    pub(crate) fn begin(app: &AppHandle) -> Result<Self> {
        let state = app.state::<AppState>();
        state.settings_saves.fetch_add(1, Ordering::SeqCst);
        let saving = Self(app.clone());
        // Looked at once it counts: quitting either waits for this save or has it refused here.
        if state.shutting_down.load(Ordering::SeqCst) {
            return Err(AppError::msg("Claws is closing."));
        }
        Ok(saving)
    }
}

impl Drop for SettingsSave {
    fn drop(&mut self) {
        self.0.state::<AppState>().settings_saves.fetch_sub(1, Ordering::SeqCst);
    }
}

#[tauri::command]
pub fn list_history(state: State<'_, AppState>) -> Vec<HistoryItem> {
    state.history.lock().unwrap().clone()
}

fn history_item(state: &AppState, id: &str) -> Result<HistoryItem> {
    state
        .history
        .lock()
        .unwrap()
        .iter()
        .find(|h| h.id == id)
        .cloned()
        .ok_or_else(|| AppError::msg("That download is no longer in the library."))
}

/// Only paths the app itself recorded can be opened, never one supplied by the UI.
fn recorded_path(item: &HistoryItem) -> Result<String> {
    let path = item
        .file_path
        .clone()
        .ok_or_else(|| AppError::msg("The file location was not recorded."))?;
    if !std::path::Path::new(&path).exists() {
        return Err(AppError::msg("The file has been moved or deleted."));
    }
    Ok(path)
}

#[tauri::command]
pub fn open_download(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<()> {
    let path = recorded_path(&history_item(&state, &id)?)?;
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| AppError::msg(e.to_string()))
}

#[tauri::command]
pub fn reveal_download(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<()> {
    let path = recorded_path(&history_item(&state, &id)?)?;
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| AppError::msg(e.to_string()))
}

/// Shows the side files a download kept in its work folder because their names were taken.
/// The page sends the id; the folder comes from the Library entry's saved record, resolved
/// through the verified work folder. The answer tells a shown file from a folder that is
/// offline, gone or not provably this download's.
#[tauri::command]
pub async fn show_kept_files(app: AppHandle, id: String) -> Result<KeptReveal> {
    let item = history_item(&app.state::<AppState>(), &id)?;
    let (reveal, file) = tauri::async_runtime::spawn_blocking(move || history::reveal_plan(&item)).await??;
    if let Some(file) = file {
        app.opener().reveal_item_in_dir(file).map_err(|e| AppError::msg(e.to_string()))?;
    }
    Ok(reveal)
}

/// Looks again for kept side files of older downloads, in the folders that could not be read
/// before as well as the rest.
#[tauri::command]
pub async fn repair_kept_files(app: AppHandle) -> Result<RepairReport> {
    Ok(tauri::async_runtime::spawn_blocking(move || history::repair_kept_files(&app)).await?)
}

#[tauri::command]
pub fn kept_files_report(app: AppHandle) -> RepairReport {
    history::last_repair(&app)
}

/// Starts Windows' copy-only file drag of a Library file (see file_drag). The page sends
/// the id; the path comes from the Library entry only.
#[tauri::command]
pub async fn drag_download(app: AppHandle, window: WebviewWindow, id: String) -> Result<file_drag::DragOutcome> {
    // The lock covers reading the entry only: no file-system access and no await under it.
    let recorded = {
        let state = app.state::<AppState>();
        let history = state.history.lock().unwrap();
        file_drag::recorded_location(&history, &id)?
    };
    // Off the async workers: a network location can take a while to answer.
    let path = tauri::async_runtime::spawn_blocking(move || file_drag::draggable_file(&recorded)).await??;
    file_drag::start(&app, window, path).await
}

fn saved_wallpaper_location(saved: &[std::path::PathBuf], path: &str) -> Result<std::path::PathBuf> {
    saved.iter().find(|saved| saved.as_os_str() == std::ffi::OsStr::new(path)).cloned()
        .ok_or_else(|| AppError::msg("That wallpaper export is no longer available in this session."))
}

#[tauri::command]
pub fn reveal_wallpaper(app: AppHandle, state: State<'_, AppState>, path: String) -> Result<()> {
    let path = saved_wallpaper_location(&state.wallpaper_results.lock().unwrap(), &path)?;
    app.opener().reveal_item_in_dir(path).map_err(|e| AppError::msg(e.to_string()))
}

#[tauri::command]
pub async fn drag_wallpaper(app: AppHandle, window: WebviewWindow, path: String) -> Result<file_drag::DragOutcome> {
    let recorded = saved_wallpaper_location(&app.state::<AppState>().wallpaper_results.lock().unwrap(), &path)?;
    let path = tauri::async_runtime::spawn_blocking(move || file_drag::draggable_file(&recorded)).await??;
    file_drag::start(&app, window, path).await
}

#[cfg(test)]
mod wallpaper_result_tests {
    use super::*;
    #[test]
    fn only_the_saved_path_is_authorized_for_result_actions() {
        let saved = vec![std::path::PathBuf::from(r"C:\old-folder\wallpaper.mp4")];
        assert_eq!(saved_wallpaper_location(&saved, r"C:\old-folder\wallpaper.mp4").unwrap(), saved[0]);
        assert!(saved_wallpaper_location(&saved, r"C:\new-folder\wallpaper.mp4").is_err());
    }
}

#[tauri::command]
pub fn open_output_dir(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    let dir = state.settings.lock().unwrap().output_dir.clone();
    std::fs::create_dir_all(&dir)?;
    app.opener()
        .open_path(dir, None::<&str>)
        .map_err(|e| AppError::msg(e.to_string()))
}

/// Off the main thread: deleting a file may hash it, and the Library is saved to disk.
#[tauri::command]
pub async fn delete_history(app: AppHandle, id: String, delete_file: bool) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || history_mutation::delete_entry(&app, &id, delete_file)).await?
}

#[tauri::command]
pub async fn clear_history(app: AppHandle) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || history_mutation::clear(&app)).await?
}

#[tauri::command]
pub async fn tools_status(app: AppHandle) -> Result<ToolsStatus> {
    Ok(tools::status(&app).await)
}

#[tauri::command]
pub async fn install_ytdlp(app: AppHandle) -> Result<ToolsStatus> {
    tools::install_ytdlp(&app).await?;
    Ok(tools::status(&app).await)
}

#[tauri::command]
pub async fn update_ytdlp(app: AppHandle) -> Result<ToolsStatus> {
    let latest = tools::latest_ytdlp_version(&app).await?;
    let mut status = tools::status(&app).await;
    let current = status.ytdlp.as_ref().map(|t| t.version.clone());
    // Reinstall when outdated, when yt-dlp comes from PATH, or when the managed copy is
    // the slower single-file build older versions of Claws installed.
    let fast_build = status.ytdlp.as_ref().is_some_and(|t| t.managed && t.fast_start);
    if current.as_deref() != Some(latest.as_str()) || !fast_build {
        tools::install_ytdlp(&app).await?;
        status = tools::status(&app).await;
    }
    status.latest_ytdlp = Some(latest);
    Ok(status)
}

#[tauri::command]
pub async fn install_ffmpeg(app: AppHandle) -> Result<ToolsStatus> {
    tools::install_ffmpeg(&app).await?;
    Ok(tools::status(&app).await)
}

#[tauri::command]
pub async fn install_deno(app: AppHandle) -> Result<ToolsStatus> {
    tools::install_deno(&app).await?;
    Ok(tools::status(&app).await)
}

/// The URL is fixed here rather than taken from the UI, so this can only open the Salted
/// Flutters Polaris project page.
#[tauri::command]
pub fn open_font_page(app: AppHandle) -> Result<()> {
    app.opener()
        .open_url("https://github.com/ppolkadot/Salted-Flutters-Polaris", None::<&str>)
        .map_err(|e| AppError::msg(e.to_string()))
}

#[tauri::command]
pub fn default_output_dir(app: AppHandle) -> Result<String> {
    let base = app
        .path()
        .download_dir()
        .map_err(|e| AppError::msg(e.to_string()))?;
    Ok(base.join("Claws").to_string_lossy().into_owned())
}
