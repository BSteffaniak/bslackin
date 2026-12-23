//! Times as people write them.

use crate::EngineError;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, macros::format_description};

/// Seconds in `30m`, `2h`, `3d` or `1w`.
#[must_use]
pub fn duration(text: &str) -> Option<i64> {
    let unit = text.chars().last()?;
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return None,
    };
    text[..text.len() - 1]
        .parse::<u32>()
        .ok()
        .and_then(|n| i64::from(n).checked_mul(seconds))
}

/// A Slack timestamp for an age, date (UTC), RFC 3339 time or timestamp.
///
/// # Errors
///
/// * [`EngineError::Invalid`] if it is none of those
pub fn timestamp(text: &str, now: i64) -> Result<String, EngineError> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if text
        .split_once('.')
        .is_some_and(|(a, b)| digits(a) && digits(b))
    {
        return Ok(text.to_owned());
    }
    let day = format_description!("[year]-[month]-[day]");
    duration(text)
        .map(|age| now - age)
        .or_else(|| {
            OffsetDateTime::parse(text, &Rfc3339)
                .ok()
                .map(OffsetDateTime::unix_timestamp)
        })
        .or_else(|| {
            let date = Date::parse(text, day).ok()?;
            Some(date.midnight().assume_utc().unix_timestamp())
        })
        .map(|seconds| format!("{seconds}.000000"))
        .ok_or_else(|| {
            EngineError::Invalid(format!(
                "`{text}` is not a time; use 2h, 3d, 2026-01-31 or 2026-01-31T09:00:00Z"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_is_understood() {
        for (text, expected) in [
            ("2h", "992800.000000"),
            ("1970-01-02", "86400.000000"),
            ("1970-01-01T01:00:00+01:00", "0.000000"),
            ("1718000000.123456", "1718000000.123456"),
        ] {
            assert_eq!(timestamp(text, 1_000_000).unwrap(), expected);
        }
        for text in ["", "h", "soon", "-2h", "2é"] {
            assert!(timestamp(text, 0).is_err(), "{text}");
        }
    }
}
