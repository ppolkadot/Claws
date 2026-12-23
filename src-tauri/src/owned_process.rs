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
//! output and is only ended once the tool has exited, so the output may not end until then. If
//! the wait fails, stop reading: something may still be running, and the output may never end.
//!
//! Only Claws' own tools belong here. Wallpaper Engine, Steam, the browser and Explorer are the
//! user's programs: they are started plainly and must outlive Claws.
use std::{
    io,
    process::{ExitStatus, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStderr, ChildStdout, Command},
    sync::Notify,
};

/// A handle on everything one operation started. Any copy can stop it; stopping it twice, or
/// after it has ended, does nothing.
#[derive(Clone)]
pub struct ProcessTree(Arc<Tree>);

struct Tree {
    job: job::Job,
    /// Whether someone asked for the operation to end. Locked while the tool is let run, so a
    /// stop either comes first, and the tool never runs, or finds it running.
    stopped: Mutex<bool>,
    /// Wakes the owner when it is, who then makes sure that everything ends.
    stopping: Notify,
    /// The processes `gone` has seen in the job.
    seen: Mutex<Vec<job::Member>>,
    #[cfg(test)]
    unending: Mutex<Option<hooks::Unending>>,
}

#[cfg(all(test, windows))]
mod start_report;

/// What tests can do to a tree, and the points where they can act.
#[cfg(test)]
pub(crate) mod hooks {
    use std::{cell::RefCell, thread::LocalKey};

    use super::ProcessTree;

    /// Stands in for processes that Windows cannot end.
    #[derive(Clone, Copy, Debug)]
    pub enum Unending {
        /// Windows says so.
        Refused,
        /// Windows says they were told to, and nothing comes of it.
        Ignored,
    }

    type Hook = RefCell<Option<Box<dyn FnOnce(&ProcessTree)>>>;
    thread_local! {
        /// A tool started by this thread is in its job, and not registered yet.
        pub static CREATED: Hook = const { RefCell::new(None) };
        /// This thread has asked for a tree to end, and nothing of it has been ended yet.
        pub static STOPPING: Hook = const { RefCell::new(None) };
    }

    pub fn at(point: &'static LocalKey<Hook>, act: impl FnOnce(&ProcessTree) + 'static) {
        point.set(Some(Box::new(act)));
    }

    pub(super) fn reached(point: &'static LocalKey<Hook>, tree: &ProcessTree) {
        if let Some(act) = point.take() {
            act(tree);
        }
    }

    impl ProcessTree {
        pub fn set_unending(&self, how: Option<Unending>) {
            *self.0.unending.lock().unwrap() = how;
        }
    }
}

impl Tree {
    /// Tells everything in the job to end.
    fn terminate(&self) -> io::Result<()> {
        #[cfg(test)]
        match *self.unending.lock().unwrap() {
            Some(hooks::Unending::Refused) => return Err(io::ErrorKind::PermissionDenied.into()),
            Some(hooks::Unending::Ignored) => return Ok(()),
            None => {}
        }
        self.job.terminate()
    }
}

/// Something a tool started could not be shown to have ended, so it may still be running and use
/// the tool's files. Whoever gets this stops there: it reads, saves, deletes and starts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsettled;

/// How long everything may take to be gone once the tool has exited or was stopped. Quitting
/// waits for its workers a little longer.
const GONE_WITHIN: Duration = Duration::from_secs(4);

impl ProcessTree {
    fn new(job: job::Job) -> Self {
        Self(Arc::new(Tree {
            job,
            stopped: Mutex::new(false),
            stopping: Notify::new(),
            seen: Default::default(),
            #[cfg(test)]
            unending: Default::default(),
        }))
    }

    /// Tells every process of the operation to end. Does not wait for them to be gone; whoever
    /// waits for the tool does, and learns whether they are.
    pub fn terminate(&self) {
        if let Err(error) = self.end() {
            if error.kind() != io::ErrorKind::Unsupported {
                eprintln!("Claws could not end everything a tool started: {error}");
            }
        }
    }

    fn end(&self) -> io::Result<()> {
        *self.0.stopped.lock().unwrap() = true;
        #[cfg(test)]
        hooks::reached(&hooks::STOPPING, self);
        // Kept for the owner if it is not waiting now.
        self.0.stopping.notify_one();
        self.0.terminate()
    }

    /// Ends once someone has asked for the operation to end.
    async fn stopped(&self) {
        if !*self.0.stopped.lock().unwrap() {
            self.0.stopping.notified().await;
        }
    }

    /// Whether nothing of the operation is left. Only the job's own list proves that, and only
    /// when every process seen in it has really exited: until then it can hold on to its files.
    pub fn gone(&self) -> bool {
        let left = self.0.job.process_ids();
        let mut seen = self.0.seen.lock().unwrap();
        for id in left.iter().flatten() {
            if seen.iter().all(|member| member.id != *id) {
                seen.extend(self.0.job.open(*id).ok().flatten());
            }
        }
        left.is_ok_and(|left| left.is_empty()) && !seen.iter().any(job::Member::running)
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
    /// When all of the tree must be gone, once its end has begun.
    gone_by: Option<Instant>,
}

impl OwnedChild {
    pub fn tree(&self) -> ProcessTree {
        self.tree.clone()
    }

    /// Waits until the tool exits or is stopped, then ends anything that is left. Everything is
    /// gone when this succeeds. When it fails, something may still be running, with the tool's
    /// output and files in use: do not go on reading, publishing or deleting. Safe to cancel.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let tree = self.tree.clone();
        let exited = tokio::select! {
            biased;
            status = self.child.wait() => Some(status),
            () = tree.stopped() => None,
        };
        if exited.is_none() {
            // Another way to reach the tool itself, should its job have been no help.
            let _ = self.child.start_kill();
        }
        self.settle().await?;
        match exited {
            Some(status) => status,
            None => self.child.wait().await,
        }
    }

    /// Ends the whole tree and waits for it to be gone; fails as `wait` does.
    pub async fn kill(&mut self) -> io::Result<()> {
        self.gone_by = None;
        self.tree.terminate();
        self.wait().await.map(drop)
    }

    /// Ends what is in the job until nothing is.
    async fn settle(&mut self) -> io::Result<()> {
        let deadline = *self.gone_by.get_or_insert_with(|| Instant::now() + GONE_WITHIN);
        loop {
            if self.tree.gone() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("something it started may still be running"));
            }
            // Every time: one may have been starting another. What comes of it shows above.
            let _ = self.tree.0.terminate();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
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
/// cancelled), or it is stopped before it runs, it is ended without having run: that is `None`.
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
    let child = OwnedChild {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        child,
        tree: ProcessTree::new(job),
        gone_by: None,
    };
    #[cfg(test)]
    hooks::reached(&hooks::CREATED, &child.tree);
    let resumed = if register(child.tree()) {
        // Unlocked before the child can be dropped, which stops the tree.
        let stopped = child.tree.0.stopped.lock().unwrap();
        (!*stopped).then(|| job::resume(&child.child))
    } else {
        None
    };
    let Some(resumed) = resumed else {
        child.tree.end()?;
        return Ok(None);
    };
    // Without a lock: a stop that comes meanwhile ends the tool at once.
    let runs = resumed.and_then(|held| held.map_or(Ok(()), |held| job::let_go(&child.child, held)));
    #[cfg(all(test, windows))]
    if let Err(error) = &runs {
        start_report::print(&child, error);
    }
    runs.map(|()| Some(child))
}

/// Runs a tool to its end and returns what it printed, like `Command::output`.
pub async fn output(command: &mut Command) -> io::Result<Output> {
    let mut child = spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (_, _, status) = tokio::try_join!(
        async { match &mut out { Some(stream) => stream.read_to_end(&mut stdout).await, None => Ok(0) } },
        async { match &mut err { Some(stream) => stream.read_to_end(&mut stderr).await, None => Ok(0) } },
        child.wait(),
    )?;
    Ok(Output { status, stdout, stderr })
}

#[cfg(windows)]
mod job {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        time::{Duration, Instant},
    };

    use tokio::process::{Child, Command};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, WAIT_OBJECT_0, WIN32_ERROR},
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
    /// Fails unless the process has the one thread it was created with, and that one never ran.
    /// Anything else means another program had a hand in it, and nobody can say what runs.
    /// If another program has suspended that thread too, it is returned, for `let_go`.
    pub fn resume(child: &Child) -> io::Result<Option<u32>> {
        let id = child.id().ok_or(io::ErrorKind::NotFound)?;
        let thread_id = only_thread(child)?;
        let thread = unsafe { OwnedHandle::from_raw_handle(OpenThread(THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION, false, thread_id)?.0) };
        let thread = HANDLE(thread.as_raw_handle());
        // The id is from a snapshot: only touch the thread if it still is this process's.
        if unsafe { GetProcessIdOfThread(thread) } != id {
            return Err(interfered());
        }
        let suspended = unsafe { ResumeThread(thread) };
        #[cfg(test)]
        super::start_report::resumed(suspended);
        match suspended {
            u32::MAX => Err(io::Error::last_os_error()),
            // It was running already, and may have started something outside its job.
            0 => Err(interfered()),
            1 => Ok(None),
            // It never ran either.
            _ => Ok(Some(thread_id)),
        }
    }

    /// How long another program may keep a new tool suspended.
    const HELD_FOR: Duration = Duration::from_millis(500);

    /// Waits for another program to let go of a tool that Claws itself has let go of already.
    /// Programs that load code of their own into every new process (Windhawk does) suspend its
    /// thread for some milliseconds, and may be doing that just when Claws lets it run.
    ///
    /// Only looks. Claws has undone its own suspension and never undoes another program's; a
    /// tool that is still suspended after a while is refused, and so ended.
    pub fn let_go(child: &Child, thread: u32) -> io::Result<()> {
        let process = HANDLE(child.raw_handle().ok_or(io::ErrorKind::NotFound)?);
        let began = Instant::now();
        let ended = || unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0;
        // One that has ended was stopped, or has run already. Its exit code says the rest.
        while !ended() {
            match threads(process) {
                Ok(threads) if threads.iter().all(|t| t.ThreadId != thread || t.SuspendCount == 0) => break,
                Ok(_) => {}
                // A process cannot be looked at while it ends.
                Err(error) if began.elapsed() >= HELD_FOR => return Err(error),
                Err(_) => {}
            }
            if began.elapsed() >= HELD_FOR {
                return Err(interfered());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        #[cfg(test)]
        eprintln!("START WAITED {:?} for another program to let go of process {:?}", began.elapsed(), child.id());
        Ok(())
    }

    fn interfered() -> io::Error {
        io::Error::other("another program interfered with it while it was starting")
    }

    /// The id of the one thread a new process has.
    pub(super) fn only_thread(child: &Child) -> io::Result<u32> {
        let threads = threads(HANDLE(child.raw_handle().ok_or(io::ErrorKind::NotFound)?))?;
        #[cfg(test)]
        super::start_report::threads_before(&threads);
        match threads.as_slice() {
            [thread] => Ok(thread.ThreadId),
            _ => Err(interfered()),
        }
    }

    /// The threads a process has now.
    pub(super) fn threads(process: HANDLE) -> io::Result<Vec<PSS_THREAD_ENTRY>> {
        let snapshot = Threads::of(process)?;
        let mut threads = Vec::new();
        while let Some(thread) = snapshot.next()? {
            threads.push(thread);
        }
        Ok(threads)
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

        /// The next thread, read out of plain bytes: the entry has padding, so the struct itself
        /// may not be lent out as a slice of bytes.
        fn next(&self) -> io::Result<Option<PSS_THREAD_ENTRY>> {
            let mut entry = ThreadEntry([0; size_of::<PSS_THREAD_ENTRY>()]);
            match WIN32_ERROR(unsafe { PssWalkSnapshot(self.0, PSS_WALK_THREADS, self.1, Some(&mut entry.0)) }) {
                ERROR_NO_MORE_ITEMS => Ok(None),
                result => {
                    result.ok()?;
                    // SAFETY: as large and aligned as the entry, and initialised. It is made of
                    // numbers and raw pointers, for which any value is valid.
                    Ok(Some(unsafe { entry.0.as_ptr().cast::<PSS_THREAD_ENTRY>().read() }))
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
        pub id: u32,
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
            let mut all = true;
            for id in self.process_ids()? {
                all &= match self.open(id) {
                    // One that is ending already cannot be told again.
                    Ok(Some(member)) => unsafe { TerminateProcess(member.handle(), ENDED) }.is_ok() || !member.running(),
                    Ok(None) => true,
                    Err(_) => false,
                };
            }
            if all { Ok(()) } else { Err(refused.into()) }
        }

        /// The process with this id, listed in the job a moment ago. `None` if it has left since:
        /// the id may have been given to another program.
        pub fn open(&self, id: u32) -> io::Result<Option<Member>> {
            let handle = match unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id) } {
                Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(None),
                handle => handle?,
            };
            let member = Member { id, handle: unsafe { OwnedHandle::from_raw_handle(handle.0) } };
            let mut inside = Default::default();
            unsafe { IsProcessInJob(member.handle(), Some(self.handle()), &mut inside) }?;
            Ok(inside.as_bool().then_some(member))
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

    pub fn resume(_child: &Child) -> io::Result<Option<u32>> {
        Ok(None)
    }

    pub fn let_go(_child: &Child, _thread: u32) -> io::Result<()> {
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

        pub fn process_ids(&self) -> io::Result<Vec<u32>> {
            Ok(Vec::new())
        }

        pub fn open(&self, _id: u32) -> io::Result<Option<Member>> {
            Ok(None)
        }
    }

    pub struct Member {
        pub id: u32,
    }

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

    /// Another program's suspension of a new tool's only thread, until this is dropped.
    pub(crate) struct Hold(OwnedHandle);

    impl Hold {
        pub(crate) fn on(tree: &ProcessTree) -> Self {
            use windows::Win32::System::Threading::{OpenThread, SuspendThread, PROCESS_ALL_ACCESS, THREAD_SUSPEND_RESUME};
            let [pid] = tree.process_ids().try_into().unwrap();
            let process = unsafe { OwnedHandle::from_raw_handle(OpenProcess(PROCESS_ALL_ACCESS, false, pid).unwrap().0) };
            let [thread] = job::threads(HANDLE(process.as_raw_handle())).unwrap().try_into().unwrap();
            let thread = unsafe { OwnedHandle::from_raw_handle(OpenThread(THREAD_SUSPEND_RESUME, false, thread.ThreadId).unwrap().0) };
            assert_ne!(unsafe { SuspendThread(HANDLE(thread.as_raw_handle())) }, u32::MAX);
            Self(thread)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            unsafe { windows::Win32::System::Threading::ResumeThread(HANDLE(self.0.as_raw_handle())) };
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
            remove_folder(&self.root);
        }
    }

    /// Removes a test's folder, once the processes that were told to end have let go of it.
    pub(crate) fn remove_folder(folder: &Path) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::remove_dir_all(folder).is_err() && folder.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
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

        // Stopped between being registered and let run.
        let stopped = spawn_registered(&mut command(&tool, &place, "hold-tree"), |tree| tree.end().is_ok());
        assert!(stopped.unwrap().is_none());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!place.ran(), "the tool ran although it was stopped");

        // That it could not be ended is not hidden by its having been stopped.
        let refused = spawn_registered(&mut command(&tool, &place, "hold-tree"), |tree| {
            tree.set_unending(Some(hooks::Unending::Refused));
            tree.terminate();
            true
        });
        assert_eq!(refused.err().map(|error| error.kind()), Some(io::ErrorKind::PermissionDenied));
    }

    /// The stop has begun and has not ended anything yet when the tool is let run.
    #[tokio::test]
    async fn a_tool_whose_stop_has_begun_never_runs() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-stopping");
        let (began, begun) = std::sync::mpsc::channel();
        let (go, going) = std::sync::mpsc::channel::<()>();
        let (mut process, mut stop) = (None, None);
        let started = spawn_registered(&mut command(&tool, &place, "hold-tree"), |tree| {
            process = Watched::tree(&tree).pop();
            stop = Some(std::thread::spawn(move || {
                hooks::at(&hooks::STOPPING, move |_| {
                    began.send(()).unwrap();
                    let _ = going.recv_timeout(SOON);
                });
                tree.terminate();
            }));
            begun.recv_timeout(SOON).unwrap();
            true
        });
        std::thread::sleep(Duration::from_millis(700));
        let ran = place.ran();
        go.send(()).unwrap();
        stop.unwrap().join().unwrap();
        assert!(!ran, "the tool ran although its stop had begun");
        assert!(started.unwrap().is_none());
        assert!(process.unwrap().ends_within(SOON), "the tool that was stopped is still there");
    }

    /// The tool has ended and left a descendant that cannot be ended.
    #[tokio::test]
    async fn what_cannot_be_ended_is_an_error_and_never_taken_for_gone() {
        let tool = tool_or_skip!();
        let mut sentinel = Sentinel::start(&tool);
        for how in [hooks::Unending::Refused, hooks::Unending::Ignored] {
            let place = Place::new("owned-unending");
            let mut child = spawn(&mut command(&tool, &place, "leave-child")).unwrap();
            child.tree.set_unending(Some(how));
            let descendant = reported_child(&mut child).await;
            for again in [false, true] {
                let waited = tokio::time::timeout(SOON, child.wait()).await.expect("the wait is bounded");
                assert!(waited.is_err(), "{how:?} {again}: {waited:?}");
            }
            assert!(tokio::time::timeout(SOON, child.kill()).await.expect("the kill is bounded").is_err(), "{how:?}");
            assert!(descendant.running());
            child.tree.set_unending(None);
            child.kill().await.unwrap();
            assert!(!descendant.running());

            // Stopped while the tool itself still runs.
            let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
            let descendant = reported_child(&mut child).await;
            child.tree.set_unending(Some(how));
            child.tree().terminate();
            let waited = tokio::time::timeout(SOON, child.wait()).await.expect("the wait is bounded once it is stopped");
            assert!(waited.is_err(), "{how:?}: {waited:?}");
            assert!(descendant.running());
            child.tree.set_unending(None);
            child.kill().await.unwrap();
            assert!(!descendant.running());
        }
        sentinel.assert_untouched();
    }

    /// A handle on the tree's job with these rights only.
    fn limited(child: &OwnedChild, rights: u32) -> ProcessTree {
        use windows::Win32::{Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS}, System::Threading::GetCurrentProcess};
        let mut limited = HANDLE::default();
        unsafe {
            let me = GetCurrentProcess();
            DuplicateHandle(me, child.tree.0.job.handle(), me, &mut limited, rights, false, DUPLICATE_HANDLE_OPTIONS(0)).unwrap();
            ProcessTree::new(job::Job::from_handle(OwnedHandle::from_raw_handle(limited.0)))
        }
    }

    #[tokio::test]
    async fn a_tree_that_cannot_be_listed_is_not_taken_for_gone() {
        const JOB_OBJECT_TERMINATE: u32 = 8;
        let tool = tool_or_skip!();
        let place = Place::new("owned-unlisted");
        let mut child = spawn(&mut command(&tool, &place, "leave-child")).unwrap();
        let descendant = reported_child(&mut child).await;
        let unlisted = limited(&child, JOB_OBJECT_TERMINATE);
        let _whole = std::mem::replace(&mut child.tree, unlisted);
        let waited = tokio::time::timeout(SOON, child.wait()).await.expect("the wait is bounded");
        assert!(waited.is_err(), "nobody knows whether anything is left: {waited:?}");
        assert!(descendant.ends_within(SOON));
    }

    #[tokio::test]
    async fn the_output_of_a_tool_is_not_waited_for_when_what_holds_it_cannot_be_ended() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-unending-output");
        let tree = std::rc::Rc::new(std::cell::OnceCell::new());
        let kept = tree.clone();
        hooks::at(&hooks::CREATED, move |tree| {
            tree.set_unending(Some(hooks::Unending::Refused));
            let _ = kept.set(tree.clone());
        });
        let answer = tokio::time::timeout(SOON, output(&mut command(&tool, &place, "leave-child"))).await;
        let tree = tree.get().unwrap();
        tree.set_unending(None);
        tree.terminate();
        assert!(answer.expect("the leftover's output was waited for").is_err());
    }

    /// Stands in for Windows refusing to end the job as a whole: a handle without that right.
    #[tokio::test]
    async fn a_tree_that_cannot_be_ended_as_a_whole_is_ended_one_by_one() {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        const JOB_OBJECT_QUERY: u32 = 4;
        let tool = tool_or_skip!();
        let (place, mut sentinel) = (Place::new("owned-one-by-one"), Sentinel::start(&tool));
        let mut child = spawn(&mut command(&tool, &place, "hold-tree")).unwrap();
        let descendant = reported_child(&mut child).await;
        let primary = Watched::open(child.child.id().unwrap());
        let weak = limited(&child, JOB_OBJECT_QUERY);
        assert!(unsafe { TerminateJobObject(weak.0.job.handle(), 1) }.is_err());
        weak.terminate();
        assert!(primary.ends_within(SOON) && descendant.ends_within(SOON));
        assert_eq!(child.wait().await.unwrap().code(), Some(1));
        sentinel.assert_untouched();
    }

    /// Another program can suspend or resume a new process as well.
    /// Suspends a new tool's thread once more, as a program that puts code of its own into every
    /// new process does, and lets go of it again after `held`.
    fn suspended_by_another_program(child: &Child, held: Duration, place: &Place) -> std::thread::JoinHandle<u32> {
        use windows::Win32::System::Threading::{OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME};
        let thread = unsafe { OwnedHandle::from_raw_handle(OpenThread(THREAD_SUSPEND_RESUME, false, job::only_thread(child).unwrap()).unwrap().0) };
        assert_eq!(unsafe { SuspendThread(HANDLE(thread.as_raw_handle())) }, 1);
        let log = place.root.join("fixture-starts.log");
        std::thread::spawn(move || {
            std::thread::sleep(held);
            assert!(!log.exists(), "it ran although another program had it suspended");
            unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) }
        })
    }

    #[tokio::test]
    async fn a_tool_that_another_program_suspends_for_a_moment_runs_once_that_lets_go() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-held-shortly");
        let mut other = None;
        let mut child = spawn_with(&mut command(&tool, &place, "hold-tree"), |job, child| {
            job.assign(child)?;
            other = Some(suspended_by_another_program(child, Duration::from_millis(100), &place));
            Ok(())
        }, |_| true).expect("it was only held for a moment").unwrap();
        // Claws took back its own suspension and no other: the last one was left to its owner.
        assert_eq!(other.unwrap().join().unwrap(), 1);
        let descendant = reported_child(&mut child).await;
        assert!(descendant.in_job(&child.tree()));
        child.kill().await.unwrap();
        assert!(descendant.ends_within(SOON));
    }

    #[tokio::test]
    async fn a_stop_that_comes_while_another_program_holds_a_tool_ends_it() {
        let tool = tool_or_skip!();
        let place = Place::new("owned-held-stopped");
        let (mut other, mut stop) = (None, None);
        let mut child = spawn_with(&mut command(&tool, &place, "hold-tree"), |job, child| {
            job.assign(child)?;
            other = Some(suspended_by_another_program(child, Duration::from_millis(150), &place));
            Ok(())
        }, |tree| {
            stop = Some(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                tree.terminate();
            }));
            true
        }).expect("it was only held for a moment").unwrap();
        tokio::time::timeout(SOON, child.wait()).await.expect("it ends").unwrap();
        assert!(child.tree().gone());
        stop.unwrap().join().unwrap();
        other.unwrap().join().unwrap();
    }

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
        assert!(refused.is_err_and(|error| error.to_string().contains("interfered")), "a tool that is still suspended was taken for a running one");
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

    /// Not a test: starts many tools at once, as Claws does, and prints what is known about each
    /// one that is refused. Then it holds some more as they are created, without running them, and
    /// prints whether another program suspends their only thread meanwhile, and for how long.
    ///
    /// `CLAWS_STARTS` is how many to start. `CLAWS_START_TOOL` is another copy of the fixture tool.
    /// With `CLAWS_START_JOB` all of it happens inside one more job.
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn what_other_programs_do_to_new_tools() {
        const AT_ONCE: usize = 12;
        const HELD: Duration = Duration::from_millis(2500);
        let Some(starts) = std::env::var("CLAWS_STARTS").ok().and_then(|n| n.parse::<usize>().ok()) else { return };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        if std::env::var_os("CLAWS_START_JOB").is_some() {
            let mut again = Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", "owned_process::tests::what_other_programs_do_to_new_tools", "--ignored", "--nocapture"]).env_remove("CLAWS_START_JOB");
            let status = runtime.block_on(async { spawn(&mut again).unwrap().wait().await }).unwrap();
            assert!(status.success());
            return;
        }
        let tool = std::env::var_os("CLAWS_START_TOOL").map(PathBuf::from).or_else(fixture_tool).unwrap();
        let _inside = runtime.enter();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let began = Instant::now();
        let refused: usize = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..AT_ONCE)
                .map(|_| {
                    let (tool, next, runtime) = (&tool, &next, &runtime);
                    scope.spawn(move || {
                        let _inside = runtime.enter();
                        let mut refused = 0;
                        while next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < starts {
                            let place = Place::new("start-many");
                            let mut command = command(tool, &place, "fail");
                            command.stdout(Stdio::null()).stderr(Stdio::null());
                            match spawn(&mut command) {
                                Ok(mut child) => {
                                    assert_eq!(runtime.block_on(child.wait()).unwrap().code(), Some(1));
                                    assert!(place.ran());
                                }
                                Err(error) => {
                                    refused += 1;
                                    eprintln!("  refused: {error}; its code ran: {}", place.ran());
                                }
                            }
                        }
                        refused
                    })
                })
                .collect();
            workers.into_iter().map(|worker| worker.join().unwrap()).sum()
        });
        println!("STARTS {starts}, refused {refused}, in {:?}", began.elapsed());

        let suspensions: Vec<Vec<(Duration, u16)>> = std::thread::scope(|scope| {
            let held: Vec<_> = (0..AT_ONCE * 4)
                .map(|_| {
                    let (tool, runtime) = (&tool, &runtime);
                    scope.spawn(move || {
                        let _inside = runtime.enter();
                        let place = Place::new("start-held");
                        let job = job::Job::new().unwrap();
                        let child = job::create_suspended(command(tool, &place, "fail").kill_on_drop(true)).unwrap();
                        job.assign(&child).unwrap();
                        let process = HANDLE(child.raw_handle().unwrap());
                        let (began, mut seen) = (Instant::now(), vec![(Duration::ZERO, 1)]);
                        while began.elapsed() < HELD {
                            let threads = job::threads(process).unwrap();
                            let suspended = threads.iter().map(|thread| thread.SuspendCount).max().unwrap() + (threads.len() as u16 - 1) * 100;
                            if seen.last().unwrap().1 != suspended {
                                seen.push((began.elapsed(), suspended));
                            }
                            std::thread::sleep(Duration::from_micros(100));
                        }
                        assert!(!place.ran());
                        seen
                    })
                })
                .collect();
            held.into_iter().map(|held| held.join().unwrap()).collect()
        });
        let mut lengths: Vec<Duration> = suspensions.iter().flat_map(|seen| seen.windows(2)).filter(|two| two[0].1 > 1).map(|two| two[1].0 - two[0].0).collect();
        lengths.sort();
        println!(
            "HELD {}: {} were suspended by another program, {} times in all; still at the end: {}; for {:?}",
            suspensions.len(),
            suspensions.iter().filter(|seen| seen.len() > 1).count(),
            lengths.len(),
            suspensions.iter().filter(|seen| seen.last().unwrap().1 != 1).count(),
            lengths,
        );
        println!("HELD in detail: {:?}", &suspensions[..6]);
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
