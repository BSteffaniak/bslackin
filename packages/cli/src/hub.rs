//! Teammates: join codes and the team's hub.

use std::path::PathBuf;

use anyhow::Result;
use bslackin_engine::hub::{Address, Devices, Hub};
use bslackin_engine::invite::Invite;
use bslackin_engine::{Caller, EngineError, shared};
use bslackin_secrets::SecretKind;
use serde_json::json;
use switchy_http::net::TcpListener;

use crate::args::{HubCommand, HubPlace, LoginArgs};
use crate::commands::Context;
use crate::{ask, output, setup};

/// Print how teammates join.
pub fn invite(context: &Context) -> Result<()> {
    let (_, profile) = context.profile()?;
    let Some(client_id) = profile.client_id else {
        return Err(EngineError::Invalid(
            "this profile signed in with a pasted token, so its app is not known; sign in with \
             `bslackin login` first"
                .to_owned(),
        )
        .into());
    };
    let hub = profile.hub;
    let code = Invite { client_id, hub }.code();
    if context.json {
        return output::json(&json!({ "code": code, "command": format!("bslackin join {code}") }));
    }
    output::line(&format!("bslackin join {code}"));
    Ok(())
}

/// Sign in as a join code says. Returns the profile's name.
pub async fn join(context: &mut Context, invite: Invite, mut args: LoginArgs) -> Result<String> {
    args.client_id = Some(invite.client_id);
    let name = setup::sign_in(context, args).await?;
    context.options.profile = Some(name.clone());
    if let Some(hub) = invite.hub {
        // Being signed in is worth keeping even if the hub is down.
        if let Err(e) = connect(context, &hub).await {
            eprintln!("{}", output::clean(&format!("No live updates yet: {e:#}")));
            eprintln!("Try again with `bslackin hub connect {hub}`.");
        }
    }
    Ok(name)
}

pub async fn run(mut context: Context, command: HubCommand) -> Result<()> {
    match command {
        HubCommand::Serve { url, listen, place } => {
            return Box::pin(serve(&context, &url, &listen, place)).await;
        }
        HubCommand::Connect { url } => {
            connect(&mut context, &url).await?;
            eprintln!("Invite teammates with `bslackin invite`.");
        }
        HubCommand::Disconnect => {
            let (name, profile) = context.profile()?;
            let store = bslackin_secrets::open(profile.secret_store, &context.options.paths.config);
            store.delete(&name, SecretKind::Hub)?;
            context.change(&name, |profile| profile.hub = None)?;
            eprintln!("Disconnected.");
        }
        HubCommand::Devices { place } => {
            let devices = Devices::new(&directory(place)?).list()?;
            if context.json {
                let devices: Vec<_> = devices
                    .iter()
                    .map(|d| json!({ "id": d.id, "user": d.user, "since": d.since }))
                    .collect();
                return output::json(&devices);
            }
            for device in devices {
                output::line(&format!("{}  {}", device.id, device.user));
            }
        }
        HubCommand::Revoke { id, place } => {
            let gone = Devices::new(&directory(place)?).revoke(&id)?;
            if gone == 0 {
                return Err(EngineError::NotFound(format!("no computer or person `{id}`")).into());
            }
            eprintln!("Revoked {gone}. Open connections end within half a minute.");
        }
    }
    Ok(())
}

fn directory(place: HubPlace) -> Result<PathBuf, EngineError> {
    place
        .data
        .or_else(|| bslackin_config::state_dir().map(|dir| dir.join("hub")))
        .ok_or_else(|| EngineError::Invalid("no home directory; pass --data".to_owned()))
}

/// Connect the profile to a hub and remember it.
async fn connect(context: &mut Context, url: &str) -> Result<()> {
    if !ask::is_interactive() {
        return Err(EngineError::Policy(
            "connecting to a hub takes a person at a terminal".to_owned(),
        )
        .into());
    }
    let address = Address::parse(url)?;
    let (name, _) = context.profile()?;
    eprintln!(
        "Connecting to {} for live updates. It never gets your Slack token. Slack does send it \
         the messages of everyone who uses the app; it keeps none and only passes on that \
         something is new.",
        output::clean(&address.host())
    );
    let mut options = context.options.clone();
    options.caller = Caller::Interactive;
    let session = bslackin_engine::Session::open(&context.config, &options)?;
    session.connect_hub(&address).await?;
    context.change(&name, |profile| profile.hub = Some(address.to_string()))?;
    eprintln!("Live updates are on.");
    Ok(())
}

async fn serve(context: &Context, url: &str, listen: &str, place: HubPlace) -> Result<()> {
    let address = Address::parse(url)?;
    let token = match std::env::var(SecretKind::App.env_var()) {
        Ok(token) if !token.trim().is_empty() => token.trim().to_owned(),
        _ => stored_app_token(context)?,
    };
    let devices = Devices::new(&directory(place)?);
    // A file that cannot be read is better found now than when someone joins.
    devices.list()?;
    let _reserved = shared::reserve(&context.options.paths, &token)?;
    let hub = Hub::team(&context.options.base, &token, address.clone(), devices);
    if let Err(e) = hub.check().await {
        eprintln!(
            "The hub needs an app-level token with both scopes, connections:write and \
             authorizations:read, from the app's settings page."
        );
        return Err(e.into());
    }
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|e| EngineError::Io(format!("cannot listen on {listen}: {e}")))?;
    eprintln!("Serving {address} on {listen}.");
    eprintln!("Connect with `bslackin hub connect {address}`, then `bslackin invite` teammates.");
    tokio::select! {
        ended = hub.run() => ended?,
        ended = hub.serve(&listener) => ended?,
    }
    Ok(())
}

fn stored_app_token(context: &Context) -> Result<String> {
    let missing = || {
        EngineError::NotSignedIn(format!(
            "set {} to the app's app-level token",
            SecretKind::App.env_var()
        ))
    };
    let (name, profile) = context.profile().map_err(|_| missing())?;
    let store = bslackin_secrets::open(profile.secret_store, &context.options.paths.config);
    let token = store.get(&name, SecretKind::App)?.ok_or_else(missing)?;
    Ok(token.expose().to_owned())
}
