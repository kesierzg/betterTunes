//! The front end the engine runs under: the `bt` command in a terminal, a
//! server answering a GUI, or any other program. The engine never reads the
//! terminal or draws on it itself: it asks its questions, reports progress
//! and prints its messages through the [`Host`] set with [`set`].
//!
//! Without a host set, nobody is asked anything (questions come back
//! unanswered, as they do for `bt` without a terminal) and messages go to
//! standard error.

use std::io;
use std::sync::OnceLock;

/// Progress of a long operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// A new stage starts, such as "Reading the device".
    Step(String),
    /// `done` of `total` items of the stage `label`; `detail` names the
    /// current item (a song, a file) or is empty.
    Update { label: String, done: usize, total: usize, detail: String },
    /// The current stage is over.
    End,
}

/// What a front end provides. Every question may return `Ok(None)`: no one
/// can answer, and the engine then refuses or takes the safe choice, as it
/// says in each case.
pub trait Host: Send + Sync {
    /// Whether someone is there to answer questions.
    fn interactive(&self) -> bool;
    /// Whether that someone sits at a terminal, which programs the engine
    /// starts (ssh) can ask in themselves.
    fn has_terminal(&self) -> bool {
        false
    }
    /// A yes/no question; `default` is what Enter means.
    fn confirm(&self, prompt: &str, default: bool) -> io::Result<Option<bool>>;
    /// Pick any of `items`; `picked` marks the ones ticked at first.
    /// Returns the indexes chosen.
    fn choose_many(&self, prompt: &str, items: &[String], picked: &[bool])
        -> io::Result<Option<Vec<usize>>>;
    /// Pick one of `items`, starting at `default`.
    fn choose_one(&self, prompt: &str, items: &[String], default: usize)
        -> io::Result<Option<usize>>;
    /// A line of text, such as an account's name.
    fn text(&self, prompt: &str) -> io::Result<Option<String>>;
    /// A secret, such as a server password.
    fn password(&self, prompt: &str) -> io::Result<Option<String>>;
    /// Progress of the current operation.
    fn progress(&self, progress: Progress);
    /// A message for the person: a warning, a hint, a stage finished.
    /// The terminal host prints it to standard error.
    fn note(&self, text: &str);
    /// Output that is the operation's result (a listing, a report). The
    /// terminal host prints it to standard output.
    fn say(&self, text: &str);
}

/// Asks nobody; messages go to standard error and output to standard
/// output.
pub struct Unattended;

impl Host for Unattended {
    fn interactive(&self) -> bool {
        false
    }
    fn confirm(&self, _: &str, _: bool) -> io::Result<Option<bool>> {
        Ok(None)
    }
    fn choose_many(&self, _: &str, _: &[String], _: &[bool]) -> io::Result<Option<Vec<usize>>> {
        Ok(None)
    }
    fn choose_one(&self, _: &str, _: &[String], _: usize) -> io::Result<Option<usize>> {
        Ok(None)
    }
    fn text(&self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn password(&self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn progress(&self, progress: Progress) {
        if let Progress::Step(text) = progress {
            eprintln!("{text}...");
        }
    }
    fn note(&self, text: &str) {
        eprintln!("{text}");
    }
    fn say(&self, text: &str) {
        println!("{text}");
    }
}

static HOST: OnceLock<Box<dyn Host>> = OnceLock::new();

/// Sets the host, once, before the engine is used. Returns false if one was
/// set already.
pub fn set(host: Box<dyn Host>) -> bool {
    HOST.set(host).is_ok()
}

/// The host set with [`set`], or [`Unattended`].
pub fn get() -> &'static dyn Host {
    static FALLBACK: Unattended = Unattended;
    match HOST.get() {
        Some(h) => h.as_ref(),
        None => &FALLBACK,
    }
}

/// A message through the host: `note!("bt: {e}")`, like `eprintln!`.
#[macro_export]
macro_rules! note {
    () => { $crate::host::get().note("") };
    ($($arg:tt)*) => { $crate::host::get().note(&format!($($arg)*)) };
}

/// Result output through the host: `say!("{name}")`, like `println!`.
#[macro_export]
macro_rules! say {
    () => { $crate::host::get().say("") };
    ($($arg:tt)*) => { $crate::host::get().say(&format!($($arg)*)) };
}
