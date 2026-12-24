//! The engine's host for a job that `bt serve` runs: `bt` itself, started
//! with [`HOST_VAR`] set. Progress, questions, messages and output go to
//! `serve` as JSON, one object a line on standard output; answers come
//! back on standard input. What programs bt starts print (ssh, ffmpeg)
//! is caught and passed on as messages, so it can't get between them.

use bettertunes_engine::host::{Host, Progress};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

/// Set by `bt serve` for the jobs it starts.
pub const HOST_VAR: &str = "BT_JOB";
/// The devices the job works on, one ID a line, so two jobs can't use one
/// device at once, even from two servers.
pub const DEVICES_VAR: &str = "BT_JOB_DEVICES";

struct Link {
    /// Events to `serve`.
    events: Mutex<File>,
    /// Its answers, with the number of the last question.
    answers: Mutex<(BufReader<File>, u64)>,
}

static LINK: OnceLock<Link> = OnceLock::new();

fn send(event: Value) {
    if let Some(link) = LINK.get() {
        if let Ok(mut f) = link.events.lock() {
            // When the server is gone the job goes on by itself.
            let _ = f.write_all(format!("{event}\n").as_bytes());
        }
    }
}

/// Whether bt was started as a job.
pub fn wanted() -> bool {
    std::env::var_os(HOST_VAR).is_some()
}

/// The job's end of the link; [`Job::finish`] sends what's left.
pub struct Job {
    caught: Option<JoinHandle<()>>,
    /// Held until the job ends.
    _locks: Vec<File>,
}

fn dup(fd: i32) -> io::Result<File> {
    // SAFETY: fcntl returns a new descriptor, owned by no one else.
    unsafe {
        let new = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if new < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from(OwnedFd::from_raw_fd(new)))
    }
}

fn point(from: &File, to: i32) -> io::Result<()> {
    // SAFETY: both descriptors are open.
    if unsafe { libc::dup2(from.as_raw_fd(), to) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Takes standard input and output for the link and gives the rest of the
/// program others.
pub fn start() -> io::Result<Job> {
    let devices = std::env::var(DEVICES_VAR).unwrap_or_default();
    // Programs bt starts, and bt as ssh's askpass, aren't jobs.
    std::env::remove_var(HOST_VAR);
    std::env::remove_var(DEVICES_VAR);
    let events = dup(1)?;
    let answers = dup(0)?;
    let mut ends = [0i32; 2];
    // SAFETY: `ends` has room for both descriptors, which are ours alone.
    let (read, write) = unsafe {
        if libc::pipe(ends.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
    };
    // Not for the programs bt starts, or the pipe would stay open.
    for f in [&read, &write] {
        // SAFETY: an open descriptor.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    point(&File::open("/dev/null")?, 0)?;
    point(&write, 1)?;
    point(&write, 2)?;
    drop(write);
    let _ = LINK.set(Link {
        events: Mutex::new(events),
        answers: Mutex::new((BufReader::new(answers), 0)),
    });
    let caught = std::thread::spawn(move || {
        let mut from = BufReader::new(read);
        let mut line = Vec::new();
        while matches!(from.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            let text = String::from_utf8_lossy(&line);
            message(text.trim_end());
            line.clear();
        }
    });
    let mut locks = Vec::new();
    for id in devices.lines().filter(|l| !l.is_empty()) {
        locks.push(lock(id)?);
    }
    Ok(Job { caught: Some(caught), _locks: locks })
}

/// Says there's a job on this device, or fails if there is one already.
fn lock(id: &str) -> io::Result<File> {
    let dir = bettertunes_core::profile::data_dir().map_err(io::Error::other)?.join("locks");
    std::fs::create_dir_all(&dir)?;
    let name: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let file = File::options().create(true).truncate(false).write(true).open(dir.join(name))?;
    // SAFETY: an open descriptor; the lock goes when it's closed.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::other(
            "another betterTunes job is still working on this device; wait for it to finish",
        ));
    }
    Ok(file)
}

impl Job {
    /// Sends what was caught last.
    pub fn finish(mut self) {
        let _ = io::stdout().flush();
        if let Ok(null) = File::options().write(true).open("/dev/null") {
            // With the pipe's ends closed, the thread comes to an end...
            let _ = point(&null, 1);
            let _ = point(&null, 2);
        }
        if let Some(t) = self.caught.take() {
            // ... unless a program bt started still holds one.
            for _ in 0..20 {
                if t.is_finished() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// A message, without the "bt: " that says in a terminal whose it is.
fn message(text: &str) {
    send(json!({ "event": "message", "text": text.strip_prefix("bt: ").unwrap_or(text) }));
}

/// The command's output, passed on a line at a time.
#[derive(Default)]
pub struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(data);
        while let Some(end) = self.0.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.0.drain(..=end).collect();
            // What was written over in a terminal was shown as progress.
            let line = String::from_utf8_lossy(&line[..end]).into_owned();
            say(line.rsplit('\r').next().unwrap_or(&line).trim_end());
        }
        Ok(data.len())
    }

    /// An unfinished line waits for its end, but tells how far things are.
    fn flush(&mut self) -> io::Result<()> {
        let line = String::from_utf8_lossy(&self.0);
        let now = line.rsplit('\r').next().unwrap_or_default().trim();
        if !now.is_empty() {
            send(json!({ "event": "progress", "state": "step", "label": now }));
        }
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            say(&String::from_utf8_lossy(&self.0));
        }
    }
}

fn say(text: &str) {
    send(json!({ "event": "output", "text": text }));
}

pub struct JobHost;

/// Asks, and waits for the answer. `None` when the server is gone.
fn ask(mut question: Value) -> Option<Value> {
    let link = LINK.get()?;
    let mut answers = link.answers.lock().ok()?;
    answers.1 += 1;
    let id = answers.1;
    question["event"] = json!("question");
    question["question"] = json!(id);
    send(question);
    loop {
        let mut line = String::new();
        // Answers are short; this keeps a broken server from filling memory.
        let n = answers.0.by_ref().take(1 << 20).read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["question"] == json!(id) {
            return Some(v["answer"].clone());
        }
    }
}

fn picks(answer: &Value, count: usize) -> Option<Vec<usize>> {
    answer
        .as_array()?
        .iter()
        .map(|v| v.as_u64().map(|n| n as usize).filter(|&n| n < count))
        .collect()
}

/// An answer of the wrong kind counts as none, so the engine takes the
/// safe choice.
impl Host for JobHost {
    fn interactive(&self) -> bool {
        true
    }

    fn confirm(&self, prompt: &str, default: bool) -> io::Result<Option<bool>> {
        Ok(ask(json!({ "kind": "confirm", "prompt": prompt, "default": default }))
            .and_then(|a| a.as_bool()))
    }

    fn choose_many(
        &self,
        prompt: &str,
        items: &[String],
        picked: &[bool],
    ) -> io::Result<Option<Vec<usize>>> {
        let picked: Vec<usize> =
            picked.iter().enumerate().filter(|(_, &on)| on).map(|(i, _)| i).collect();
        Ok(ask(json!({
            // the keys are a terminal's
            "kind": "choose_many", "prompt": prompt.replace(" (space toggles, enter confirms)", ""),
            "items": items, "default": picked,
        }))
        .and_then(|a| picks(&a, items.len())))
    }

    fn choose_one(
        &self,
        prompt: &str,
        items: &[String],
        default: usize,
    ) -> io::Result<Option<usize>> {
        Ok(ask(json!({
            "kind": "choose_one", "prompt": prompt, "items": items, "default": default,
        }))
        .and_then(|a| a.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n < items.len()))
    }

    fn text(&self, prompt: &str) -> io::Result<Option<String>> {
        Ok(ask(json!({ "kind": "text", "prompt": prompt }))
            .and_then(|a| a.as_str().map(str::to_owned)))
    }

    fn password(&self, prompt: &str) -> io::Result<Option<String>> {
        Ok(ask(json!({ "kind": "password", "prompt": prompt }))
            .and_then(|a| a.as_str().map(str::to_owned)))
    }

    fn progress(&self, progress: Progress) {
        send(match progress {
            Progress::Step(text) => json!({ "event": "progress", "state": "step", "label": text }),
            Progress::Update { label, done, total, detail } => json!({
                "event": "progress", "state": "update", "label": label.trim_end(),
                "done": done, "total": total, "detail": detail,
            }),
            Progress::End => json!({ "event": "progress", "state": "end" }),
        });
    }

    fn note(&self, text: &str) {
        message(text);
    }

    fn say(&self, text: &str) {
        say(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_picks_that_were_offered() {
        assert_eq!(picks(&json!([0, 2]), 3), Some(vec![0, 2]));
        assert_eq!(picks(&json!([]), 3), Some(vec![]));
        assert_eq!(picks(&json!([3]), 3), None);
        assert_eq!(picks(&json!(true), 3), None);
    }
}
