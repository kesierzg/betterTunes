//! Progress of a long operation, sent to the [`Host`](crate::host::Host):
//! the terminal draws it as a bar, a GUI as it likes.

use crate::host::{self, Progress};

pub struct Bar {
    /// An update was sent and the stage hasn't been ended.
    open: bool,
}

impl Bar {
    pub fn new() -> Bar {
        Bar { open: false }
    }

    /// A new stage, ending any in progress.
    pub fn step(&mut self, text: &str) {
        self.end_line();
        host::get().progress(Progress::Step(text.to_owned()));
    }

    pub fn update(&mut self, label: &str, done: usize, total: usize, detail: &str) {
        self.open = true;
        host::get().progress(Progress::Update {
            label: label.to_owned(),
            done,
            total,
            detail: detail.to_owned(),
        });
    }

    /// Ends the stage in progress, if any.
    pub fn end_line(&mut self) {
        if self.open {
            host::get().progress(Progress::End);
            self.open = false;
        }
    }
}

impl Default for Bar {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.end_line();
    }
}
