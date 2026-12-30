// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Board, PointerEvent, button};
use crate::stabilizer::{Mode, Response};
use gpui::{Bounds, Context, Div, Pixels, div, prelude::*, px, rgb, rgba};
use wasm_bindgen::{JsCast, prelude::*};

// The stable web-sys MouseEvent bindings return integer CSS pixels.
// Read the underlying PointerEvent values before scaling to the canvas.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window, js_name = rustcanvDynamics)]
    fn edit_pressure(json: &str, diameter: f32, erase: bool) -> js_sys::Promise;
    type Contact;
    #[wasm_bindgen(method, getter, structural, js_name = clientX)]
    fn x(this: &Contact) -> f32;
    #[wasm_bindgen(method, getter, structural, js_name = clientY)]
    fn y(this: &Contact) -> f32;
}

const STORAGE: &str = "rustcanv-brush-response-v1";

// The editor uses the same transfer function and tip dimensions as the engine.
#[wasm_bindgen]
pub fn pressure_preview(json: &str, diameter: f32) -> Vec<f32> {
    let Some(response) = serde_json::from_str::<Response>(json)
        .ok()
        .filter(|p| p.valid())
    else {
        return vec![];
    };
    let mut brush = crate::drawing::Brush {
        diameter,
        ..Default::default()
    };
    response.apply(&mut brush);
    (0..=100)
        .flat_map(|i| {
            let pressure = response.map(i as f32 / 100.);
            let width = brush.tip_size(crate::drawing::Sample {
                x: 0.,
                y: 0.,
                pressure,
            });
            [
                width,
                if i > 0 && brush.fixed_opacity {
                    1.
                } else {
                    pressure
                },
            ]
        })
        .collect()
}

pub(super) fn position(event: &PointerEvent) -> (f32, f32) {
    let contact = event.unchecked_ref::<Contact>();
    (contact.x(), contact.y())
}

impl Board {
    pub(super) fn load_pressure(&mut self) {
        if let Some(raw) = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|s| s.get_item(STORAGE).ok().flatten())
            && let Ok(profiles) = serde_json::from_str::<[Response; 2]>(&raw)
            && profiles.iter().all(|p| p.valid())
        {
            self.responses = profiles;
        }
    }

    pub(super) fn show_pressure(&mut self, cx: &mut Context<Self>) {
        if self.pointer.is_some() || self.editing_pressure {
            return;
        }
        let erase = self.brush.erase;
        let json = serde_json::to_string(&self.responses[erase as usize]).unwrap();
        self.editing_pressure = true;
        let edit =
            wasm_bindgen_futures::JsFuture::from(edit_pressure(&json, self.brush.diameter, erase));
        cx.spawn(async move |board, app| {
            let result = edit
                .await
                .ok()
                .and_then(|v| v.as_string())
                .and_then(|s| serde_json::from_str::<Response>(&s).ok())
                .filter(|p| p.valid());
            let _ = board.update(app, |board, cx| {
                board.editing_pressure = false;
                if let Some(profile) = result {
                    board.responses[erase as usize] = profile;
                    board.pen.settings.pressure = true;
                    if let Some(store) =
                        web_sys::window().and_then(|w| w.local_storage().ok().flatten())
                    {
                        let _ = store
                            .set_item(STORAGE, &serde_json::to_string(&board.responses).unwrap());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
    // The operating system cursor follows the raw input. Mark the actual
    // filtered tip separately, without writing an overlay to any layer.
    pub(super) fn pen_tip(&self, bounds: Bounds<Pixels>) -> Option<Div> {
        let (tip, diameter) = self.pen.tip()?;
        let scale = f32::from(bounds.size.width) / super::SIDE as f32;
        let size = (diameter * scale).max(8.) + 2.;
        Some(
            div()
                .absolute()
                .left(bounds.origin.x + px(tip.x * scale - size / 2.))
                .top(bounds.origin.y + px(tip.y * scale - size / 2.))
                .size(px(size))
                .rounded_full()
                .border_1()
                .border_color(rgba(0x111827bb))
                .child(
                    div()
                        .size_full()
                        .rounded_full()
                        .border_1()
                        .border_color(rgba(0xffffffee)),
                ),
        )
    }

    pub(super) fn pen_controls(&self, cx: &mut Context<Self>) -> Div {
        let settings = self.pen.settings;
        let mut modes = div().flex().gap_1().flex_wrap();
        for (label, mode) in [
            ("Off", Mode::Off),
            ("Average", Mode::Average),
            ("Timed", Mode::Timed),
        ] {
            modes = modes.child(button(label, settings.mode == mode).on_click(cx.listener(
                move |b, _, _, cx| {
                    b.pen.settings.mode = mode;
                    cx.notify();
                },
            )));
        }
        let mut controls = div()
            .id("freehand-options")
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .child(div().text_xs().text_color(rgb(0xb7c4d7)).child("Smoothing"))
            .child(modes);
        if settings.mode != Mode::Off {
            let strength = if settings.mode == Mode::Average {
                format!("{} points", settings.window)
            } else {
                format!("{} ms", settings.lag_ms)
            };
            controls = controls.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(button("−", false).on_click(cx.listener(|b, _, _, cx| {
                        b.pen.settings.adjust(false);
                        cx.notify();
                    })))
                    .child(strength)
                    .child(button("+", false).on_click(cx.listener(|b, _, _, cx| {
                        b.pen.settings.adjust(true);
                        cx.notify();
                    }))),
            );
            if settings.mode == Mode::Timed {
                controls = controls.child(button("Adjust for speed", settings.adaptive).on_click(
                    cx.listener(|b, _, _, cx| {
                        b.pen.settings.adaptive = !b.pen.settings.adaptive;
                        cx.notify();
                    }),
                ));
            }
            controls = controls.child(button("Finish strokes", settings.finish).on_click(
                cx.listener(|b, _, _, cx| {
                    b.pen.settings.finish = !b.pen.settings.finish;
                    cx.notify();
                }),
            ));
        }

        controls = controls.child(
            button("Pen pressure", settings.pressure).on_click(cx.listener(|b, _, _, cx| {
                b.pen.settings.pressure = !b.pen.settings.pressure;
                cx.notify();
            })),
        );
        let customized = self.responses[self.brush.erase as usize] != Response::default();
        controls = controls.child(
            button("Dynamics…  D", customized && settings.pressure)
                .on_click(cx.listener(|b, _, _, cx| b.show_pressure(cx))),
        );
        div().flex_none().child(controls)
    }
}
