//! Signing in, profiles and the write policy.

use anyhow::Result;
use bslackin_config::{Config, Policy, Profile, SecretBackend, WriteOp};
use bslackin_engine::invite::Invite;
use bslackin_engine::login::{self, Callback, SignIn, Tokens};
use bslackin_engine::{EngineError, Session, shared};
use bslackin_secrets::SecretKind;
use serde_json::json;

use crate::args::{LoginArgs, Operation, PolicyCommand, ProfileCommand, Store};
use crate::ask::{Asker, is_interactive, open_browser, prompt, prompt_secret};
use crate::commands::Context;
use crate::output;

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

/// What creating the app gave.
struct Created {
    client_id: String,
    app_token: Option<String>,
}

enum Start {
    Created(Created),
    Join(Invite),
}

/// Sign in, creating the Slack app if there is none. Returns the profile.
pub async fn login(context: &mut Context, args: LoginArgs) -> Result<String> {
    if args.app_token {
        let (name, profile) = context.profile()?;
        add_app_token(context, &name, &profile).await?;
        return Ok(name);
    }
    let known = context.profile().is_ok_and(|(_, p)| p.client_id.is_some());
    if args.token || args.client_id.is_some() || known {
        return sign_in(context, args).await;
    }
    match create_app()? {
        // Boxed: joining signs in, too.
        Start::Join(invite) => Box::pin(crate::hub::join(context, invite, args)).await,
        Start::Created(created) => {
            let args = LoginArgs {
                client_id: Some(created.client_id),
                ..args
            };
            let (name, tokens) = authorize(context, args).await?;
            if let Some(token) = created.app_token {
                let (_, profile) = context.profile_named(&name)?;
                if let Err(e) =
                    save_app_token(context, &name, &profile, &token, tokens.app_id()).await
                {
                    eprintln!("{}", output::clean(&format!("No live updates yet: {e:#}")));
                }
            }
            welcome(context, &name)?;
            Ok(name)
        }
    }
}

/// Sign in to an app that exists.
pub async fn sign_in(context: &mut Context, args: LoginArgs) -> Result<String> {
    let (name, _) = authorize(context, args).await?;
    welcome(context, &name)?;
    Ok(name)
}

/// Get tokens and save them in a profile.
async fn authorize(context: &mut Context, args: LoginArgs) -> Result<(String, Tokens)> {
    let base = context.options.base.clone();
    let (tokens, client_id) = if args.token {
        let token = prompt_secret("User OAuth Token (xoxp-…): ")?;
        (Tokens::pasted(&token)?, None)
    } else {
        let known = args
            .client_id
            .or_else(|| context.profile().ok().and_then(|(_, p)| p.client_id))
            .unwrap_or_default();
        if !login::is_client_id(&known) {
            return Err(EngineError::Invalid(format!(
                "`{known}` is not a client ID (they look like 1234567890.1234567890)"
            ))
            .into());
        }
        let tokens = browser(&base, &known, args.no_browser).await?;
        (tokens, Some(known))
    };

    let identity = tokens.identity(&base).await?;
    let name = context
        .options
        .profile
        .clone()
        .unwrap_or_else(|| slug(&identity.team));
    let previous = context.config.profiles.get(&name).cloned();
    if let Some(previous) = &previous {
        let same = |old: &Option<String>, new: &str| old.as_deref().is_none_or(|old| old == new);
        if !same(&previous.team, &identity.team) || !same(&previous.user, &identity.user) {
            return Err(EngineError::Invalid(format!(
                "profile `{name}` belongs to another account; choose a new name with --profile"
            ))
            .into());
        }
    }
    let mut profile = previous.unwrap_or_default();
    // Another app's live updates would be about other conversations.
    let moved =
        profile.client_id.is_some() && client_id.is_some() && profile.client_id != client_id;
    profile.team = Some(identity.team);
    profile.user = Some(identity.user);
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
    if moved {
        store.delete(&name, SecretKind::App)?;
        store.delete(&name, SecretKind::Hub)?;
        profile.hub = None;
    }
    tokens.save(store.as_ref(), &name, paths)?;
    context.config.profiles.insert(name.clone(), profile);
    context
        .config
        .default_profile
        .get_or_insert_with(|| name.clone());
    bslackin_config::save(&context.config)?;
    Ok((name, tokens))
}

/// Say who signed in and what can be done next.
fn welcome(context: &Context, name: &str) -> Result<()> {
    let (_, profile) = context.profile_named(name)?;
    let (user, team) = (
        profile.user.as_deref().unwrap_or_default(),
        profile.team.as_deref().unwrap_or_default(),
    );
    if context.json {
        return output::json(&json!({ "profile": name, "team": team, "user": user }));
    }
    let done = format!("Signed in as @{user} in {team} (profile {name}).");
    eprintln!("\n{}", output::clean(&done));
    if profile.policy.read_only {
        eprintln!(
            "Agents and scripts can only read. Allow writes with `bslackin policy set --write`."
        );
    }
    if profile.client_id.is_some() {
        eprintln!("Bring in teammates with `bslackin invite`.");
    }
    Ok(())
}

/// Walk through creating the Slack app, in one visit to its page.
fn create_app() -> Result<Start> {
    if !is_interactive() {
        return Err(EngineError::Invalid(
            "pass --client-id, or run `bslackin login` in a terminal to create the Slack app"
                .to_owned(),
        )
        .into());
    }
    eprintln!("bslackin signs in through a Slack app that belongs to your workspace.");
    eprintln!(
        "Did a teammate send you a join code? Paste it. If not, press Enter to make the app."
    );
    loop {
        let answer = prompt("\nJoin code, or Enter: ")?;
        if answer.is_empty() {
            break;
        }
        match Invite::parse(&answer) {
            Ok(invite) => return Ok(Start::Join(invite)),
            Err(_) if login::is_client_id(&answer) => {
                return Ok(Start::Join(Invite {
                    client_id: answer,
                    hub: None,
                }));
            }
            Err(e) => eprintln!("{e}"),
        }
    }
    let mut asker = Asker::new();
    let url = login::create_app_url();
    if !open_browser(&url) {
        eprintln!("Open this address:\n{url}");
    }
    eprintln!("\nIn your browser, where everything is filled in:");
    eprintln!("  1. Choose the workspace, then Next, then Create.");
    eprintln!("  2. On the page that opens, copy the Client ID.");
    if asker.watches {
        eprintln!("     bslackin notices what you copy; there is no need to paste.");
    }
    let client_id = loop {
        let answer = asker.ask("\nClient ID: ", false, login::is_copied_client_id)?;
        if login::is_client_id(&answer) {
            break answer;
        }
        eprintln!("That is not a client ID (they look like 1234567890.1234567890).");
    };
    eprintln!("\nOn the same page, for live updates:");
    app_token_steps(3);
    let app_token = ask_app_token(&mut asker)?;
    Ok(Start::Created(Created {
        client_id,
        app_token,
    }))
}

fn app_token_steps(first: u8) {
    eprintln!("  {first}. Under App-Level Tokens, choose Generate Token and Scopes.");
    eprintln!(
        "  {}. Name it anything, add the scope connections:write, then Generate.",
        first + 1
    );
    eprintln!("  {}. Copy the token.", first + 2);
    eprintln!("It carries the events of everyone who uses the app: do not share it.");
}

/// Ask for an app-level token; `None` if the person would rather not.
fn ask_app_token(asker: &mut Asker) -> Result<Option<String>> {
    loop {
        let label = "\nApp-level token (hidden), or Enter to skip: ";
        let answer = asker.ask(label, true, login::is_app_token)?;
        if answer.is_empty() {
            eprintln!("Skipped. Add it any time with `bslackin login --app-token`.");
            return Ok(None);
        }
        if login::is_app_token(&answer) {
            return Ok(Some(answer));
        }
        eprintln!("That is not an app-level token (they start with xapp-).");
    }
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

async fn add_app_token(context: &Context, name: &str, profile: &Profile) -> Result<()> {
    if !is_interactive() {
        let token = prompt_secret("App-level token: ")?;
        return save_app_token(context, name, profile, &token, None).await;
    }
    let mut asker = Asker::new();
    let url = login::app_settings_url(None);
    if !open_browser(&url) {
        eprintln!("Open this address: {url}");
    }
    eprintln!("Slack only gives out this token on the app's settings page.");
    eprintln!("  1. Choose your bslackin app.");
    app_token_steps(2);
    if let Some(token) = ask_app_token(&mut asker)? {
        save_app_token(context, name, profile, &token, None).await?;
    }
    Ok(())
}

/// Save an app-level token that belongs to `app_id`, if that is known.
async fn save_app_token(
    context: &Context,
    name: &str,
    profile: &Profile,
    token: &str,
    app_id: Option<&str>,
) -> Result<()> {
    if app_id.is_some_and(|id| id != shared::app_of(token)) {
        return Err(EngineError::Invalid(
            "that app-level token belongs to another app; add the right one with `bslackin login \
             --app-token`"
                .to_owned(),
        )
        .into());
    }
    let store = bslackin_secrets::open(profile.secret_store, &context.options.paths.config);
    login::save_app_token(&context.options.base, store.as_ref(), name, token).await?;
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
