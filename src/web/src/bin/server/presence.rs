// SPDX-License-Identifier: GPL-3.0-or-later
//! Connections are ephemeral. Authenticated owner labels survive disconnects.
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
    owners: BTreeMap<u64, String>,
    members: BTreeMap<u64, serde_json::Value>,
    events: broadcast::Sender<String>,
}

impl Roster {
    pub(super) fn new(owners: BTreeMap<u64, String>) -> Self {
        Self(Arc::new(Mutex::new(Online {
            owners,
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
        online.owners.insert(client, user.to_owned());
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
            json!({"online":online.members.values().collect::<Vec<_>>(),"owners":online.owners})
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
    let (layer, number, epoch) = allocate(handle, client, writer).await?;
    let known = handle
        .roster
        .0
        .lock()
        .unwrap()
        .owners
        .get(&client)
        .is_some_and(|name| name == user);
    if !known {
        let log = handle.log.clone();
        let name = user.to_owned();
        // Do not hold a drawing or roster lock while backfilling legacy labels.
        if !matches!(
            tokio::task::spawn_blocking(move || log.remember(epoch, client, &name)).await,
            Ok(Ok(()))
        ) {
            eprintln!("Could not save layer owner");
            return None;
        }
    }
    Some(handle.roster.join(client, user, layer, number))
}

async fn allocate(handle: &RoomHandle, client: u64, writer: &Arc<()>) -> Option<(u64, usize, u64)> {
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
            return Some((layer.id, number, state.epoch));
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
            return Some((layer.id, index + 1, state.epoch));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn returning_member_labels_an_existing_layer_without_appending_an_edit() {
        use super::super::{
            auth::Member,
            snapshots,
            store::{RoomLog, Store},
        };
        use redb::TableDefinition;
        use rustcanv_web::wire;
        use tokio::sync::Semaphore;

        let db = Arc::new(
            redb::Database::builder()
                .create_with_backend(redb::backends::InMemoryBackend::new())
                .unwrap(),
        );
        // Existing rooms have layer owners in the history but no display labels.
        let write = db.begin_write().unwrap();
        write
            .open_table(TableDefinition::<(&str, u64), &str>::new("layer_owners"))
            .unwrap();
        write.commit().unwrap();
        let log = RoomLog {
            name: "hard:test".into(),
            db: Store::Local(db),
        };
        let id = Member("Alice".into()).identity("test").1;
        let edit = wire::encode_batch(&Batch {
            client: id,
            id: 1,
            commands: vec![Command::AddLayer(42)],
        });
        log.save(31, 7, 0, &[edit]).unwrap();
        assert!(log.owners().unwrap().is_empty());
        let room = RoomHandle::start(
            log.load().unwrap(),
            log.clone(),
            snapshots::Budget {
                workers: Arc::new(Semaphore::new(1)),
                memory: Arc::new(Semaphore::new(1)),
            },
            Roster::new(log.owners().unwrap()),
        );
        let subscription = assign(&room, id, "Alice", &Arc::new(())).await.unwrap();
        assert_eq!(subscription.layer, 42);
        drop(subscription);
        assert_eq!(log.owners().unwrap()[&id], "Alice");
        assert_eq!(log.load().unwrap().history.len(), 1);
        log.db.change("test", 31, false).unwrap();
        assert!(log.owners().unwrap().is_empty());
    }

    #[tokio::test]
    async fn membership_is_scoped_to_the_live_socket() {
        let roster = Roster::new(BTreeMap::new());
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
        let snapshot: serde_json::Value =
            serde_json::from_str(first.snapshot().to_text().unwrap()).unwrap();
        assert_eq!(snapshot["online"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["owners"]["11"], "B");
    }
}
