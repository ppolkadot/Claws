//! The helper programs Claws starts for one operation (yt-dlp, FFmpeg, ffprobe), each held
//! together with everything it starts in turn.
//!
//! yt-dlp.exe is a launcher: the interpreter it starts, and the FFmpeg that one starts, do the
//! work. Every operation therefore gets a Windows Job Object of its own. Stopping the operation
//! stops that job, never a process id that Windows may have given to another program meanwhile,
//! and Windows ends the job itself once its only handle is gone, however Claws ended.
//!
//! The program is created suspended and only runs once it is in its job, so nothing it starts can
//! be left out; if it cannot be put there, it is ended without having run. The same goes for one
//! that was cancelled by then (`spawn_registered`).
//!
//! Read a tool's output while waiting for it, never before: what it left running shares its
//! output and is only ended once the tool has exited, so the output may not end until then.
//!
//! Only Claws' own tools belong here. Wallpaper Engine, Steam, the browser and Explorer are the
//! user's programs: they are started plainly and must outlive Claws.
use std::{
    io,
    process::{ExitStatus, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStderr, ChildStdout, Command},
};

/// A handle on everything one operation started. Any copy can stop it; stopping it twice, or
/// after it has ended, does nothing.
#[derive(Clone)]
pub struct ProcessTree(Arc<Tree>);

struct Tree {
    job: job::Job,
    /// Someone asked for the operation to end.
    stopped: AtomicBool,
}

/// Waits for processes that were told to end to be gone, for two seconds at most: only then have
/// they let go of their files, which the caller goes on to move, delete or give to the next run.
async fn gone(processes: Vec<job::Member>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while processes.iter().any(job::Member::running) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl ProcessTree {
    fn new(job: job::Job) -> Self {
        Self(Arc::new(Tree { job, stopped: AtomicBool::new(false) }))
    }

    /// Ends every process of the operation. Does not wait for them to be gone.
    pub fn terminate(&self) {
        self.end();
    }

    /// Whether every process was told to end; if not, that is reported here.
    fn end(&self) -> bool {
        self.0.stopped.store(true, Ordering::SeqCst);
        match self.0.job.terminate() {
            Ok(()) => true,
            Err(error) => {
                if error.kind() != io::ErrorKind::Unsupported {
                    eprintln!("Claws could not end everything a tool started: {error}");
                }
                false
            }
        }
    }

    #[cfg(all(test, windows))]
    pub fn process_ids(&self) -> Vec<u32> {
        self.0.job.process_ids().unwrap()
    }
}

/// A running tool. Whatever is left of its tree ends with it: once `wait` has seen it exit, when
/// it is killed and when this is dropped. A launcher waits for what it launches (yt-dlp.exe and
/// the shims of Scoop and Chocolatey do), so what is still there after it is a leftover.
pub struct OwnedChild {
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    child: Child,
    tree: ProcessTree,
}

impl OwnedChild {
    pub fn tree(&self) -> ProcessTree {
        self.tree.clone()
    }

    /// Waits for the tool itself, then ends anything it left running. Safe to cancel.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await;
        let left = self.tree.0.job.members();
        self.tree.end();
        gone(left).await;
        status
    }

    /// Ends the whole tree and waits for it to be gone.
    pub async fn kill(&mut self) -> io::Result<()> {
        let all = self.tree.0.job.members();
        if !self.tree.end() {
            self.child.start_kill()?;
        }
        let status = self.child.wait().await;
        gone(all).await;
        status.map(drop)
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.tree.terminate();
    }
}

/// Starts a tool, without a console window, as the root of its own process tree.
pub fn spawn(command: &mut Command) -> io::Result<OwnedChild> {
    spawn_with(command, job::Job::assign, |_| true)?.ok_or_else(|| io::ErrorKind::Interrupted.into())
}

/// Like `spawn`, but gives the tree to `register` before the tool runs, so that whoever stops
/// the operation can reach it from the start. If `register` refuses it (the operation is already
/// cancelled), the tool is ended without having run, and there is `None`.
pub fn spawn_registered(command: &mut Command, register: impl FnOnce(ProcessTree) -> bool) -> io::Result<Option<OwnedChild>> {
    spawn_with(command, job::Job::assign, register)
}

fn spawn_with(
    command: &mut Command,
    assign: impl FnOnce(&job::Job, &Child) -> io::Result<()>,
    register: impl FnOnce(ProcessTree) -> bool,
) -> io::Result<Option<OwnedChild>> {
    let job = job::Job::new()?;
    command.kill_on_drop(true);
    let mut child = job::create_suspended(command)?;
    if let Err(error) = assign(&job, &child) {
        let _ = child.start_kill();
        return Err(error);
    }
    // From here on, dropping it ends the tool, whether it ran or not.
    let child = OwnedChild { stdout: child.stdout.take(), stderr: child.stderr.take(), child, tree: ProcessTree::new(job) };
    if !register(child.tree()) {
        return Ok(None);
    }
    match job::resume(&child.child) {
        // Stopped after it was registered: the caller sees a tool that was ended, as it would a
        // moment later.
        Err(_) if child.tree.0.stopped.load(Ordering::SeqCst) => Ok(Some(child)),
        resumed => resumed.map(|()| Some(child)),
    }
}

/// Runs a tool to its end and returns what it printed, like `Command::output`.
pub async fn output(command: &mut Command) -> io::Result<Output> {
    let mut child = spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (read_out, read_err, status) = tokio::join!(
        async { match &mut out { Some(stream) => stream.read_to_end(&mut stdout).await, None => Ok(0) } },
        async { match &mut err { Some(stream) => stream.read_to_end(&mut stderr).await, None => Ok(0) } },
        child.wait(),
    );
    read_out?;
    read_err?;
    Ok(Output { status: status?, stdout, stderr })
}

#[cfg(windows)]
mod job {
    use std::{
        io,
        mem::offset_of,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        time::Duration,
    };

    use tokio::process::{Child, Command};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, WAIT_OBJECT_0, WIN32_ERROR},
            System::{
                Diagnostics::ProcessSnapshotting::{
                    PssCaptureSnapshot, PssFreeSnapshot, PssWalkMarkerCreate, PssWalkMarkerFree, PssWalkSnapshot, HPSS, HPSSWALK, PSS_CAPTURE_THREADS,
                    PSS_THREAD_ENTRY, PSS_WALK_THREADS,
                },
                JobObjects::{
                    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
                    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST,
                    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                },
                Threading::{
                    GetCurrentProcess, GetProcessIdOfThread, OpenProcess, OpenThread, ResumeThread, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
                    CREATE_SUSPENDED, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, THREAD_QUERY_LIMITED_INFORMATION,
                    THREAD_SUSPEND_RESUME,
                },
            },
        },
    };

    /// The exit code of a tool that Claws ended, the one `taskkill /F` gives.
    const ENDED: u32 = 1;

    /// Creates the process without letting it run, and without a console window. The command keeps
    /// only the second of the two flags (and none it may have had before), so that a later plain
    /// start of it is not suspended too.
    pub fn create_suspended(command: &mut Command) -> io::Result<Child> {
        command.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0);
        let child = command.spawn();
        command.creation_flags(CREATE_NO_WINDOW.0);
        child
    }

    /// Lets a process created suspended run. The standard library closes the handle of its first
    /// thread (and offers it on nightly only), so the thread is looked up, among the threads of
    /// this process alone: a walk of every thread on the PC takes tens of milliseconds.
    ///
    /// Fails unless the process is exactly as it was created, with one thread, suspended once.
    /// Anything else means another program had a hand in it, and nobody can say what runs.
    pub fn resume(child: &Child) -> io::Result<()> {
        let id = child.id().ok_or(io::ErrorKind::NotFound)?;
        let thread = unsafe { OwnedHandle::from_raw_handle(OpenThread(THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION, false, only_thread(child)?)?.0) };
        let thread = HANDLE(thread.as_raw_handle());
        // The id is from a snapshot: only touch the thread if it still is this process's.
        if unsafe { GetProcessIdOfThread(thread) } != id {
            return Err(interfered());
        }
        match unsafe { ResumeThread(thread) } {
            u32::MAX => Err(io::Error::last_os_error()),
            1 => Ok(()),
            // 0: it was running already. More: it still is suspended.
            _ => Err(interfered()),
        }
    }

    fn interfered() -> io::Error {
        io::Error::other("another program interfered with it while it was starting")
    }

    /// The id of the one thread a new process has.
    pub(super) fn only_thread(child: &Child) -> io::Result<u32> {
        let threads = Threads::of(HANDLE(child.raw_handle().ok_or(io::ErrorKind::NotFound)?))?;
        match (threads.next()?, threads.next()?) {
            (Some(thread), None) => Ok(thread),
            _ => Err(interfered()),
        }
    }

    /// A snapshot of one process's threads, and how far it has been read.
    struct Threads(HPSS, HPSSWALK);

    impl Threads {
        fn of(process: HANDLE) -> io::Result<Self> {
            let mut threads = Self(HPSS::default(), HPSSWALK::default());
            unsafe {
                WIN32_ERROR(PssCaptureSnapshot(process, PSS_CAPTURE_THREADS, None, &mut threads.0)).ok()?;
                WIN32_ERROR(PssWalkMarkerCreate(None, &mut threads.1)).ok()?;
            }
            Ok(threads)
        }

        /// The id of the next thread, read out of plain bytes: the entry has padding, so the
        /// struct itself may not be lent out as a slice of bytes.
        fn next(&self) -> io::Result<Option<u32>> {
            const AT: usize = offset_of!(PSS_THREAD_ENTRY, ThreadId);
            let mut entry = ThreadEntry([0; size_of::<PSS_THREAD_ENTRY>()]);
            match WIN32_ERROR(unsafe { PssWalkSnapshot(self.0, PSS_WALK_THREADS, self.1, Some(&mut entry.0)) }) {
                ERROR_NO_MORE_ITEMS => Ok(None),
                result => {
                    result.ok()?;
                    let id = entry.0[AT..].first_chunk().expect("the id is within the entry");
                    Ok(Some(u32::from_ne_bytes(*id)))
                }
            }
        }
    }

    /// Room for one `PSS_THREAD_ENTRY`, aligned as Windows expects it.
    #[repr(C, align(16))]
    struct ThreadEntry([u8; size_of::<PSS_THREAD_ENTRY>()]);

    const _: () = assert!(align_of::<ThreadEntry>() >= align_of::<PSS_THREAD_ENTRY>());

    impl Drop for Threads {
        fn drop(&mut self) {
            unsafe {
                if !self.1.is_invalid() {
                    PssWalkMarkerFree(self.1);
                }
                if !self.0.is_invalid() {
                    PssFreeSnapshot(GetCurrentProcess(), self.0);
                }
            }
        }
    }

    /// A process of a job, known by a handle, so its id cannot come to mean another one.
    pub struct Member {
        id: u32,
        handle: OwnedHandle,
    }

    impl Member {
        fn handle(&self) -> HANDLE {
            HANDLE(self.handle.as_raw_handle())
        }

        pub fn running(&self) -> bool {
            unsafe { WaitForSingleObject(self.handle(), 0) != WAIT_OBJECT_0 }
        }
    }

    /// The only handle on a job: no name, and never inherited by a program Claws starts, so the
    /// job really ends when Claws lets go of it.
    pub struct Job(OwnedHandle);

    impl Job {
        pub fn new() -> io::Result<Self> {
            // Default security attributes: the handle is not inheritable.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0) });
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // Neither breakaway flag: nothing the tool starts can leave.
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            unsafe {
                SetInformationJobObject(job.handle(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32)?;
            }
            Ok(job)
        }

        #[cfg(test)]
        pub fn from_handle(handle: OwnedHandle) -> Self {
            Self(handle)
        }

        pub(super) fn handle(&self) -> HANDLE {
            HANDLE(self.0.as_raw_handle())
        }

        pub fn assign(&self, child: &Child) -> io::Result<()> {
            let process = child.raw_handle().ok_or(io::ErrorKind::NotFound)?;
            Ok(unsafe { AssignProcessToJobObject(self.handle(), HANDLE(process)) }?)
        }

        /// Tells every process in the job to end. Should Windows refuse to end them together,
        /// they are told one by one, which fails if one cannot be.
        pub fn terminate(&self) -> io::Result<()> {
            let Err(refused) = (unsafe { TerminateJobObject(self.handle(), ENDED) }) else { return Ok(()) };
            // Kept open, so that none of their ids can come to mean another process.
            let mut told: Vec<Member> = Vec::new();
            // Again until all are gone, or for a moment: one may have been starting another.
            for _ in 0..20 {
                for member in self.members() {
                    if told.iter().all(|known| known.id != member.id) && unsafe { TerminateProcess(member.handle(), ENDED) }.is_ok() {
                        told.push(member);
                    }
                }
                if self.process_ids().is_ok_and(|ids| ids.is_empty()) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            match self.process_ids() {
                Ok(left) if left.iter().all(|id| told.iter().any(|known| known.id == *id)) => Ok(()),
                _ => Err(refused.into()),
            }
        }

        /// The processes in the job that can be opened. An id may have been given to another
        /// program since it was listed, so each is only taken if it still is in the job.
        pub fn members(&self) -> Vec<Member> {
            let open = |id| {
                let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id) }.ok()?;
                let member = Member { id, handle: unsafe { OwnedHandle::from_raw_handle(handle.0) } };
                let mut inside = Default::default();
                unsafe { IsProcessInJob(member.handle(), Some(self.handle()), &mut inside) }.ok()?;
                inside.as_bool().then_some(member)
            };
            self.process_ids().unwrap_or_default().into_iter().filter_map(open).collect()
        }

        pub fn process_ids(&self) -> io::Result<Vec<u32>> {
            // The header takes at most two of these; a tree has a handful of processes.
            let mut list = vec![0usize; 66];
            loop {
                let size = size_of_val(list.as_slice()) as u32;
                match unsafe { QueryInformationJobObject(Some(self.handle()), JobObjectBasicProcessIdList, list.as_mut_ptr().cast(), size, None) } {
                    Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() && list.len() < 1 << 16 => list = vec![0; list.len() * 4],
                    result => {
                        result?;
                        break;
                    }
                }
            }
            // SAFETY: the list is larger than the header, aligned for it, initialised, and holds as
            // many ids behind the header as that says.
            unsafe {
                let header = list.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
                let first = (&raw const (*header).ProcessIdList).cast::<usize>();
                Ok((0..(*header).NumberOfProcessIdsInList as usize).map(|i| *first.add(i) as u32).collect())
            }
        }
    }
}

/// Elsewhere only the tool itself is stopped, by `kill_on_drop` and `OwnedChild::kill`.
#[cfg(not(windows))]
mod job {
    use std::io;

    use tokio::process::{Child, Command};

    pub fn create_suspended(command: &mut Command) -> io::Result<Child> {
        command.spawn()
    }

    pub fn resume(_child: &Child) -> io::Result<()> {
        Ok(())
    }

    pub struct Job;

    impl Job {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }

        pub fn assign(&self, _child: &Child) -> io::Result<()> {
            Ok(())
        }

        pub fn terminate(&self) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub fn members(&self) -> Vec<Member> {
            Vec::new()
        }
    }

    pub struct Member;

    impl Member {
        pub fn running(&self) -> bool {
            false
        }
    }
}

/// Real processes, all of them copies of the fixture tool started by these tests. They are watched
/// and ended through handles opened while they run, never by a bare process id, and each ends by
/// itself after a minute should a test fail halfway.
#[cfg(all(test, windows))]
pub(crate) mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use tokio::io::AsyncBufReadExt;
    use windows::Win32::{
        Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0},
        System::{
            JobObjects::{
                IsProcessInJob, JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
            },
            Threading::{OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE},
        },
    };

    use super::*;
    use crate::download_tests::{fixture_tool, temp_dir};

    const SOON: Duration = Duration::from_secs(15);
    const HELPER: &str = "CLAWS_OWNED_PROCESS_HELPER";

    /// A process known by a handle, so its id cannot come to mean another one.
    pub(crate) struct Watched(OwnedHandle);

    impl Watched {
        pub(crate) fn open(pid: u32) -> Self {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
            Self(unsafe { OwnedHandle::from_raw_handle(handle.unwrap_or_else(|error| panic!("process {pid} is not running: {error}")).0) })
        }

        pub(crate) fn tree(tree: &ProcessTree) -> Vec<Self> {
            tree.process_ids().into_iter().map(Self::open).collect()
        }

        fn handle(&self) -> HANDLE {
            HANDLE(self.0.as_raw_handle())
        }

        pub(crate) fn ends_within(&self, limit: Duration) -> bool {
            unsafe { WaitForSingleObject(self.handle(), limit.as_millis() as u32) == WAIT_OBJECT_0 }
        }

        pub(crate) fn running(&self) -> bool {
            !self.ends_within(Duration::ZERO)
        }

        fn in_job(&self, tree: &ProcessTree) -> bool {
            let mut inside = Default::default();
            unsafe { IsProcessInJob(self.handle(), Some(tree.0.job.handle()), &mut inside) }.unwrap();
            inside.as_bool()
        }
    }

    /// Where one fixture process works. Two levels down, so that its start log lands in `root`.
    pub(crate) struct Place {
        pub(crate) root: PathBuf,
        work: PathBuf,
    }

    impl Place {
        pub(crate) fn new(tag: &str) -> Self {
            let root = temp_dir(tag);
            Self { work: root.join("work").join("job"), root }
        }

        pub(crate) fn args(&self, scenario: &str) -> Vec<String> {
            ["-P", &self.work.to_string_lossy(), "--scenario", scenario].map(str::to_string).into()
        }

        /// Whether any fixture process ever ran here.
        fn ran(&self) -> bool {
            self.root.join("fixture-starts.log").exists()
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            // Frees anything still held here (a sentinel, or what a failed test left).
            let _ = std::fs::create_dir_all(&self.work).and_then(|()| std::fs::write(self.work.join("fixture-release"), b""));
            let deadline = Instant::now() + Duration::from_secs(5);
            while std::fs::remove_dir_all(&self.root).is_err() && self.root.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// A program that is not Claws' own (as Wallpaper Engine or Steam), started plainly.
    pub(crate) struct Sentinel {
        child: std::process::Child,
        _place: Place,
    }

    impl Sentinel {
        pub(crate) fn start(tool: &Path) -> Self {
            let place = Place::new("sentinel");
            let child = std::process::Command::new(tool)
                .args(place.args("hold"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            Self { child, _place: place }
        }

        pub(crate) fn assert_untouched(&mut self) {
            assert!(self.child.try_wait().unwrap().is_none(), "a program that is not Claws' own was ended");
        }
    }

    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    macro_rules! tool_or_skip {
        () => {
            match fixture_tool() {
                Some(tool) => tool,
                None => {
                    eprintln!("skipped: build claws-fixture-tool with --features test-tools");
                    return;
                }
            }
        };
    }

    fn command(tool: &Path, place: &Place, scenario: &str) -> Command {
        let mut command = crate::tools::command(tool);
        command.args(place.args(scenario)).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    /// The child the tool says it started, once both of them run.
    async fn reported_child(child: &mut OwnedChild) -> Watched {
        let mut lines = tokio::io::BufReader::new(child.stdout.as_mut().unwrap()).lines();
        let read = async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(pid) = line.strip_prefix("CHILD|") {
                    return Watched::open(pid.parse().unwrap());
                }
            }
            panic!("the tool ended without reporting its child");
        };
        tokio::time::timeout(SOON, read).await.expect("the tool reports its child")
    }

    #[tokio::test]
    async fn stopping_an_operation_ends_everything_it_started_and_nothing_else() {
        let tool = tool_or_skip!();
        let (place, mut sentinel) = (Place::new("owned-stop"), Sentinel::start(&tool));
        let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
        let descendant = reported_child(&mut child).await;
        let primary = Watched::open(child.child.id().unwrap());
        let tree = child.tree();
        assert!(primary.in_job(&tree) && descendant.in_job(&tree), "both belong to the operation");
        assert!(!Watched::open(sentinel.child.id()).in_job(&tree));
        assert!(primary.running() && descendant.running());

        tree.terminate();
        assert!(primary.ends_within(SOON) && descendant.ends_within(SOON));
        assert_eq!(child.wait().await.unwrap().code(), Some(1));
        tree.terminate(); // Late and repeated stops have nothing left to end.
        child.kill().await.unwrap();
        sentinel.assert_untouched();
    }

    #[tokio::test]
    async fn dropping_an_operation_ends_its_tree() {
        let tool = tool_or_skip!();
        let (place, mut sentinel) = (Place::new("owned-drop"), Sentinel::start(&tool));
        let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
        let descendant = reported_child(&mut child).await;
        let primary = Watched::open(child.child.id().unwrap());
        // Another holder of the tree (the queue entry) does not keep it alive.
        let _tree = child.tree();
        drop(child);
        assert!(primary.ends_within(SOON) && descendant.ends_within(SOON));
        sentinel.assert_untouched();
    }

    #[tokio::test]
    async fn a_finished_operation_keeps_its_result_and_leaves_no_descendant() {
        let tool = tool_or_skip!();
        let (place, mut sentinel) = (Place::new("owned-finished"), Sentinel::start(&tool));
        let mut child = spawn(&mut command(&tool, &place, "leave-child")).unwrap();
        let descendant = reported_child(&mut child).await;
        let status = tokio::time::timeout(SOON, child.wait()).await.expect("the tool ends").unwrap();
        assert!(status.success(), "the tool's own result stands: {status}");
        assert!(!descendant.running(), "what it left running is gone by then");
        sentinel.assert_untouched();
    }

    #[tokio::test]
    async fn the_output_and_exit_code_of_a_tool_come_through_whole() {
        let tool = tool_or_skip!();
        let run = async |scenario: &str| {
            let place = Place::new("owned-output");
            let output = tokio::time::timeout(SOON, output(&mut command(&tool, &place, scenario))).await.expect("the tool ends").unwrap();
            (output.status.code(), String::from_utf8(output.stdout).unwrap(), String::from_utf8(output.stderr).unwrap())
        };
        let (code, stdout, stderr) = run("ok-fast").await;
        assert_eq!(code, Some(0));
        assert!(stdout.starts_with("CLAWSFMT|") && stdout.lines().last().unwrap().starts_with("CLAWSDONE|"), "{stdout}");
        assert_eq!(stderr, "CLAWSPP|started|Merger\nCLAWSPP|finished|Merger\n");
        let (code, _, stderr) = run("fail").await;
        assert_eq!(code, Some(1));
        assert!(stderr.contains("HTTP Error 403"), "{stderr}");
        // A descendant holding the tool's pipes open does not hold the answer back. The two print
        // to the same pipe, in no certain order.
        let (code, stdout, _) = run("leave-child").await;
        assert_eq!(code, Some(0));
        assert!(stdout.lines().any(|line| line.starts_with("CHILD|")), "{stdout}");
    }

    #[tokio::test]
    async fn a_tool_runs_only_once_it_is_in_its_job() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-order");
        let mut child = spawn_with(&mut command(&tool, &place, "hold-tree"), |job, child| {
            std::thread::sleep(Duration::from_millis(700));
            assert!(!place.ran(), "the tool ran before it was in its job");
            assert!(job.process_ids()?.is_empty());
            job.assign(child)?;
            assert_eq!(job.process_ids()?, [child.id().unwrap()]);
            std::thread::sleep(Duration::from_millis(300));
            assert!(!place.ran(), "the tool ran before Claws let it");
            Ok(())
        }, |_| true)
        .unwrap()
        .unwrap();
        assert!(reported_child(&mut child).await.in_job(&child.tree()));
        child.kill().await.unwrap();
    }

    #[tokio::test]
    async fn a_tool_that_cannot_be_put_in_its_job_never_runs() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-refused");
        let mut process = None;
        let refused = spawn_with(&mut command(&tool, &place, "hold-tree"), |_, child| {
            process = Some(Watched::open(child.id().unwrap()));
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }, |_| true);
        assert_eq!(refused.err().map(|error| error.kind()), Some(io::ErrorKind::PermissionDenied));
        assert!(process.unwrap().ends_within(SOON), "the program that was refused is still there");
        std::thread::sleep(Duration::from_millis(500));
        assert!(!place.ran(), "the tool ran although it could not be confined");
    }

    #[tokio::test]
    async fn a_tool_cancelled_by_the_time_it_is_registered_never_runs() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-cancelled");
        let mut process = None;
        let refused = spawn_registered(&mut command(&tool, &place, "hold-tree"), |tree| {
            process = Watched::tree(&tree).pop();
            std::thread::sleep(Duration::from_millis(500));
            assert!(!place.ran(), "the tool ran before it was registered");
            false
        });
        assert!(refused.unwrap().is_none());
        assert!(process.unwrap().ends_within(SOON), "the tool that was refused is still there");

        // Stopped by another thread between being registered and let run.
        let mut child = spawn_registered(&mut command(&tool, &place, "hold-tree"), |tree| tree.end()).unwrap().unwrap();
        let status = tokio::time::timeout(SOON, child.wait()).await.expect("the tool is gone").unwrap();
        assert_eq!(status.code(), Some(1));
        std::thread::sleep(Duration::from_millis(500));
        assert!(!place.ran(), "the tool ran although it was stopped");
    }

    /// Stands in for Windows refusing to end the job as a whole: a handle without that right.
    #[tokio::test]
    async fn a_tree_that_cannot_be_ended_as_a_whole_is_ended_one_by_one() {
        use windows::Win32::{Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS}, System::{JobObjects::TerminateJobObject, Threading::GetCurrentProcess}};
        const JOB_OBJECT_QUERY: u32 = 4;
        let tool = tool_or_skip!();
        let (place, mut sentinel) = (Place::new("owned-one-by-one"), Sentinel::start(&tool));
        let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
        let descendant = reported_child(&mut child).await;
        let primary = Watched::open(child.child.id().unwrap());
        let mut limited = HANDLE::default();
        let weak = unsafe {
            let me = GetCurrentProcess();
            DuplicateHandle(me, child.tree.0.job.handle(), me, &mut limited, JOB_OBJECT_QUERY, false, DUPLICATE_HANDLE_OPTIONS(0)).unwrap();
            assert!(TerminateJobObject(limited, 1).is_err());
            ProcessTree::new(job::Job::from_handle(OwnedHandle::from_raw_handle(limited.0)))
        };
        assert!(weak.end());
        assert!(primary.ends_within(SOON) && descendant.ends_within(SOON));
        assert_eq!(child.wait().await.unwrap().code(), Some(1));
        sentinel.assert_untouched();
    }

    /// Another program can suspend or resume a new process as well.
    #[tokio::test]
    async fn a_tool_that_is_not_held_exactly_as_claws_created_it_is_ended() {
        use windows::Win32::System::Threading::{OpenThread, SuspendThread, THREAD_SUSPEND_RESUME};
        let tool = tool_or_skip!();
        let place = Place::new("owned-held-twice");
        let mut process = None;
        let refused = spawn_with(&mut command(&tool, &place, "hold-tree"), |job, child| {
            job.assign(child)?;
            process = Some(Watched::open(child.id().unwrap()));
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, job::only_thread(child)?)? };
            let thread = unsafe { OwnedHandle::from_raw_handle(thread.0) };
            assert_eq!(unsafe { SuspendThread(HANDLE(thread.as_raw_handle())) }, 1);
            Ok(())
        }, |_| true);
        assert!(refused.is_err(), "a tool that is still suspended was taken for a running one");
        assert!(process.unwrap().ends_within(SOON), "it is still there");
        assert!(!place.ran());

        // One that runs already has more threads, or one that was not suspended.
        let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
        reported_child(&mut child).await;
        assert!(job::resume(&child.child).is_err());
        child.kill().await.unwrap();
    }

    #[tokio::test]
    async fn a_command_is_not_left_suspended_for_its_next_use() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-reuse");
        let mut command = command(&tool, &place, "fail");
        command.stdout(Stdio::null()).stderr(Stdio::null());
        assert_eq!(spawn(&mut command).unwrap().wait().await.unwrap().code(), Some(1));
        let again = tokio::time::timeout(SOON, command.status()).await.expect("a plain start runs").unwrap();
        assert_eq!(again.code(), Some(1));
        assert!(spawn(&mut Command::new(place.root.join("missing.exe"))).is_err_and(|error| error.kind() == io::ErrorKind::NotFound));
    }

    #[tokio::test]
    async fn many_operations_start_at_once_and_stay_apart() {
        let tool = tool_or_skip!();
        let places: Vec<Place> = (0..8).map(|_| Place::new("owned-many")).collect();
        let mut starts = tokio::task::JoinSet::new();
        for (index, place) in places.iter().enumerate() {
            let mut command = command(&tool, place, "hold-tree");
            starts.spawn_blocking(move || (index, spawn(&mut command).unwrap()));
        }
        let mut children = starts.join_all().await;
        children.sort_by_key(|(index, _)| *index);
        let mut running = Vec::new();
        for (_, child) in &mut children {
            running.push((reported_child(child).await, Watched::open(child.child.id().unwrap())));
        }
        for (index, (_, child)) in children.iter_mut().enumerate() {
            child.kill().await.unwrap();
            assert!(running[index].0.ends_within(SOON) && !running[index].1.running());
            assert!(running[index + 1..].iter().all(|(a, b)| a.running() && b.running()), "another operation was ended");
        }
    }

    /// The launchers of pip and Scoop put themselves in a job that lets their children go.
    #[tokio::test]
    async fn a_launcher_with_a_job_of_its_own_cannot_let_its_child_out() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-nested");
        let inner = ProcessTree::new(job::Job::new().unwrap());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        unsafe { SetInformationJobObject(inner.0.job.handle(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32) }.unwrap();
        let mut child = spawn_with(&mut command(&tool, &place, "hold-tree"), |job, child| job.assign(child).and_then(|()| inner.0.job.assign(child)), |_| true).unwrap().unwrap();
        let descendant = reported_child(&mut child).await;
        assert!(!descendant.in_job(&inner), "the launcher's job let it go");
        assert!(descendant.in_job(&child.tree()), "it left the operation");
        child.kill().await.unwrap();
        assert!(descendant.ends_within(SOON));
    }

    /// Some FFmpeg builds are 32-bit programs.
    #[tokio::test]
    async fn a_32_bit_tool_runs_too() {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("SysWOW64").join("cmd.exe");
        if !cmd.is_file() {
            eprintln!("skipped: needs 32-bit Windows programs");
            return;
        }
        let mut child = spawn(Command::new(cmd).args(["/d", "/c", "exit 7"])).unwrap();
        let status = tokio::time::timeout(SOON, child.wait()).await.expect("the tool runs").unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn the_job_ends_with_its_only_handle_and_no_program_can_inherit_or_leave_it() {
        let job = job::Job::new().unwrap();
        let mut flags = 0;
        unsafe { GetHandleInformation(job.handle(), &mut flags) }.unwrap();
        assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(Some(job.handle()), JobObjectExtendedLimitInformation, (&raw mut limits).cast(), size_of_val(&limits) as u32, None).unwrap();
        }
        assert_eq!(limits.BasicLimitInformation.LimitFlags, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, "kill on close, and no way to break away");
    }

    /// Not a test: the stand-in for Claws that the next test ends abruptly. It starts a tool as
    /// Claws does, then a program that is not its own, reports the three and waits to be ended.
    #[test]
    #[ignore = "started by the_tools_of_an_abruptly_ended_claws_end_with_it"]
    fn abrupt_exit_helper() {
        let Some(root) = std::env::var_os(HELPER).map(PathBuf::from) else { return };
        let place = |name: &str| std::mem::ManuallyDrop::new(Place { work: root.join(name).join("work").join("job"), root: root.join(name) });
        let tool = fixture_tool().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut child = spawn(&mut command(&tool, &place("owned"), "hold-tree")).unwrap();
            let mut lines = tokio::io::BufReader::new(child.stdout.as_mut().unwrap()).lines();
            let descendant = loop {
                let line = lines.next_line().await.unwrap().expect("the tool reports its child");
                if let Some(pid) = line.strip_prefix("CHILD|") {
                    break pid.to_string();
                }
            };
            // Started after the job exists: it would keep the job alive if it inherited its handle.
            // It outlives this process on purpose; the test that started this one releases it.
            #[allow(clippy::zombie_processes)]
            let sentinel = std::process::Command::new(&tool)
                .args(place("sentinel").args("hold"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            println!("\nHELPER|{}|{descendant}|{}", child.child.id().unwrap(), sentinel.id());
            std::io::stdout().flush().unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
    }

    #[test]
    fn the_tools_of_an_abruptly_ended_claws_end_with_it() {
        let _tool = tool_or_skip!();
        let place = Place::new("owned-abrupt");
        let mut claws = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "owned_process::tests::abrupt_exit_helper", "--ignored", "--nocapture"])
            .env(HELPER, &place.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let report = BufReader::new(claws.stdout.take().unwrap()).lines().map_while(Result::ok).find_map(|line| line.strip_prefix("HELPER|").map(str::to_string));
        let report = report.expect("the stand-in reports its processes");
        // Opened while the stand-in still holds all three, so each id is the process it names.
        let [primary, descendant, sentinel] = report.split('|').map(|pid| Watched::open(pid.parse().unwrap())).collect::<Vec<_>>().try_into().ok().unwrap();
        assert!(primary.running() && descendant.running() && sentinel.running());

        // TerminateProcess: no destructor and no shutdown step of the stand-in runs.
        claws.kill().unwrap();
        claws.wait().unwrap();
        let ended = primary.ends_within(SOON) && descendant.ends_within(SOON);
        let untouched = sentinel.running();
        // The sentinel ends by being told to, not by its process id.
        let release = place.root.join("sentinel/work/job");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join("fixture-release"), b"").unwrap();
        let released = sentinel.ends_within(SOON);
        assert!(ended, "tools outlived the Claws that started them");
        assert!(untouched && released, "a program that is not Claws' own was ended");
    }
}
