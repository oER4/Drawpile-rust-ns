// SPDX-License-Identifier: GPL-3.0-or-later
use super::Board;
use crate::{checkpoint::Incoming, session::Replica, wire};
use gpui::Context;
use std::time::Duration;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
use wasm_bindgen::prelude::*;
use web_sys::{CloseEvent, MessageEvent, UrlSearchParams, WebSocket};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = rustcanvRetryDelay)]
    fn retry_delay(ms: u32) -> js_sys::Promise;
    #[wasm_bindgen(js_namespace=window, js_name=rustcanvInstallRoster)]
    fn install_roster(focus: &js_sys::Function);
    #[wasm_bindgen(js_namespace=window, js_name=rustcanvRoster)]
    fn roster(message: &str);
    #[wasm_bindgen(js_namespace=window, js_name=rustcanvAvatar)]
    fn avatar(user: &str) -> js_sys::Promise;
    #[wasm_bindgen(js_namespace=window, js_name=rustcanvDrawing)]
    fn drawing(client: u64);
    #[wasm_bindgen(js_namespace=window, js_name=rustcanvNames)]
    fn layer_names(names: &str);
}

// Chrome can deliver the entire checkpoint and its trailing log before
// the next animation frame. Yield after a few milliseconds of decoding.
// Keep the queue per socket so an old connection cannot mutate a new one.
#[derive(Default)]
struct CatchUp {
    frames: VecDeque<js_sys::ArrayBuffer>,
    bytes: usize,
    scheduled: bool,
    live: bool,
    spent: f64,
}

fn room_receiver(
    ws: WebSocket,
    apply: impl FnMut(JsValue) -> Option<crate::sealed::Pages> + 'static,
) -> Closure<dyn FnMut(MessageEvent)> {
    let clock = web_sys::window().unwrap().performance().unwrap();
    let state = Rc::new(RefCell::new(CatchUp::default()));
    let apply = Rc::new(RefCell::new(apply));
    Closure::new(move |event: MessageEvent| {
        let data = event.data();
        if data.is_string() {
            apply.borrow_mut()(data);
            return;
        }
        let buffer: js_sys::ArrayBuffer = data.unchecked_into();
        let mut queue = state.borrow_mut();
        let len = buffer.byte_length() as usize;
        if len < 13
            || len > crate::checkpoint::MAX_BYTES + wire::MAX_LOG_BYTES - queue.bytes
            || queue.frames.len() >= wire::MAX_BATCHES
        {
            let _ = ws.close();
            return;
        }
        let mut missing = None;
        if !queue.scheduled && (queue.live || queue.spent < 5.) {
            let start = clock.now();
            missing = apply.borrow_mut()(buffer.clone().into());
            if missing.is_none() {
                if !queue.live {
                    queue.live = js_sys::Uint8Array::new(&buffer).get_index(12) == 1;
                    queue.spent += clock.now() - start;
                }
                return;
            }
        }
        queue.bytes += len;
        queue.frames.push_back(buffer);
        if queue.scheduled {
            return;
        }
        queue.scheduled = true;
        let body = web_sys::window()
            .unwrap()
            .document()
            .unwrap()
            .body()
            .unwrap();
        let _ = body.set_attribute("data-draining", "");
        drop(queue);
        let state = state.clone();
        let apply = apply.clone();
        let clock = clock.clone();
        let ws = ws.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = wasm_bindgen_futures::JsFuture::from(super::tools::yield_to_browser()).await;
            let mut start = clock.now();
            while ws.ready_state() == WebSocket::OPEN {
                // No frame has been applied yet on a cache miss. Keep it
                // at the front and recheck after the asynchronous read.
                if let Some(pages) = missing.take() {
                    if pages.restore().await.is_none() && ws.ready_state() == WebSocket::OPEN {
                        apply.borrow_mut()(JsValue::UNDEFINED);
                        let _ = ws.close();
                        return;
                    }
                    start = clock.now();
                    continue;
                }
                let frame = {
                    let mut queue = state.borrow_mut();
                    let Some(frame) = queue.frames.pop_front() else {
                        let _ = body.remove_attribute("data-draining");
                        queue.scheduled = false;
                        queue.spent = clock.now() - start;
                        if queue.live {
                            queue.frames = VecDeque::new();
                        }
                        return;
                    };
                    queue.bytes -= frame.byte_length() as usize;
                    frame
                };
                let ready = js_sys::Uint8Array::new(&frame).get_index(12) == 1;
                missing = apply.borrow_mut()(frame.clone().into());
                if missing.is_some() {
                    let mut queue = state.borrow_mut();
                    queue.bytes += frame.byte_length() as usize;
                    queue.frames.push_front(frame);
                    continue;
                }
                if ready {
                    state.borrow_mut().live = true;
                }
                if clock.now() - start >= 5. {
                    let _ = wasm_bindgen_futures::JsFuture::from(super::tools::yield_to_browser())
                        .await;
                    start = clock.now();
                }
            }
        });
    })
}

pub struct Connection {
    url: String,
    socket: Option<Socket>,
    retry: u32,
    status: &'static str,
    flushing: bool,
    checkpoint: bool,
    packed: bool,
    key: String,
    pub base_owner: u64,
    pub assigned: Option<u64>,
    pub(super) initial_sync_complete: bool,
}

struct Socket {
    ws: WebSocket,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _open: Closure<dyn FnMut()>,
    _close: Closure<dyn FnMut(CloseEvent)>,
}

impl Connection {
    fn checkpoint_key(&self) -> String {
        match self.key.strip_prefix("traq:") {
            Some(name) => format!("{}#traq:{name}", self.url),
            None => self.url.clone(),
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.ws.set_onmessage(None);
        self.ws.set_onopen(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

fn room_key(room: &str) -> String {
    let window = web_sys::window().unwrap();
    let storage = window.session_storage().ok().flatten();
    let entry = format!("rustcanv-member:{room}");
    if let Some(store) = &storage {
        if let Ok(Some(key)) = store.get_item(&entry) {
            return key;
        }
        // A reload in the same tab must retain ownership of anonymous layers.
        let previous = format!("drawpile-member:{room}");
        if let Ok(Some(key)) = store.get_item(&previous) {
            if store.set_item(&entry, &key).is_ok() {
                let _ = store.remove_item(&previous);
            }
            return key;
        }
    }
    let mut bytes = [0; 32];
    window
        .crypto()
        .unwrap()
        .get_random_values_with_u8_array(&mut bytes)
        .unwrap();
    let key = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if let Some(store) = storage {
        let _ = store.set_item(&entry, &key);
    }
    key
}

#[derive(serde::Deserialize)]
struct Presence {
    owners: Option<std::collections::BTreeMap<u64, String>>,
    join: Option<Arrival>,
}
#[derive(serde::Deserialize)]
struct Arrival {
    client: String,
    user: String,
}

impl Board {
    // Requested by rendered rows only, including the virtualized list. A None
    // entry reserves the in-flight request across successive animation frames.
    pub(super) fn owner_icon(
        &self,
        user: &str,
        cx: &mut Context<Self>,
    ) -> Option<std::sync::Arc<gpui::RenderImage>> {
        if let Some(icon) = self.owner_icons.borrow().get(user) {
            return icon.clone();
        }
        self.owner_icons.borrow_mut().insert(user.to_owned(), None);
        let pixels = wasm_bindgen_futures::JsFuture::from(avatar(user));
        let user = user.to_owned();
        cx.spawn(async move |board, app| {
            if let Ok(bytes) = pixels.await
                && let Some(image) =
                    image::RgbaImage::from_raw(48, 48, js_sys::Uint8Array::new(&bytes).to_vec())
            {
                let _ = board.update(app, |board, cx| {
                    let icon =
                        gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(image)]);
                    board
                        .owner_icons
                        .get_mut()
                        .insert(user, Some(std::sync::Arc::new(icon)));
                    cx.notify();
                });
            }
        })
        .detach();
        None
    }

    pub fn join_room(&mut self, cx: &mut Context<Self>) {
        let window = web_sys::window().unwrap();
        self.member = window
            .document()
            .unwrap()
            .body()
            .unwrap()
            .get_attribute("data-traq")
            .filter(|name| !name.is_empty());
        let location = window.location();
        let params = UrlSearchParams::new_with_str(&location.search().unwrap()).unwrap();
        let Some(room) = params.get("room") else {
            return;
        };
        if self.member.is_some() {
            let board = cx.weak_entity();
            let mut app = cx.to_async();
            let focus = Closure::<dyn FnMut(String)>::new(move |layer: String| {
                let _ = board.update(&mut app, |board, cx| {
                    board.layer_focus = layer.parse().ok();
                    cx.notify();
                });
            });
            install_roster(focus.as_ref().unchecked_ref());
            self.roster_focus = Some(focus);
        }
        self.session = Replica::new(0);
        let scheme = if location.protocol().unwrap() == "https:" {
            "wss"
        } else {
            "ws"
        };
        self.connection = Some(Connection {
            url: format!("{scheme}://{}/ws/{room}", location.host().unwrap()),
            socket: None,
            retry: 0,
            status: "Connecting",
            flushing: false,
            checkpoint: params.get("checkpoint").as_deref() != Some("false"),
            packed: params.get("packed").as_deref() != Some("false"),
            key: self
                .member
                .as_ref()
                .map_or_else(|| room_key(&room), |name| format!("traq:{name}")),
            base_owner: 0,
            assigned: None,
            initial_sync_complete: false,
        });
        if room.is_empty()
            || room.len() > 64
            || !room
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            self.connection.as_mut().unwrap().status = "Invalid room";
            return;
        }
        // One in-flight write at a time. Only connected replicas have a
        // durable, authoritative copy available if browser storage vanishes.
        cx.spawn(async move |board, app| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let Ok(pages) = board.update(app, |board, _| {
                    let conn = board.connection.as_ref()?;
                    (conn.status == "Connected" && board.session.client() != 0)
                        .then(|| board.session.cold_pages(conn.base_owner))
                }) else {
                    return;
                };
                if let Some(pages) = pages
                    && !pages.empty()
                {
                    pages.spill().await;
                }
            }
        })
        .detach();
        if !self.connection.as_ref().unwrap().checkpoint {
            self.connect(cx);
            return;
        }
        let key = self.connection.as_ref().unwrap().checkpoint_key();
        cx.spawn(async move |board, app| {
            let _ = wasm_bindgen_futures::JsFuture::from(super::paint_phase("window-ready")).await;
            let cached = super::cache::load(&key).await;
            let _ = board.update(app, |board, cx| {
                if let Some(incoming) = cached {
                    incoming.install(&mut board.session, &mut board.dirty);
                }
                board.connect(cx);
            });
        })
        .detach();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let body = web_sys::window()
            .unwrap()
            .document()
            .unwrap()
            .body()
            .unwrap();
        let _ = body.set_attribute("data-catching-up", "");
        let connection = self.connection.as_mut().unwrap();
        let url = format!(
            "{}?epoch={}&offset={}&checkpoint={}&packed={}",
            connection.url,
            self.session.epoch,
            self.session.offset,
            connection.checkpoint && self.session.pending_count() == 0,
            connection.packed
        );
        let Ok(ws) = WebSocket::new(&url) else {
            self.retry(cx);
            return;
        };
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let key = connection.key.clone();
        let sender = ws.clone();
        let open = Closure::<dyn FnMut()>::new(move || {
            if sender.send_with_str(&key).is_err() {
                let _ = sender.close();
            }
        });
        ws.set_onopen(Some(open.as_ref().unchecked_ref()));
        let mut app = cx.to_async();
        let board = cx.weak_entity();
        let mut incoming: Option<Incoming> = None;
        let mut parts = js_sys::Array::new();
        let message = room_receiver(ws.clone(), move |data: JsValue| {
            let mut missing = None;
            let _ = board.update(&mut app, |board, cx| {
                let connection = board.connection.as_mut().unwrap();
                if data.is_undefined() {
                    // Storage was cleared or corrupt. Rejoin from the start,
                    // preserving pending local commands across the reset.
                    crate::sealed::disable_spill();
                    board.session.epoch = 0;
                    board.session.offset = 0;
                    return;
                }
                if let Some(text) = data.as_string() {
                    if board.member.is_some() && text.starts_with('{') {
                        if let Ok(update) = serde_json::from_str::<Presence>(&text) {
                            if let Some(owners) = update.owners {
                                board.owner_names = owners;
                                cx.notify();
                            }
                            if let Some(arrival) = update.join
                                && let Ok(client) = arrival.client.parse::<u64>()
                            {
                                board.owner_names.insert(client, arrival.user);
                                cx.notify();
                            }
                        }
                        roster(&text);
                        return;
                    }
                    let mut fields = text.split(':').map(str::parse::<u64>);
                    if let (Some(Ok(client)), Some(Ok(base_owner)), Some(Ok(last))) =
                        (fields.next(), fields.next(), fields.next())
                    {
                        board.session.identify(client, last);
                        connection.base_owner = base_owner;
                        connection.assigned = fields.next().and_then(Result::ok);
                    } else {
                        let _ = connection.socket.as_ref().unwrap().ws.close();
                    }
                    return;
                }
                let packet = js_sys::Uint8Array::new(&data);
                if incoming.is_some()
                    || (board.session.offset == 0 && packet.get_index(12) == crate::checkpoint::TAG)
                {
                    let valid = if let Some(state) = &mut incoming {
                        state.push_array(&packet).is_some()
                    } else {
                        incoming = Incoming::start_array(&packet);
                        incoming.is_some()
                    };
                    if !valid {
                        connection.checkpoint = false;
                        let _ = connection.socket.as_ref().unwrap().ws.close();
                        return;
                    }
                    parts.push(&data);
                    if !incoming.as_ref().unwrap().complete() {
                        return;
                    }
                    if incoming
                        .take()
                        .unwrap()
                        .install(&mut board.session, &mut board.dirty)
                        .is_none()
                    {
                        connection.checkpoint = false;
                        let _ = connection.socket.as_ref().unwrap().ws.close();
                    } else if connection.checkpoint {
                        let key = connection.checkpoint_key();
                        let data = std::mem::take(&mut parts);
                        wasm_bindgen_futures::spawn_local(async move {
                            let _ = super::cache::save(key, data).await;
                        });
                    }
                    return;
                }
                let Some(sync) = wire::decode_sync(&packet.to_vec()) else {
                    let _ = connection.socket.as_ref().unwrap().ws.close();
                    return;
                };
                let pages = board.session.replay_pages(&sync, connection.base_owner);
                if !pages.empty() {
                    missing = Some(pages);
                    return;
                }
                let was_connected = connection.status == "Connected";
                let connected = sync.ready && !was_connected;
                let mut names_changed = connected;
                if board.member.is_some() && was_connected {
                    use crate::session::Command;
                    for batch in &sync.batches {
                        if batch.commands.iter().any(|c| {
                            matches!(
                                c,
                                Command::LayerPoint(..)
                                    | Command::Point(..)
                                    | Command::Raster(..)
                                    | Command::Paste(..)
                            )
                        }) {
                            drawing(batch.client);
                        }
                        names_changed |= batch
                            .commands
                            .iter()
                            .any(|c| matches!(c, Command::AddLayer(_) | Command::Rename(..)));
                    }
                }
                let Some(redraw) = board.session.receive(sync, &mut board.dirty) else {
                    let _ = connection.socket.as_ref().unwrap().ws.close();
                    return;
                };
                if names_changed && board.member.is_some() {
                    let names: Vec<_> = board
                        .session
                        .drawing
                        .layers
                        .iter()
                        .map(|l| (l.id.to_string(), &l.name))
                        .collect();
                    layer_names(&serde_json::to_string(&names).unwrap());
                }
                if connected {
                    connection.status = "Connected";
                    connection.retry = 0;
                    connection.initial_sync_complete = true;
                    board.select_owned_layer();
                    let _ = body.remove_attribute("data-catching-up");
                    board.flush(cx);
                }
                // Catch-up frames build the document incrementally. Paint once at
                // the live edge, rather than uploading the same tiles for each page.
                if connected || (redraw && was_connected) {
                    cx.notify();
                }
            });
            missing
        });
        let mut app = cx.to_async();
        let board = cx.weak_entity();
        let close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            if let Some(body) = web_sys::window().unwrap().document().unwrap().body() {
                let _ = body.remove_attribute("data-draining");
            }
            let _ = board.update(&mut app, |board, cx| {
                let connection = board.connection.as_mut().unwrap();
                connection.status = "Offline";
                if board.member.is_some() {
                    roster(r#"{"online":[]}"#);
                }
                board.session.reconnect();
                match event.code() {
                    1008 => connection.status = "Room unavailable",
                    4001 => connection.status = "Account changed · reload",
                    4009 => {
                        board.retry(cx);
                        board.connection.as_mut().unwrap().status = "Open in another tab";
                    }
                    _ => board.retry(cx),
                }
                cx.notify();
            });
        });
        ws.set_onmessage(Some(message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(close.as_ref().unchecked_ref()));
        connection.socket = Some(Socket {
            ws,
            _message: message,
            _open: open,
            _close: close,
        });
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let connection = self.connection.as_mut().unwrap();
        let delay = 500 * (1 << connection.retry.min(5));
        connection.retry += 1;
        connection.status = "Reconnecting";
        cx.notify();
        // Listen immediately so an online event before the next GPUI task
        // can interrupt even the longest backoff. Only sync resets retry.
        let wake = wasm_bindgen_futures::JsFuture::from(retry_delay(delay));
        cx.spawn(async move |board, app| {
            let _ = wake.await;
            let _ = board.update(app, |board, cx| board.connect(cx));
        })
        .detach();
    }

    pub fn status(&self) -> String {
        let status = self.connection.as_ref().map_or("Local", |conn| conn.status);
        let pending = self.session.pending_count();
        if pending > 0 && status != "Connected" {
            format!("{status} · {pending} pending")
        } else {
            status.into()
        }
    }

    pub fn schedule_flush(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        if connection.flushing || connection.status != "Connected" {
            return;
        }
        connection.flushing = true;
        let timer = cx.background_executor().timer(Duration::from_millis(16));
        cx.spawn(async move |board, app| {
            timer.await;
            let _ = board.update(app, |board, cx| {
                board.connection.as_mut().unwrap().flushing = false;
                board.flush(cx);
            });
        })
        .detach();
    }

    pub fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = &self.connection else {
            return;
        };
        if connection.status != "Connected" {
            return;
        }
        let ws = &connection.socket.as_ref().unwrap().ws;
        self.session.flush(|batch| {
            if ws.buffered_amount() > 64 * 1024 {
                return false;
            }
            if ws.send_with_u8_array(&wire::encode_batch(batch)).is_err() {
                let _ = ws.close();
                return false;
            }
            true
        });
        if self.session.has_unsent() {
            self.schedule_flush(cx);
        }
    }
}
