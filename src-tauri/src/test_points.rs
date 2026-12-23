//! Points in the code where a test can act, so that two things happen in an order the test chose.
//! Each is about one download (or data folder), so tests that run side by side do not meet.
use std::{io, sync::Mutex};

type Act = Box<dyn FnOnce() -> io::Result<()> + Send>;
static ACTS: Mutex<Vec<(&'static str, String, Act)>> = Mutex::new(Vec::new());

/// Runs `act` once, on the thread that next reaches `point` for `about`. Where the step there can
/// fail, it fails with the error that `act` returns.
pub fn at(point: &'static str, about: &str, act: impl FnOnce() -> io::Result<()> + Send + 'static) {
    ACTS.lock().unwrap().push((point, about.to_string(), Box::new(act)));
}

pub fn reached(point: &'static str, about: &str) -> io::Result<()> {
    let act = {
        let mut acts = ACTS.lock().unwrap();
        acts.iter().position(|(at, id, _)| *at == point && id == about).map(|index| acts.remove(index).2)
    };
    act.map_or(Ok(()), |act| act())
}
