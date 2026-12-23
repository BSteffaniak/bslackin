//! The browser and the clipboard.

/// Open a link in the browser.
///
/// Links come from other people's messages, so only ones a browser or mail
/// program handles are opened, never files or other programs' schemes.
///
/// # Errors
///
/// * A message when the link is of another kind or nothing opens it
pub fn open_url(url: &str) -> Result<(), String> {
    if !is_web(url) {
        return Err("it is not a web or mail link".to_owned());
    }
    if cfg!(test) {
        return Ok(());
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

fn is_web(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// Put text on the clipboard.
///
/// # Errors
///
/// * A message when there is no clipboard
pub fn copy(text: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    bmux_clipboard::copy_text(text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(is_web("HTTPS://acme.example"));
        assert!(is_web("mailto:ann@acme.example"));
        assert!(!is_web("file:///etc/passwd"));
        assert!(!is_web("-a Calculator"));
    }
}
