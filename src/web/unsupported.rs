// SPDX-License-Identifier: MIT OR Apache-2.0

//! wasm32-only: what the page shows when the app can't start. The app draws
//! everything on its canvas, so without a GPU the page would stay blank.

use wasm_bindgen::JsValue;

use crate::i18n::{lang, t};

const PAGE: &str = "position:fixed;inset:0;display:flex;flex-direction:column;\
    align-items:center;justify-content:center;gap:20px;padding:24px;box-sizing:border-box;\
    background:#1a1e24;color:#e6e9ee;text-align:center;font:17px/1.5 system-ui,sans-serif";
const LINK: &str = "background:#2a6ae0;color:#fff;text-decoration:none;font-weight:600;\
    padding:14px 28px;border-radius:10px";

/// Whether the browser has WebGPU at all. Without it wgpu falls back to
/// WebGL, whose limits the renderer's bind groups exceed.
pub(crate) fn has_webgpu() -> bool {
    has(web_sys::window().map(|w| w.navigator().into()), "gpu")
}

/// Whether the browser can open a folder from disk.
pub(crate) fn has_folder_picker() -> bool {
    has(web_sys::window().map(Into::into), "showDirectoryPicker")
}

fn has(object: Option<JsValue>, name: &str) -> bool {
    object
        .and_then(|o| js_sys::Reflect::get(&o, &name.into()).ok())
        .is_some_and(|value| !value.is_undefined() && !value.is_null())
}

/// Replace the page with why the app can't run and a link to the desktop app.
pub(crate) fn show() {
    if let Err(e) = build() {
        web_sys::console::error_1(&e);
    }
}

fn build() -> Result<(), JsValue> {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return Ok(());
    };
    let Some(body) = document.body() else {
        return Ok(());
    };
    let t = t();
    let page = document.create_element("main")?;
    page.set_attribute("style", PAGE)?;
    for (tag, style, text) in [
        ("h1", "margin:0;font-size:28px", t.unsupported_title),
        ("p", "margin:0;max-width:34em", t.unsupported_body),
    ] {
        let element = document.create_element(tag)?;
        element.set_attribute("style", style)?;
        element.set_text_content(Some(text));
        page.append_child(&element)?;
    }
    let link = document.create_element("a")?;
    link.set_attribute("style", LINK)?;
    link.set_attribute("href", &crate::update::downloads_url(lang()))?;
    link.set_text_content(Some(t.unsupported_download));
    page.append_child(&link)?;
    body.set_text_content(None);
    body.append_child(&page)?;
    Ok(())
}
