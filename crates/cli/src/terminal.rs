//! The engine's host for `bt` in a terminal: questions with dialoguer,
//! progress as a one-line bar, messages to standard error and output to
//! standard output. Without a terminal on standard input, no question is
//! asked (the engine then refuses, or says which option to pass).

use crate::progress::Bar;
use bettertunes_engine::host::{Host, Progress};
use dialoguer::theme::ColorfulTheme;
use std::io::{self, IsTerminal};
use std::sync::Mutex;

pub struct Terminal {
    bar: Mutex<Bar>,
}

impl Terminal {
    pub fn new() -> Terminal {
        Terminal { bar: Mutex::new(Bar::new()) }
    }

    /// Ends a drawn bar, so a question or message starts on its own line.
    fn clear_bar(&self) {
        if let Ok(mut bar) = self.bar.lock() {
            bar.end_line();
        }
    }
}

fn io_err(e: dialoguer::Error) -> io::Error {
    match e {
        dialoguer::Error::IO(e) => e,
    }
}

impl Host for Terminal {
    fn interactive(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn has_terminal(&self) -> bool {
        self.interactive()
    }

    fn confirm(&self, prompt: &str, default: bool) -> io::Result<Option<bool>> {
        if !self.interactive() {
            return Ok(None);
        }
        self.clear_bar();
        dialoguer::Confirm::new()
            .with_prompt(prompt)
            .default(default)
            .interact()
            .map(Some)
            .map_err(io_err)
    }

    fn choose_many(
        &self,
        prompt: &str,
        items: &[String],
        picked: &[bool],
    ) -> io::Result<Option<Vec<usize>>> {
        if !self.interactive() {
            return Ok(None);
        }
        self.clear_bar();
        dialoguer::MultiSelect::with_theme(&ColorfulTheme::default())
            .with_prompt(prompt)
            .items(items)
            .defaults(picked)
            .max_length(20)
            .interact_opt()
            .map_err(io_err)
    }

    fn choose_one(
        &self,
        prompt: &str,
        items: &[String],
        default: usize,
    ) -> io::Result<Option<usize>> {
        if !self.interactive() {
            return Ok(None);
        }
        self.clear_bar();
        dialoguer::Select::with_theme(&ColorfulTheme::default())
            .with_prompt(prompt)
            .items(items)
            .default(default)
            .interact_opt()
            .map_err(io_err)
    }

    fn text(&self, prompt: &str) -> io::Result<Option<String>> {
        if !self.interactive() {
            return Ok(None);
        }
        self.clear_bar();
        dialoguer::Input::<String>::new()
            .with_prompt(prompt)
            .allow_empty(true)
            .interact_text()
            .map(Some)
            .map_err(io_err)
    }

    fn password(&self, prompt: &str) -> io::Result<Option<String>> {
        if !self.interactive() {
            return Ok(None);
        }
        self.clear_bar();
        dialoguer::Password::new()
            .with_prompt(prompt)
            .interact()
            .map(Some)
            .map_err(io_err)
    }

    fn progress(&self, progress: Progress) {
        let Ok(mut bar) = self.bar.lock() else { return };
        match progress {
            Progress::Step(text) => bar.step(&text),
            Progress::Update { label, done, total, detail } => {
                bar.update(&label, done, total, &detail)
            }
            Progress::End => bar.end_line(),
        }
    }

    fn note(&self, text: &str) {
        self.clear_bar();
        eprintln!("{text}");
    }

    fn say(&self, text: &str) {
        self.clear_bar();
        println!("{text}");
    }
}
