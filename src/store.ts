import type { ManagedTool } from "./setup";
import {
  api,
  errorMessage,
  type DownloadMode,
  type DownloadOptions,
  type EnqueueItem,
  type HistoryItem,
  type Job,
  type JobEvent,
  type JobRemoved,
  type JobsAdded,
  type ProbeResult,
  type Settings,
  type ToolProgress,
  type SponsorBlockMode,
  type ToolsStatus,
  type TranscriptFormat,
  type VideoPreset,
} from "./api";
import type { RunSnapshot } from "./download-estimates";
import { LinkBatch, type ParsedInput } from "./download-input";
import { PreviewMemory } from "./preview-session";
import { isSpotifyInput, type SpotifyMatchSnapshot } from "./spotify-match";
import { isWorkshopLink } from "./workshop-link";
import type { WorkshopSession } from "./workshop-session";
import { EVENT_SCHEMA, JobTable, QueueSaveState, QueueSnapshotStage, type QueueSaveStatus, type QueueSnapshot } from "./queue-events";
import type { LibraryKind, LibraryOrder } from "./library-search";

export type Route = "download" | "queue" | "library" | "settings";

/** The choices shared by every link in a batch. Batches have no subtitle choices. */
export interface BatchChoices {
  mode: "video" | "audio";
  maxHeight: number | null;
  videoPreset: VideoPreset;
  audioFormat: string;
}

/** One item whose download size is estimated, with the choices it was asked for. */
export interface EstimateItem {
  url: string;
  playlistIndex: number | null;
  options: DownloadOptions;
}

/** The choices made over one link's details, as plain data (the sets the view uses are arrays). */
export interface PreviewChoices {
  mode: DownloadMode;
  height: number | null;
  videoPreset: VideoPreset;
  audioFormat: string;
  subs: string[];
  embedSubs: boolean;
  fastSave: boolean;
  caption: string | null;
  transcriptFormat: TranscriptFormat;
  /** Absent in sessions kept before these choices existed: off, sponsor only, no folder. */
  sponsorblock?: SponsorBlockMode;
  sponsorCategories?: string[];
  playlistFolder?: boolean;
}

/** Several links pasted at once, being looked up or waiting to be added to the queue. */
export interface BatchSession {
  /** The submitted text's parse, kept for its skipped lines and repeats. */
  parsed: ParsedInput;
  choices: BatchChoices;
  /**
   * The batch's finished estimate run, saved while another view is open and taken back once
   * when the Download view returns. Never a run still going.
   */
  estimate: RunSnapshot<EstimateItem> | null;
}

type Topic =
  | "route"
  /** The list's structure changed: jobs were added or removed. */
  | "jobs"
  /** One known job changed (detail: the job). */
  | "job"
  /** A job's status changed, or jobs were added or removed: counts may differ. */
  | "jobStatus"
  | "queueSave"
  | "queueSnapshot"
  | "queueSync"
  | "history"
  | "settings"
  /** A save was rejected and some fields went back to their saved values. */
  | "settingsReverted"
  /** A link was pasted somewhere in the window; see `takePastedLink`. */
  | "paste"
  /** Quick Open without a link: put the cursor in the link field. */
  | "focusLink"
  | "tools"
  | "toolProgress"
  /** The Wallpaper Engine export changed (progress, finished); the taskbar follows it. */
  | "workshop"
  /** A batch of links started or was cleared; see `store.batch`. */
  | "batch"
  /** One row of the batch changed (detail: the row). */
  | "batchRow"
  | "spotifyMatch";

const sameValue = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
type Listener = (detail?: unknown) => void;

const defaultSettings: Settings = {
  schemaVersion: 2,
  outputDir: "",
  filenameTemplate: "%(title).150B [%(id)s].%(ext)s",
  cookieSource: { kind: "none", value: "" },
  theme: "system",
  glassIntensity: 70,
  backdrop: "glass",
  maxConcurrent: 3,
  maxProcessing: 2,
  speedLimitKib: 0,
  notifyWhenDone: true,
  embedMetadata: true,
  quickOpenShortcut: "ctrl+alt+d",
  keepRunning: true,
  openAtLogin: false,
  audioSelection: "preferMatching",
};

class Store {
  route: Route = "download";
  settings: Settings = defaultSettings;
  /** The download list, kept in creation order from revisioned events. */
  readonly jobs = new JobTable<Job>();
  readonly queueSave = new QueueSaveState();
  private readonly queueStage = new QueueSnapshotStage();
  private queueRefreshScheduled = false;

  get queueRefreshing() {
    return this.queueStage.waiting;
  }
  history: HistoryItem[] = [];
  tools: ToolsStatus = { ytdlp: null, ffmpeg: null, deno: null, latestYtdlp: null, jsRuntime: null };
  /** "Not Now" on the setup panel: optional tools are not offered again until the next launch. */
  setupDismissed = false;
  libraryKind: LibraryKind = "all";
  libraryOrder: LibraryOrder = "date";
  toolProgress: Partial<Record<ManagedTool, ToolProgress>> = {};
  toolBusy: Partial<Record<ManagedTool, boolean>> = {};
  toolError: Partial<Record<ManagedTool, string>> = {};

  /** False until the first tool check returns; until then "not installed" is unknown. */
  toolsKnown = false;
  private toolsReadyResolve!: () => void;
  /** Resolves once the first tool check has returned. */
  toolsReady: Promise<void> = new Promise((resolve) => (this.toolsReadyResolve = resolve));

  private listeners = new Map<Topic, Set<Listener>>();
  private saveTimer: number | undefined;

  // Every edit bumps `revision`; saves run one at a time on `saveChain`, and a response
  // is only adopted if nothing was edited since, so an older save never wins.
  /** The last settings the backend accepted. */
  private confirmed: Settings = defaultSettings;
  private revision = 0;
  private sentRevision = 0;
  private saveChain: Promise<void> = Promise.resolve();
  private onSaveError: (message: string) => void = () => undefined;
  private lastWarning: string | null = null;

  private pastedLink: string | null = null;

  /**
   * The single link being worked on in the Download view: its details, choices and estimates,
   * kept while Queue or Settings is open. Replaced by another link or a batch, and ended when the
   * link is added to the queue (preview-session.ts).
   */
  readonly previews = new PreviewMemory<ProbeResult, PreviewChoices, EstimateItem>();
  spotifyMatch: { snapshot: SpotifyMatchSnapshot; audioFormat: string; fastSave: boolean; sessionId: string; enqueuePending: boolean } | null = null;

  /**
   * The current batch. It lives here, not in the Download view, so its lookups carry on
   * and its rows stay while another view is open. One scheduler for every batch, so
   * lookups still running from a replaced batch count towards its limit of three.
   */
  batch: BatchSession | null = null;
  /**
   * The Wallpaper Engine item last opened on Download, with its export. Kept while the user
   * is elsewhere, so a running export is shown again on return.
   */
  workshop: WorkshopSession | null = null;
  /** Download showed the Workshop item when it was left. */
  workshopShown = false;
  workshopRequested = false;
  readonly links = new LinkBatch<ProbeResult>(async (url) => {
    if (isSpotifyInput(url)) {
      throw new Error("Open this Spotify track individually to choose and review a YouTube match. Spotify albums and playlists aren't supported yet.");
    }
    if (isWorkshopLink(url)) {
      throw new Error("Open this Workshop link on its own to download the wallpaper.");
    }
    return api.probe(url);
  }, {
    onRow: (row) => this.emit("batchRow", row),
    describe: errorMessage,
  });

  on(topic: Topic, listener: Listener): () => void {
    let set = this.listeners.get(topic);
    if (!set) this.listeners.set(topic, (set = new Set()));
    set.add(listener);
    return () => set.delete(listener);
  }

  emit(topic: Topic, detail?: unknown) {
    this.listeners.get(topic)?.forEach((listener) => listener(detail));
  }

  /** In creation order. The same array until jobs are added or removed. */
  jobList(): Job[] {
    return this.jobs.list();
  }

  /** Finished or cancelled jobs, which Clear Finished would remove. */
  finishedCount(): number {
    let count = 0;
    for (const job of this.jobs.values()) {
      if (job.status === "completed" || job.status === "cancelled") count += 1;
    }
    return count;
  }

  activeCount(): number {
    let count = 0;
    for (const job of this.jobs.values()) {
      if (job.status === "queued" || job.status === "downloading" || job.status === "processing") {
        count += 1;
      }
    }
    return count;
  }

  go(route: Route) {
    if (route === this.route) return;
    this.route = route;
    this.emit("route");
  }

  async load() {
    const token = this.queueStage.begin();
    const data = await api.bootstrap();
    this.settings = data.settings;
    this.confirmed = data.settings;
    this.history = data.history;
    this.setQueueSaveStatus(data.queueSaveStatus);
    if (!this.installQueue({ schemaVersion: EVENT_SCHEMA, watermark: data.queueWatermark, jobs: data.jobs }, token)) {
      this.scheduleQueueRefresh();
    }
    return data.notices;
  }

  private installQueue(snapshot: QueueSnapshot<Job>, token: number): boolean {
    if (!snapshot || !this.queueStage.covers(token, snapshot.watermark) || !this.jobs.installSnapshot(snapshot, (job) => job.revision ?? 0)) return false;
    this.queueStage.observe(snapshot.watermark);
    const replay = this.queueStage.finish(token)!;
    // Seed completion/failure tracking before staged events reach notification code.
    this.emit("queueSnapshot");
    this.emit("jobs");
    this.emit("jobStatus");
    for (const apply of replay) apply();
    this.emit("queueSync");
    return true;
  }

  private scheduleQueueRefresh(delay = 0) {
    if (this.queueRefreshScheduled) return;
    this.queueRefreshScheduled = true;
    window.setTimeout(() => {
      const token = this.queueStage.begin();
      void api.queueViewSnapshot()
        .then((snapshot) => this.installQueue(snapshot, token))
        // Keep the last known view and wait for a new authoritative cut.
        .catch(() => false)
        .finally(() => {
          this.queueRefreshScheduled = false;
          if (this.queueStage.waiting) this.scheduleQueueRefresh(1000);
        });
    }, delay);
  }

  setQueueSaveStatus(status: QueueSaveStatus | undefined) {
    if (this.queueSave.accept(status)) this.emit("queueSave");
  }

  /** Checks the tools in the background; the first frame never waits for this. */
  async loadTools() {
    try {
      this.tools = await api.toolsStatus();
    } finally {
      this.toolsKnown = true;
      this.toolsReadyResolve();
      this.emit("tools");
    }
  }

  /** One job changed (a `job-update` event). Older or repeated revisions are ignored. */
  updateJob(event: JobEvent<Job>) {
    if (event?.schemaVersion !== EVENT_SCHEMA || typeof event.jobId !== "string" || event.jobId !== event.job?.id) return;
    this.queueStage.observe(event.revision);
    if (this.queueStage.hold(1, () => this.updateJob(event))) return;
    const change = this.jobs.apply(event);
    if (change.kind === "ignored") return;
    if (change.kind === "added") {
      this.emit("jobs");
      this.emit("jobStatus");
    } else {
      // Move to Top changes the order of the list, not just one row.
      if (change.moved) this.emit("jobs");
      if (change.statusChanged) this.emit("jobStatus");
    }
    this.emit("job", event.job);
  }

  /** Jobs added together: the `jobs-added` event, and the enqueue reply (the same batch). */
  addJobs(batch: JobsAdded<Job>) {
    if (batch?.schemaVersion !== EVENT_SCHEMA || !Array.isArray(batch.jobs) || batch.jobs.length === 0) return;
    for (const event of batch.jobs) {
      if (event?.schemaVersion === EVENT_SCHEMA && typeof event.jobId === "string" && event.jobId === event.job?.id) this.queueStage.observe(event.revision);
    }
    if (this.queueStage.hold(batch.jobs.length, () => this.addJobs(batch))) return;
    const result = this.jobs.applyBatch(batch);
    if (result.added.length > 0 || result.moved) this.emit("jobs");
    if (result.added.length > 0 || result.statusChanged) this.emit("jobStatus");
    for (const id of result.updated) this.emit("job", this.jobs.get(id));
  }

  /** Adds downloads to the queue, in call order, once any settings edit made before is saved:
   *  the backend saves settings off its main thread, so it no longer orders the two itself.
   *  If that save does not end (a drive that does not answer), nothing is added. */
  async enqueue(items: EnqueueItem[], options: DownloadOptions, source: string | null): Promise<JobsAdded<Job>> {
    let timer: number | undefined;
    const late = new Promise<never>((_, reject) => {
      timer = window.setTimeout(() => reject(new Error("Claws is still saving your settings, so nothing was added. Try again in a moment.")), 10_000);
    });
    try {
      await Promise.race([this.flushSettings(), late]);
    } finally {
      window.clearTimeout(timer);
    }
    return api.enqueue(items, options, source);
  }

  removeJob(event: JobRemoved) {
    if (event?.schemaVersion !== EVENT_SCHEMA || typeof event.jobId !== "string") return;
    this.queueStage.observe(event.revision);
    if (this.queueStage.hold(1, () => this.removeJob(event))) return;
    const removed = this.jobs.remove(event);
    if (this.jobs.needsSnapshot) {
      this.queueStage.begin();
      this.emit("queueSync");
      this.scheduleQueueRefresh();
    }
    if (!removed) return;
    this.emit("jobs");
    this.emit("jobStatus");
  }

  async refreshHistory() {
    this.history = await api.listHistory();
    this.emit("history");
  }

  /** Applies a settings change right away and saves it shortly after. */
  updateSettings(patch: Partial<Settings>, onError: (message: string) => void) {
    this.onSaveError = onError;
    this.settings = { ...this.settings, ...patch };
    this.revision += 1;
    this.emit("settings");
    window.clearTimeout(this.saveTimer);
    this.saveTimer = window.setTimeout(() => void this.flushSettings(), 350);
  }

  /** Saves any pending edit now. Resolves once every queued save has finished. */
  flushSettings(): Promise<void> {
    window.clearTimeout(this.saveTimer);
    this.saveTimer = undefined;
    this.saveChain = this.saveChain.then(() => this.saveOnce());
    return this.saveChain;
  }

  private async saveOnce() {
    if (this.sentRevision === this.revision) return; // nothing new since the last attempt
    const revision = this.revision;
    const sent = this.settings;
    this.sentRevision = revision;
    try {
      const result = await api.saveSettings(sent);
      this.confirmed = result.settings;
      // The backend's copy may be normalised (trimmed, clamped); take it only when
      // nothing was edited while this save was in flight.
      if (this.revision === revision) {
        this.settings = result.settings;
        this.emit("settings");
      }
      if (result.warning && result.warning !== this.lastWarning) this.onSaveError(result.warning);
      this.lastWarning = result.warning;
    } catch (error) {
      // Rejected: put back the fields this request changed, unless they were edited
      // again since (those edits go out with the next save).
      const reverted: Partial<Record<keyof Settings, unknown>> = {};
      for (const key of Object.keys(sent) as (keyof Settings)[]) {
        if (!sameValue(sent[key], this.confirmed[key]) && sameValue(this.settings[key], sent[key])) {
          reverted[key] = this.confirmed[key];
        }
      }
      if (Object.keys(reverted).length > 0) {
        this.settings = { ...this.settings, ...(reverted as Partial<Settings>) };
        this.emit("settings");
        this.emit("settingsReverted");
      }
      this.onSaveError(errorMessage(error));
    }
  }

  /** Replaces any batch with these links and starts looking them up (never downloading). */
  startBatch(parsed: ParsedInput) {
    this.spotifyMatch = null;
    this.previews.clear(); // the list replaces any single link's details
    this.batch = { parsed, choices: { mode: "video", maxHeight: null, videoPreset: "compatible", audioFormat: "mp3" }, estimate: null };
    this.links.start(parsed.links);
    this.emit("batch");
  }

  clearBatch() {
    if (!this.batch) return;
    this.links.clear();
    this.batch = null;
    this.emit("batch");
  }

  /** Sends a link, or a list of links, pasted anywhere to the Download view. */
  pasteLink(url: string) {
    this.pastedLink = url;
    if (this.route === "download") this.emit("paste");
    else this.go("download");
  }

  takePastedLink(): string | null {
    const url = this.pastedLink;
    this.pastedLink = null;
    return url;
  }

  dismissSetup() {
    this.setupDismissed = true;
    this.emit("tools");
  }

  setTools(tools: ToolsStatus) {
    this.tools = tools;
    this.emit("tools");
  }

  setToolProgress(progress: ToolProgress) {
    this.toolProgress[progress.tool] = progress;
    this.emit("toolProgress", progress);
  }

  /** Installs queue (the backend refuses a second one), so none is dropped. */
  runTool(tool: ManagedTool, action: () => Promise<ToolsStatus>, options: { quiet?: boolean } = {}): Promise<void> {
    if (this.toolPending.has(tool)) return this.toolChain;
    this.toolPending.add(tool);
    this.toolChain = this.toolChain.then(() => this.runToolNow(tool, action, options));
    return this.toolChain;
  }

  private toolChain: Promise<void> = Promise.resolve();
  private toolPending = new Set<ManagedTool>();

  private async runToolNow(tool: ManagedTool, action: () => Promise<ToolsStatus>, options: { quiet?: boolean }) {
    this.toolBusy[tool] = true;
    delete this.toolError[tool];
    delete this.toolProgress[tool];
    this.emit("tools");
    try {
      this.setTools(await action());
    } catch (error) {
      // A quiet run (the background migration) just tries again another time.
      if (!options.quiet) this.toolError[tool] = errorMessage(error);
    } finally {
      this.toolBusy[tool] = false;
      this.toolPending.delete(tool);
      delete this.toolProgress[tool];
      this.emit("tools");
    }
  }
}

export const store = new Store();
