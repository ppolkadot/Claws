//! For tests: what is known about a tool that Claws created and then refused to run, printed
//! where that happens. Looks only; it never suspends, resumes or ends anything.
use std::{
    cell::RefCell,
    io,
    time::{Duration, Instant},
};

use windows::{
    core::BOOL,
    Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0},
        System::{
            Diagnostics::ProcessSnapshotting::PSS_THREAD_ENTRY,
            JobObjects::{IsProcessInJob, JobObjectExtendedLimitInformation, QueryInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION},
            Threading::{GetCurrentProcess, GetExitCodeProcess, WaitForSingleObject},
        },
    },
};

use super::{job, OwnedChild};

/// One thread of a new process, as a snapshot shows it.
#[derive(Clone, Debug, PartialEq)]
struct Thread {
    id: u32,
    owner: u32,
    suspended: u16,
    flags: i32,
    start: usize,
}

impl From<&PSS_THREAD_ENTRY> for Thread {
    fn from(thread: &PSS_THREAD_ENTRY) -> Self {
        Self {
            id: thread.ThreadId,
            owner: thread.ProcessId,
            suspended: thread.SuspendCount,
            flags: thread.Flags.0,
            start: thread.Win32StartAddress as usize,
        }
    }
}

#[derive(Default)]
struct Attempt {
    before: Vec<Thread>,
    prior: Option<u32>,
}

thread_local!(static ATTEMPT: RefCell<Attempt> = RefCell::default());

/// The snapshot that the thread to resume is taken from.
pub fn threads_before(threads: &[PSS_THREAD_ENTRY]) {
    ATTEMPT.set(Attempt { before: threads.iter().map(Thread::from).collect(), prior: None });
}

/// What `ResumeThread` returned.
pub fn resumed(prior: u32) {
    ATTEMPT.with_borrow_mut(|attempt| attempt.prior = Some(prior));
}

fn in_job(process: HANDLE, job: Option<HANDLE>) -> io::Result<bool> {
    let mut inside = BOOL::default();
    unsafe { IsProcessInJob(process, job, &mut inside) }?;
    Ok(inside.as_bool())
}

/// The job this process itself runs in, if any: tools are in it too.
fn outer_job() -> String {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    match in_job(unsafe { GetCurrentProcess() }, None) {
        Ok(true) => match unsafe { QueryInformationJobObject(None, JobObjectExtendedLimitInformation, (&raw mut limits).cast(), size_of_val(&limits) as u32, None) } {
            Ok(()) => format!("yes, limits {:#x}", limits.BasicLimitInformation.LimitFlags.0),
            Err(error) => format!("yes, limits unknown ({error})"),
        },
        other => format!("{other:?}"),
    }
}

/// Follows the process for a second after `error`, and prints what was seen.
pub fn print(child: &OwnedChild, error: &io::Error) {
    let began = Instant::now();
    let Some(process) = child.child.raw_handle().map(HANDLE) else { return };
    let Attempt { before, prior } = ATTEMPT.take();
    let mut seen = vec![
        format!("error: {error} (Windows: {:?})", error.raw_os_error()),
        format!("process {:?}, previous suspend count {prior:?}, threads before {before:x?}", child.child.id()),
        format!("in its job: {:?}; Claws in a job: {}", in_job(process, Some(child.tree.0.job.handle())), outer_job()),
    ];
    let mut last = None;
    let ended = loop {
        let now = job::threads(process).map(|threads| threads.iter().map(Thread::from).collect::<Vec<_>>()).map_err(|error| error.to_string());
        if last.as_ref() != Some(&now) {
            seen.push(format!("after {:?}: {now:x?}", began.elapsed()));
            last = Some(now);
        }
        if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
            break true;
        }
        if began.elapsed() > Duration::from_secs(1) || seen.len() > 40 {
            break false;
        }
        std::thread::sleep(Duration::from_micros(200));
    };
    let mut code = 0;
    let exit = unsafe { GetExitCodeProcess(process, &mut code) }.map(|()| code);
    seen.push(format!("ended by itself: {ended}, exit code {exit:?}, after {:?}", began.elapsed()));
    eprintln!("START REFUSED at {:?}\n  {}", std::time::SystemTime::now(), seen.join("\n  "));
}
