//! Asking the person at the terminal.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;

pub fn is_interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

pub fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    std::io::stderr().flush()?;
    read_line()
}

fn read_line() -> Result<String> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Hides what is typed while it exists.
struct Hidden;

impl Hidden {
    fn new() -> Self {
        let _ = Process::new("stty").arg("-echo").status();
        Self
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let _ = Process::new("stty").arg("echo").status();
        eprintln!();
    }
}

/// Prompt without showing what is typed.
pub fn prompt_secret(label: &str) -> Result<String> {
    let _hidden = std::io::stdin().is_terminal().then(Hidden::new);
    prompt(label)
}

pub fn open_browser(url: &str) -> bool {
    let (program, arguments): (_, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    Process::new(program)
        .args(arguments)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

/// Waits for something to be typed, pasted, or just copied.
///
/// Only what is copied while waiting counts, and only if it looks like what is
/// asked for. Anything else on the clipboard is ignored.
pub struct Asker {
    /// Whether copying is enough.
    pub watches: bool,
    copied: Option<String>,
}

impl Asker {
    pub fn new() -> Self {
        let started = Instant::now();
        let copied = clipboard();
        // macOS may ask the person whether this program may look, each time it
        // does. A slow answer means that it did: once is enough.
        let watches =
            cfg!(all(feature = "tui", unix)) && started.elapsed() < Duration::from_millis(700);
        Self { watches, copied }
    }

    /// Ask for something that `fits`. An empty answer means Enter was pressed.
    pub fn ask(&mut self, label: &str, secret: bool, fits: fn(&str) -> bool) -> Result<String> {
        let _hidden = (secret && std::io::stdin().is_terminal()).then(Hidden::new);
        eprint!("{label}");
        std::io::stderr().flush()?;
        while self.watches && !typed()? {
            if let Some(text) = self.noticed(clipboard(), fits) {
                eprint!("copied");
                if !secret {
                    eprintln!(": {text}");
                }
                return Ok(text);
            }
        }
        read_line()
    }

    /// What is on the clipboard now, if it is new and fits.
    fn noticed(&mut self, now: Option<String>, fits: fn(&str) -> bool) -> Option<String> {
        if now.is_none() || now == self.copied {
            return None;
        }
        self.copied.clone_from(&now);
        now.filter(|text| fits(text))
    }
}

/// Whether a line was typed; waits a moment for it.
#[cfg(all(feature = "tui", unix))]
fn typed() -> Result<bool> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    if !is_interactive() {
        return Ok(true);
    }
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    let moment = Timespec {
        tv_sec: 0,
        tv_nsec: 300_000_000,
    };
    match poll(&mut fds, Some(&moment)) {
        Ok(ready) => Ok(ready > 0),
        Err(rustix::io::Errno::INTR) => Ok(false),
        Err(e) => Err(std::io::Error::from(e).into()),
    }
}

#[cfg(not(all(feature = "tui", unix)))]
#[allow(clippy::unnecessary_wraps)] // the same signature as when watching
const fn typed() -> Result<bool> {
    Ok(true)
}

#[cfg(all(feature = "tui", unix))]
fn clipboard() -> Option<String> {
    let text = bmux_clipboard::read_text().ok()?;
    let text = text.trim();
    // Nothing asked for is longer, and nothing else should be kept around.
    (text.len() < 400).then(|| text.to_owned())
}

#[cfg(not(all(feature = "tui", unix)))]
const fn clipboard() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use bslackin_engine::login;

    use super::Asker;

    #[test]
    fn only_new_text_that_fits_is_taken_from_the_clipboard() {
        let mut asker = Asker {
            watches: true,
            copied: Some("1111111111.1111111111".to_owned()),
        };
        let mut noticed = |text: &str| {
            let fits = login::is_copied_client_id;
            asker.noticed(Some(text.to_owned()), fits).is_some()
        };
        assert!(!noticed("1111111111.1111111111"), "was there before");
        assert!(!noticed("3.14"));
        assert!(!noticed("my password"));
        assert!(noticed("2222222222.2222222222"));
        assert!(!noticed("2222222222.2222222222"), "taken already");
    }
}
