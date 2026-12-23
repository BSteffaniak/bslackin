//! Signing in, profiles and the write policy.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::{Command as Process, Stdio};

use anyhow::Result;
use bslackin_config::{Config, Policy, Profile, SecretBackend, WriteOp};
use bslackin_engine::login::{self, Callback, SignIn, Tokens};
use bslackin_engine::{EngineError, Identity, Session};
use bslackin_secrets::SecretKind;
use serde_json::json;

use crate::args::{LoginArgs, Operation, PolicyCommand, ProfileCommand, Store};
use crate::commands::Context;
use crate::output;

fn is_interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Prompt without showing what is typed.
fn prompt_secret(label: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        return prompt(label);
    }
    let _ = Process::new("stty").arg("-echo").status();
    let answer = prompt(label);
    let _ = Process::new("stty").arg("echo").status();
    eprintln!();
    answer
}

fn open_browser(url: &str) -> bool {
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

/// `Acme Corp` → `acme-corp`.
fn slug(team: &str) -> String {
    let words: Vec<String> = team
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if words.is_empty() {
        "default".to_owned()
    } else {
        words.join("-")
    }
}

pub async fn login(mut context: Context, args: LoginArgs) -> Result<()> {
    let existing = context
        .config
        .resolve_profile(context.options.profile.as_deref())
        .map(|(name, profile)| (name.to_owned(), profile.clone()));
    if args.app_token {
        let (name, profile) = existing.ok_or_else(|| {
            EngineError::NotSignedIn("sign in first with `bslackin login`".to_owned())
        })?;
        return add_app_token(&context, &name, &profile, None).await;
    }

    let base = context.options.base.clone();
    // Only who made the app can open its settings.
    let mut created = false;
    let (tokens, client_id) = if args.token {
        let token = prompt_secret("User OAuth Token (xoxp-…): ")?;
        (Tokens::pasted(&token)?, None)
    } else {
        let known = args
            .client_id
            .or_else(|| existing.as_ref().and_then(|(_, p)| p.client_id.clone()));
        let client_id = if let Some(id) = known {
            id
        } else {
            let (id, new) = create_app()?;
            created = new;
            id
        };
        if !login::is_client_id(&client_id) {
            return Err(EngineError::Invalid(format!(
                "`{client_id}` is not a client ID (they look like 1234567890.1234567890)"
            ))
            .into());
        }
        let tokens = browser(&base, &client_id, args.no_browser).await?;
        (tokens, Some(client_id))
    };

    let identity = tokens.identity(&base).await?;
    let name = context
        .options
        .profile
        .clone()
        .unwrap_or_else(|| slug(&identity.team));
    let previous = context.config.profiles.get(&name).cloned();
    if let Some(previous) = &previous {
        let same = previous
            .team
            .as_ref()
            .is_none_or(|team| *team == identity.team)
            && previous
                .user
                .as_ref()
                .is_none_or(|user| *user == identity.user);
        if !same {
            return Err(EngineError::Invalid(format!(
                "profile `{name}` belongs to another account; choose a new name with --profile"
            ))
            .into());
        }
    }
    let mut profile = previous.unwrap_or_default();
    profile.team = Some(identity.team.clone());
    profile.user = Some(identity.user.clone());
    profile.client_id = client_id.or(profile.client_id);
    match args.store {
        Some(Store::Keychain) => profile.secret_store = SecretBackend::Keychain,
        Some(Store::Vault) => profile.secret_store = SecretBackend::Vault,
        None if profile.secret_store == SecretBackend::Env => {
            profile.secret_store = SecretBackend::Keychain;
        }
        None => {}
    }
    let paths = &context.options.paths;
    let store = bslackin_secrets::open(profile.secret_store, &paths.config);
    tokens.save(store.as_ref(), &name, paths)?;
    context
        .config
        .profiles
        .insert(name.clone(), profile.clone());
    context
        .config
        .default_profile
        .get_or_insert_with(|| name.clone());
    bslackin_config::save(&context.config)?;

    if context.json {
        output::json(&json!({ "profile": name, "team": identity.team, "user": identity.user }))?;
    } else {
        welcome(
            &context,
            &name,
            &profile,
            &identity,
            created.then_some(&tokens),
        )
        .await?;
    }
    Ok(())
}

/// Say who signed in and what can be done next. `created` has the tokens when
/// the app was made just now.
async fn welcome(
    context: &Context,
    name: &str,
    profile: &Profile,
    identity: &Identity,
    created: Option<&Tokens>,
) -> Result<()> {
    let done = format!(
        "Signed in as @{} in {} (profile {name}).",
        identity.user, identity.team
    );
    eprintln!("\n{}", output::clean(&done));
    if profile.policy.read_only {
        eprintln!(
            "Agents and scripts can only read. Allow writes with `bslackin policy set --write`."
        );
    }
    if let Some(client_id) = &profile.client_id {
        eprintln!("Teammates can sign in with `bslackin login --client-id {client_id}`.");
    }
    let store = bslackin_secrets::open(profile.secret_store, &context.options.paths.config);
    let live = store.get(name, SecretKind::App)?.is_some();
    if let Some(tokens) = created.filter(|_| !live) {
        eprintln!("\nLast step: live updates. Press Enter at the prompt to skip it.");
        let added = add_app_token(context, name, profile, tokens.app_id()).await;
        if let Err(e) = added {
            eprintln!("{}", output::clean(&e.to_string()));
            eprintln!("Signed in anyway. Try again with `bslackin login --app-token`.");
        }
    } else if !live {
        eprintln!("For live updates, add an app-level token: `bslackin login --app-token`.");
    }
    Ok(())
}

/// Walk through creating the Slack app; returns its client ID and whether it
/// was made now.
fn create_app() -> Result<(String, bool)> {
    if !is_interactive() {
        return Err(EngineError::Invalid(
            "pass --client-id, or run `bslackin login` in a terminal to create the Slack app"
                .to_owned(),
        )
        .into());
    }
    let url = login::create_app_url();
    eprintln!("bslackin signs in through a Slack app that belongs to your workspace.");
    eprintln!("If a teammate already made one, paste its client ID below. Otherwise:");
    eprintln!("  1. Press Enter to open Slack's page with everything filled in.");
    eprintln!("  2. Choose the workspace, then Next, then Create.");
    eprintln!("  3. Copy the Client ID from the app's Basic Information page.\n");
    let answer = prompt("Client ID, or Enter to open the page: ")?;
    if !answer.is_empty() {
        return Ok((answer, false));
    }
    if !open_browser(&url) {
        eprintln!("Open this address:\n{url}\n");
    }
    Ok((prompt("Client ID: ")?, true))
}

async fn browser(base: &str, client_id: &str, no_browser: bool) -> Result<Tokens> {
    let sign_in = SignIn::new(client_id)?;
    let url = sign_in.url();
    let code = if no_browser {
        eprintln!("Open this address in any browser and approve:\n{url}\n");
        eprintln!("The browser then fails to open a localhost page. Copy that page's address.");
        sign_in.code(&prompt("Address: ")?)?
    } else {
        let callback = Callback::listen().await?;
        if open_browser(&url) {
            eprintln!("Approve bslackin in your browser. If it did not open:\n{url}");
        } else {
            eprintln!("Open this address and approve:\n{url}");
        }
        callback.wait(&sign_in).await?
    };
    Ok(sign_in.finish(base, &code).await?)
}

async fn add_app_token(
    context: &Context,
    name: &str,
    profile: &Profile,
    app_id: Option<&str>,
) -> Result<()> {
    let url = login::app_settings_url(app_id);
    eprintln!("Slack only gives out this token on the app's settings page:");
    if app_id.is_none() {
        eprintln!("First choose your bslackin app there. Then:");
    }
    eprintln!("  1. Under App-Level Tokens, choose Generate Token and Scopes.");
    eprintln!("  2. Name it anything, add the scope connections:write, then Generate.");
    eprintln!("  3. Copy the token (xapp-…) and paste it here. It is not shown as you paste.");
    eprintln!("It carries the events of everyone who uses the app: do not share it.\n");
    if !(is_interactive() && open_browser(&url)) {
        eprintln!("The page: {url}\n");
    }
    let token = prompt_secret("App-level token: ")?;
    if token.is_empty() {
        eprintln!("Skipped. Add it any time with `bslackin login --app-token`.");
        return Ok(());
    }
    let store = bslackin_secrets::open(profile.secret_store, &context.options.paths.config);
    login::save_app_token(&context.options.base, store.as_ref(), name, &token).await?;
    eprintln!("Live updates are on.");
    Ok(())
}

pub async fn logout(mut context: Context, revoke: bool) -> Result<()> {
    let Some((name, profile)) = context
        .config
        .resolve_profile(context.options.profile.as_deref())
        .map(|(name, profile)| (name.to_owned(), profile.clone()))
    else {
        return Err(EngineError::NotSignedIn("no such profile".to_owned()).into());
    };
    if revoke {
        Session::open(&context.config, &context.options)?
            .revoke()
            .await?;
    }
    login::forget(&name, &profile, &context.options.paths)?;
    context.config.profiles.remove(&name);
    if context.config.default_profile.as_deref() == Some(&name) {
        context.config.default_profile = None;
    }
    bslackin_config::save(&context.config)?;
    eprintln!("Removed profile {name}.");
    Ok(())
}

fn named(config: &Config, name: Option<&str>) -> Result<String, EngineError> {
    config
        .resolve_profile(name)
        .map(|(name, _)| name.to_owned())
        .ok_or_else(|| EngineError::NotSignedIn("no such profile; run `bslackin login`".to_owned()))
}

pub fn policy(mut context: Context, command: PolicyCommand) -> Result<()> {
    let name = named(&context.config, context.options.profile.as_deref())?;
    match command {
        PolicyCommand::Show => {
            let policy = &context.config.profiles[&name].policy;
            if context.json {
                return output::json(policy);
            }
            output::line(&describe(policy));
        }
        PolicyCommand::Set {
            read_only,
            channels,
            operations,
            ..
        } => {
            let policy = Policy {
                read_only,
                channels: (!channels.is_empty()).then(|| channels.into_iter().collect()),
                operations: (!operations.is_empty())
                    .then(|| operations.into_iter().map(operation).collect()),
            };
            // Tightening is always fine; loosening is the user's decision,
            // so it needs someone at the terminal.
            if !read_only {
                if !is_interactive() {
                    return Err(EngineError::Policy(
                        "only the user can allow writes: run this in a terminal".to_owned(),
                    )
                    .into());
                }
                eprintln!(
                    "Agents and scripts using profile {name}: {}",
                    describe(&policy)
                );
                if prompt("Type yes to allow this: ")? != "yes" {
                    return Err(EngineError::Policy("not changed".to_owned()).into());
                }
            }
            if let Some(profile) = context.config.profiles.get_mut(&name) {
                profile.policy = policy;
            }
            bslackin_config::save(&context.config)?;
            eprintln!("Saved.");
        }
    }
    Ok(())
}

const fn operation(operation: Operation) -> WriteOp {
    match operation {
        Operation::Send => WriteOp::Send,
        Operation::Edit => WriteOp::Edit,
        Operation::Delete => WriteOp::Delete,
        Operation::React => WriteOp::React,
        Operation::Upload => WriteOp::Upload,
        Operation::MarkRead => WriteOp::MarkRead,
        Operation::Status => WriteOp::Status,
    }
}

fn describe(policy: &Policy) -> String {
    if policy.read_only {
        return "read-only".to_owned();
    }
    let operations = policy.operations.as_ref().map_or_else(
        || "every write".to_owned(),
        |ops| {
            ops.iter()
                .map(|op| op.name())
                .collect::<Vec<_>>()
                .join(", ")
        },
    );
    let channels = policy.channels.as_ref().map_or_else(
        || "every conversation".to_owned(),
        |c| c.iter().map(String::as_str).collect::<Vec<_>>().join(", "),
    );
    format!("{operations} in {channels}")
}

pub fn profile(mut context: Context, command: ProfileCommand) -> Result<()> {
    match command {
        ProfileCommand::List => {
            let default = context.config.resolve_profile(None).map(|(name, _)| name);
            if context.json {
                let profiles: Vec<_> = context
                    .config
                    .profiles
                    .iter()
                    .map(|(name, p)| {
                        json!({
                            "name": name, "team": p.team, "user": p.user,
                            "default": default == Some(name), "read_only": p.policy.read_only,
                        })
                    })
                    .collect();
                return output::json(&profiles);
            }
            for (name, profile) in &context.config.profiles {
                let mark = if default == Some(name) { "*" } else { " " };
                let row = format!(
                    "{mark} {name}  @{} in {}  ({})",
                    profile.user.as_deref().unwrap_or("?"),
                    profile.team.as_deref().unwrap_or("?"),
                    describe(&profile.policy)
                );
                output::line(&output::clean(&row));
            }
        }
        ProfileCommand::Use { name } => {
            let name = named(&context.config, Some(&name))?;
            context.config.default_profile = Some(name);
            bslackin_config::save(&context.config)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn team_names_become_profile_names() {
        assert_eq!(super::slug("Acme Corp, Inc."), "acme-corp-inc");
        assert_eq!(super::slug("日本"), "default");
    }
}
