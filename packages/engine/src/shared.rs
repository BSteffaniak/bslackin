//! One live connection for every bslackin process on this computer.
//!
//! Whichever process comes first holds the connection and serves the others
//! on a local port. When it exits, another one takes over. Nothing keeps
//! running in the background.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;

use bslackin_hub::{Address, Frame, Hub, HubError, follow, random, write_private};
use serde::{Deserialize, Serialize};
use switchy_http::net::TcpListener;
use tokio::sync::mpsc;

use crate::session::key;
use crate::{EngineError, ListenOptions, LiveSource, LiveUpdate, Session};

/// How to reach the process that holds the connection. Only the owner of the
/// file can read it.
#[derive(Serialize, Deserialize)]
struct Meeting {
    address: String,
    secret: String,
}

/// The app an app-level token belongs to: `xapp-1-<app ID>-…`.
#[must_use]
pub fn app_of(token: &str) -> &str {
    token.split('-').nth(2).unwrap_or(token)
}

impl Session {
    pub(crate) async fn listen_shared(
        &self,
        token: &str,
        options: &ListenOptions,
        updates: mpsc::Sender<LiveUpdate>,
    ) -> Result<(), EngineError> {
        let me = self.me().await?.user_id;
        let (tx, mut frames) = mpsc::channel(256);
        let translate = async {
            loop {
                // On a quiet connection only this notices the reader leaving.
                let received = tokio::select! {
                    () = updates.closed() => break,
                    received = frames.recv() => received,
                };
                let update = match received {
                    None => break,
                    Some(Frame::Up) => LiveUpdate::Connected(LiveSource::Socket),
                    Some(Frame::Down { why }) => LiveUpdate::Disconnected(why),
                    Some(Frame::Event { event }) => {
                        if !options.wants(event.channel.as_deref())
                            || !self.is_mine(&event, &me).await?
                        {
                            continue;
                        }
                        LiveUpdate::Event(Box::new(self.live_event(*event).await?))
                    }
                    Some(Frame::Connecting | Frame::Notice { .. }) => continue,
                };
                if updates.send(update).await.is_err() {
                    break;
                }
            }
            drop(frames);
            Ok::<_, EngineError>(())
        };
        let (shared, translated) = tokio::join!(self.share(token, tx), translate);
        translated?;
        shared
    }

    /// Hold the connection, or read it from the process that does.
    async fn share(&self, token: &str, frames: mpsc::Sender<Frame>) -> Result<(), EngineError> {
        let app = key(app_of(token));
        let (lock, meeting) = (self.paths.lock(&app), self.paths.hub(&app));
        let mut failures = 0u32;
        while !frames.is_closed() {
            if let Some(_lock) = claim(&lock)? {
                return Box::pin(lead(&self.base, token, &meeting, &frames)).await;
            }
            let (why, connected) = match meet(&meeting) {
                Some((address, secret)) => match follow(&address, &secret, &frames).await {
                    Ok(why) => (why, true),
                    Err(e) => (e.to_string(), false),
                },
                None => ("the other bslackin is starting".to_owned(), false),
            };
            if connected {
                failures = 0;
                // Until someone takes over, events are missed.
                if frames.send(Frame::Down { why }).await.is_err() {
                    break;
                }
            } else {
                log::debug!("cannot share the live connection yet: {why}");
                // It may just have started; this long means it is stuck.
                failures += 1;
                if failures == 10 && frames.send(Frame::Down { why }).await.is_err() {
                    break;
                }
            }
            tokio::select! {
                () = frames.closed() => break,
                () = tokio::time::sleep(Duration::from_millis(if failures > 10 { 2000 } else { 200 })) => {}
            }
        }
        Ok(())
    }
}

/// Hold the connection until `frames` is dropped.
async fn lead(
    base: &str,
    token: &str,
    meeting: &Path,
    frames: &mpsc::Sender<Frame>,
) -> Result<(), EngineError> {
    let secret = random()?;
    let hub = Hub::local(base, token, &secret);
    let serve = async {
        // Failing to share must not cost this process its live updates.
        let shared = async {
            let failed = |e: std::io::Error| HubError::Io(e.to_string());
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| HubError::Io(e.to_string()))?;
            let address = format!(
                "http://{}",
                listener
                    .local_addr()
                    .map_err(|e| HubError::Io(e.to_string()))?
            );
            let text = serde_json::to_vec(&Meeting { address, secret })
                .map_err(|e| HubError::Io(e.to_string()))?;
            write_private(meeting, &text).map_err(failed)?;
            hub.serve(&listener).await
        };
        if let Err(e) = shared.await {
            log::warn!("cannot share the live connection: {e}");
        }
        std::future::pending::<()>().await;
    };
    let mut own = hub.subscribe();
    let pass_on = async {
        while let Some(frame) = own.next().await {
            if frames.send((*frame).clone()).await.is_err() {
                break;
            }
        }
    };
    let ended = tokio::select! {
        ended = hub.run() => ended,
        () = pass_on => Ok(()),
        () = frames.closed() => Ok(()),
        () = serve => Ok(()),
    };
    let _ = std::fs::remove_file(meeting);
    Ok(ended?)
}

fn meet(path: &Path) -> Option<(Address, String)> {
    let meeting: Meeting = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some((Address::parse(&meeting.address).ok()?, meeting.secret))
}

/// Take the lock file, or `None` if another process has it.
fn claim(path: &Path) -> Result<Option<File>, EngineError> {
    let failed = |e: std::io::Error| EngineError::Io(format!("{}: {e}", path.display()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let file = File::create(path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(failed(e)),
    }
}

/// Keep every other bslackin on this computer from connecting to the app with
/// this token, for as long as the result lives: they would take events away.
///
/// # Errors
///
/// * [`EngineError::Invalid`] if one is connected
/// * [`EngineError::Io`] if the lock file cannot be made
pub fn reserve(paths: &crate::Paths, token: &str) -> Result<File, EngineError> {
    claim(&paths.lock(&key(app_of(token))))?.ok_or_else(|| {
        EngineError::Invalid(
            "another bslackin on this computer holds the app's live connection; quit it first"
                .to_owned(),
        )
    })
}
