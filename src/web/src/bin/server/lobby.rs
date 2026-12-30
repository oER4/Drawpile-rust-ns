// SPDX-License-Identifier: GPL-3.0-or-later
use super::{MAX_ROOMS, Published, Room, Server, auth::Member};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    routing::{get, put},
};
use std::io;

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/rooms", get(list))
        .route("/api/rooms/{name}", put(change).delete(change))
}

pub(super) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn admins() -> io::Result<Vec<String>> {
    let Some(raw) = std::env::var_os("RUSTCANV_ROOM_ADMINS") else {
        return Ok(Vec::new());
    };
    let invalid = || io::Error::other("invalid RUSTCANV_ROOM_ADMINS");
    raw.to_str()
        .ok_or_else(invalid)?
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| {
            (id.len() <= 32 && valid_name(id))
                .then(|| id.to_owned())
                .ok_or_else(invalid)
        })
        .collect()
}

pub(super) fn same_origin(headers: &HeaderMap, anonymous: bool) -> bool {
    let origin = headers.get(header::ORIGIN).and_then(|s| s.to_str().ok());
    let host = headers.get(header::HOST).and_then(|s| s.to_str().ok());
    host.is_some_and(|host| {
        let local = host
            .split(':')
            .next()
            .is_some_and(|h| matches!(h, "localhost" | "127.0.0.1"));
        origin == Some(&format!("https://{host}"))
            || ((anonymous || local) && origin == Some(&format!("http://{host}")))
    })
}

async fn list(
    State(server): State<Server>,
    Extension(member): Extension<Member>,
) -> impl axum::response::IntoResponse {
    let rooms = server.rooms.lock().await;
    let entries: Vec<_> = rooms
        .catalog
        .iter()
        .map(|(name, epoch)| {
            // The registry owns one sender. Each socket (including upgrades in flight) owns one more.
            let online = rooms
                .live
                .get(name)
                .map_or(0, |h| h.queue.strong_count().saturating_sub(1));
            serde_json::json!({"name":name,"generation":epoch.to_string(),"online":online})
        })
        .collect();
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({
            "canManage":server.admins.contains(&member.0),"rooms":entries
        })),
    )
}

async fn change(
    State(server): State<Server>,
    Extension(member): Extension<Member>,
    Path(name): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    if !server.admins.contains(&member.0) || !same_origin(&headers, false) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !valid_name(&name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let create = method == Method::PUT;
    // Finish updating the registry even if the calling tab closes during commit.
    tokio::spawn(async move {
        let mut rooms = server.rooms.lock().await;
        let epoch = if create {
            if rooms.catalog.contains_key(&name) || rooms.catalog.len() >= MAX_ROOMS {
                return Err(StatusCode::CONFLICT);
            }
            Room::new().epoch
        } else {
            let epoch = *rooms.catalog.get(&name).ok_or(StatusCode::NOT_FOUND)?;
            if headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok())
                != Some(&format!("\"{epoch}\""))
            {
                return Err(StatusCode::PRECONDITION_FAILED);
            }
            if let Some(room) = rooms.live.get(&name) {
                if room.queue.strong_count() > 1
                    || room
                        .state
                        .lock()
                        .await
                        .writers
                        .values()
                        .any(|w| w.strong_count() > 0)
                {
                    return Err(StatusCode::CONFLICT);
                }
            }
            epoch
        };
        let key = name.clone();
        tokio::task::spawn_blocking(move || server.db.change(&key, epoch, create))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .map_err(|e| {
                eprintln!("Room catalog update failed: {e}");
                StatusCode::SERVICE_UNAVAILABLE
            })?;
        if create {
            rooms.catalog.insert(name, epoch);
            Ok(StatusCode::CREATED)
        } else {
            rooms.catalog.remove(&name);
            if let Some(room) = rooms.live.remove(&name) {
                room.state
                    .lock()
                    .await
                    .updated
                    .send_replace(Published::cursor(usize::MAX));
            }
            Ok(StatusCode::NO_CONTENT)
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}
