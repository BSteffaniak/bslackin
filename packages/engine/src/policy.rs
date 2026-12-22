//! The write policy for headless callers.
//!
//! It keeps agents inside limits the user chose. It is not a sandbox: a
//! process that can edit bslackin's configuration can change it.

use bslackin_config::{Policy, WriteOp};

use crate::Place;

/// Check a write; `Err` says why it is refused and how to allow it.
///
/// # Errors
///
/// * The reason, in one sentence
pub fn check(policy: &Policy, op: WriteOp, place: Option<&Place>) -> Result<(), String> {
    if policy.read_only {
        return Err(format!(
            "this profile is read-only, so `{op}` is refused; the user can allow writes with \
             `bslackin policy set --write`"
        ));
    }
    if let Some(operations) = &policy.operations
        && !operations.contains(&op)
    {
        return Err(format!("the policy does not allow `{op}`"));
    }
    if let (Some(channels), Some(place)) = (&policy.channels, place)
        && !channels.iter().any(|entry| place.matches(entry))
    {
        return Err(format!(
            "the policy does not allow writing to {}",
            place.label
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn place(id: &str, user: Option<&str>, label: &str) -> Place {
        Place {
            id: Some(id.into()),
            user: user.map(Into::into),
            label: label.into(),
        }
    }

    fn writable(channels: Option<&[&str]>, operations: Option<&[WriteOp]>) -> Policy {
        Policy {
            read_only: false,
            channels: channels.map(|c| c.iter().map(|&c| c.to_owned()).collect()),
            operations: operations.map(|o| o.iter().copied().collect::<BTreeSet<_>>()),
        }
    }

    #[test]
    fn the_default_refuses_everything() {
        for op in WriteOp::ALL {
            assert!(check(&Policy::default(), op, None).is_err());
        }
    }

    #[test]
    fn channels_match_by_name_handle_or_id() {
        let general = place("C1", None, "#general");
        let ann = place("D1", Some("U1"), "@ann");
        for (entry, allows) in [
            ("#general", &general),
            ("C1", &general),
            ("@ann", &ann),
            ("U1", &ann),
            ("D1", &ann),
        ] {
            let policy = writable(Some(&[entry]), None);
            assert!(
                check(&policy, WriteOp::Send, Some(allows)).is_ok(),
                "{entry}"
            );
        }
        let policy = writable(Some(&["#general"]), None);
        assert!(check(&policy, WriteOp::Send, Some(&ann)).is_err());
        // Close names are not matches.
        let policy = writable(Some(&["#gen", "general2"]), None);
        assert!(check(&policy, WriteOp::Send, Some(&general)).is_err());
        assert!(check(&writable(Some(&[]), None), WriteOp::Send, Some(&general)).is_err());
    }

    #[test]
    fn operations_are_limited() {
        let policy = writable(None, Some(&[WriteOp::React]));
        let general = place("C1", None, "#general");
        assert!(check(&policy, WriteOp::React, Some(&general)).is_ok());
        assert!(check(&policy, WriteOp::Send, Some(&general)).is_err());
        assert!(check(&policy, WriteOp::Status, None).is_err());
    }
}
