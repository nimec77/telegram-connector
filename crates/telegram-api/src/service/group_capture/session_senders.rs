//! Fill missing sender classifications from the linked account's local SDK session.

use super::Batch;
use crate::contracts::groups::{Author, AuthorKind, Change};
use grammers_client::session::Session as _;
use grammers_client::session::storages::SqliteSession;
use grammers_client::session::types::{PeerId, PeerInfo};
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const SESSION_LOOKUP_BUDGET: Duration = Duration::from_millis(100);

impl Batch {
    pub(super) async fn classify_session_users(&mut self, session: &SqliteSession) {
        // Group first so each pending event for a peer sees the same result, even on timeout.
        let mut unknown: HashMap<PeerId, Vec<&mut Author>> = HashMap::new();
        for entry in self.groups.values_mut().flatten() {
            if let Some((peer, author)) = unresolved_user(&mut entry.change) {
                unknown.entry(peer).or_default().push(author);
            }
        }
        let deadline = Instant::now() + SESSION_LOOKUP_BUDGET;
        for (peer, authors) in unknown {
            if Instant::now() >= deadline {
                break;
            }
            match timeout_at(deadline, session.peer(peer)).await {
                Ok(Ok(Some(PeerInfo::User { bot: Some(bot), .. }))) => {
                    for author in authors {
                        author.kind = if bot {
                            AuthorKind::Bot
                        } else {
                            AuthorKind::User
                        };
                        if !bot {
                            author.display_name.get_or_insert_default();
                        }
                    }
                }
                Ok(_) => {} // Unavailable local metadata leaves the captured sender intact.
                Err(_) => break,
            }
        }
    }
}

fn unresolved_user(change: &mut Change) -> Option<(PeerId, &mut Author)> {
    let author = match change {
        Change::Added { author, .. }
        | Change::Edited {
            author: Some(author),
            ..
        } => author,
        _ => return None,
    };
    if author.kind != AuthorKind::Unknown {
        return None;
    }
    let id = author.user_id.as_deref()?.parse().ok()?;
    Some((PeerId::user(id)?, author))
}
