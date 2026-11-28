//! A one-line progress bar for the terminal: `Copying [#####-----] 12/157 Song`.
//! Without a terminal, it prints a line every 10% instead.

use std::io::{IsTerminal, Write};

pub struct Bar {
    tty: bool,
    /// The bar line is drawn and needs ending before other output.
    open: bool,
    label: String,
    last_tenth: usize,
}

impl Bar {
    pub fn new() -> Bar {
        Bar {
            tty: std::io::stderr().is_terminal(),
            open: false,
            label: String::new(),
            last_tenth: usize::MAX,
        }
    }

    /// Prints a stage, ending any bar in progress.
    pub fn step(&mut self, text: &str) {
        self.end_line();
        eprintln!("{text}...");
    }

    pub fn update(&mut self, label: &str, done: usize, total: usize, detail: &str) {
        let total = total.max(1);
        if label != self.label {
            self.end_line();
            self.label = label.to_owned();
            self.last_tenth = usize::MAX;
        }
        if !self.tty {
            let tenth = done * 10 / total;
            if tenth != self.last_tenth {
                self.last_tenth = tenth;
                eprintln!("  {label}: {done} of {total}");
            }
            return;
        }
        let width = ratatui::crossterm::terminal::size().map_or(80, |(w, _)| w as usize);
        let line = render(label, done, total, detail, width);
        eprint!("\r{line}\x1b[K");
        let _ = std::io::stderr().flush();
        self.open = true;
    }

    /// Ends the bar line, if one is drawn.
    pub fn end_line(&mut self) {
        if self.open {
            eprintln!();
            self.open = false;
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.end_line();
    }
}

/// `label [####------] done/total detail`, cut to `width` characters.
fn render(label: &str, done: usize, total: usize, detail: &str, width: usize) -> String {
    const BAR: usize = 24;
    let filled = (done * BAR / total).min(BAR);
    let mut line = format!(
        "{label} [{}{}] {done}/{total} {detail}",
        "#".repeat(filled),
        "-".repeat(BAR - filled)
    );
    if line.chars().count() >= width {
        line = line.chars().take(width.saturating_sub(1)).collect();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_bars() {
        assert_eq!(
            render("Copying", 6, 24, "Song", 80),
            "Copying [######------------------] 6/24 Song"
        );
        assert_eq!(
            render("Copying", 6, 24, "A long song title", 20)
                .chars()
                .count(),
            19
        );
    }
}
