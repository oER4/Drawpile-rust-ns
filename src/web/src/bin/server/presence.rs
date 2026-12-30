// SPDX-License-Identifier: GPL-3.0-or-later
//! Ephemeral roster, separate from the persisted drawing and undo history.
use super::{Batch, Command, MAX_LAYERS, RoomHandle, Submission};
use axum::extract::ws::Message;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{broadcast, mpsc};

#[derive(Clone)]
pub(super) struct Roster(Arc<Mutex<Online>>);
struct Online {
    members: BTreeMap<u64, serde_json::Value>,
    events: broadcast::Sender<String>,
}

impl Default for Roster {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Online {
            members: BTreeMap::new(),
            events: broadcast::channel(256).0,
        })))
    }
}

pub(super) struct Subscription {
    roster: Roster,
    client: u64,
    events: broadcast::Receiver<String>,
    pub layer: u64,
}

impl Roster {
    fn join(&self, client: u64, user: &str, layer: u64, number: usize) -> Subscription {
        let mut online = self.0.lock().unwrap();
        // Never round a layer/client identifier through a JS Number.
        let entry = json!({"user":user,"client":client.to_string(),"layer":layer.to_string(),"number":number});
        let _ = online.events.send(json!({"join":entry}).to_string());
        online.members.insert(client, entry);
        Subscription {
            roster: self.clone(),
            client,
            events: online.events.subscribe(),
            layer,
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut online = self.roster.0.lock().unwrap();
        online.members.remove(&self.client);
        let _ = online
            .events
            .send(json!({"leave":self.client.to_string()}).to_string());
    }
}

impl Subscription {
    pub fn snapshot(&mut self) -> Message {
        let online = self.roster.0.lock().unwrap();
        self.events = online.events.subscribe();
        Message::Text(
            json!({"online":online.members.values().collect::<Vec<_>>()})
                .to_string()
                .into(),
        )
    }

    pub async fn next(&mut self) -> Message {
        match self.events.recv().await {
            Ok(event) => Message::Text(event.into()),
            Err(_) => self.snapshot(),
        }
    }
}

// Called only after verifying the proxy identity and acquiring its unique writer slot.
// Reuse a legacy layer when present. Otherwise commit the allocation through the
// normal writer *before* telling the joining client its next sequence number.
pub(super) async fn assign(
    handle: &RoomHandle,
    client: u64,
    user: &str,
    writer: &Arc<()>,
) -> Option<Subscription> {
    let (mut updates, batch) = {
        let state = handle.state.lock().await;
        let assigned = state
            .layout
            .layers
            .iter()
            .find(|l| l.owned_by(client, state.base_owner));
        if let Some(layer) = assigned
            && (state.history.len() != 0 || state.base_owner != client)
        {
            let number = state.layout.layers.iter().position(|l| l.id == layer.id)? + 1;
            return Some(handle.roster.join(client, user, layer.id, number));
        }
        let cmd = if state.base_owner == client {
            // Persist the base owner even if the first participant never draws.
            Command::End
        } else {
            if state.layout.layers.len() >= MAX_LAYERS || state.layout.layer(client).is_some() {
                return None;
            }
            Command::AddLayer(client)
        };
        let id = state
            .last_id
            .get(&client)
            .copied()
            .unwrap_or(0)
            .checked_add(1)?;
        (
            state.updated.subscribe(),
            Batch {
                client,
                id,
                commands: vec![cmd],
            },
        )
    };
    let (reject, mut rejected) = mpsc::channel(1);
    let id = batch.id;
    handle
        .queue
        .send(Submission {
            batch,
            writer: Some(writer.clone()),
            reject: reject.clone(),
            received: Instant::now(),
        })
        .await
        .ok()?;
    loop {
        tokio::select! {
            _=rejected.recv()=>return None,
            result=updates.changed()=>result.ok()?,
        }
        if updates.borrow().end == usize::MAX {
            return None;
        }
        let state = handle.state.lock().await;
        if state.last_id.get(&client) == Some(&id) {
            let (index, layer) = state
                .layout
                .layers
                .iter()
                .enumerate()
                .find(|(_, l)| l.owned_by(client, state.base_owner))?;
            return Some(handle.roster.join(client, user, layer.id, index + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn membership_is_scoped_to_the_live_socket() {
        let roster = Roster::default();
        let mut first = roster.join(10, "A", 0, 1);
        let mut second = roster.join(11, "B", u64::MAX, 2);
        assert!(
            first
                .next()
                .await
                .to_text()
                .unwrap()
                .contains("18446744073709551615")
        );
        assert!(second.snapshot().to_text().unwrap().contains("A"));
        drop(second);
        assert_eq!(first.next().await.to_text().unwrap(), r#"{"leave":"11"}"#);
        assert!(!first.snapshot().to_text().unwrap().contains("B"));
    }
}
