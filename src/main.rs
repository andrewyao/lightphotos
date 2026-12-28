// SPDX-License-Identifier: MIT OR Apache-2.0
// Non-test code never panics, and every `unsafe` block says why it is sound.
// See CLAUDE.md → Rust rules.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable,
    clippy::undocumented_unsafe_blocks
)]
// Tests write their fixtures with `std::fs::write`; clippy.toml says why
// non-test code may not.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
// A console-subsystem program gets a console window of its own when launched
// from Explorer. Debug builds keep it for their log output.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The wasm32 build is on nightly. See `jobs::loader::panic_recovery::install`.
#![cfg_attr(target_arch = "wasm32", feature(alloc_error_hook))]

//! LightPhotos, a fast Lightroom-lite photo culling and develop tool. This
//! crate root owns `main()` and the winit event loop, which turns window events
//! into `App` calls. Viewer state and behavior live in [`app`].

#[cfg(not(target_arch = "wasm32"))]
mod agent;
mod app;
mod apple_photos;
mod autotone;
#[cfg(not(target_arch = "wasm32"))]
mod comfy;
mod i18n;
mod jobs;
mod navigation;
mod persist;
mod renderer;
mod shell;
mod ui;
mod update;
#[cfg(any(target_arch = "wasm32", test))]
mod web;

#[cfg(not(target_arch = "wasm32"))]
use lightphotos::search;
use lightphotos::{
    command, decode, develop, export, geotag, hash, paths, scoring, sidecar, worker_pool,
};

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;

use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use app::{App, ViewMode};
use jobs::loader::Loader;
use renderer::Renderer;
use shell::macos_delegate::UserEvent;

/// Finish window setup once a `Renderer` exists. Native calls it from
/// `resumed`; wasm calls it from `about_to_wait` when the async renderer init
/// lands. `size` is passed in because winit's wasm `inner_size()` is stale here.
fn finish_window_setup(
    app: &mut App,
    window: Arc<Window>,
    renderer: Renderer,
    size: winit::dpi::PhysicalSize<u32>,
) {
    let loader = Loader::new(
        renderer.max_dim,
        jobs::cache_limits::CacheLimits::from_env(),
    );

    let egui_state = egui_winit::State::new(
        app.egui_ctx.clone(),
        egui::ViewportId::ROOT,
        &*window,
        Some(window.scale_factor() as f32),
        None,
        None,
    );

    app.win_size = (size.width.max(1) as f32, size.height.max(1) as f32);
    app.panel_scale = shell::display::panel_scale(&window);
    app.panel_monitor = window.current_monitor();
    app.window = Some(window);
    app.renderer = Some(renderer);
    app.loader = Some(loader);
    app.start_exporter();
    app.start_face_pool();
    app.start_score_pool();
    app.egui_state = Some(egui_state);
    #[cfg(target_arch = "wasm32")]
    web::analytics::started();
    // The browser's catalog record is async; the restore below waits on it.
    #[cfg(target_arch = "wasm32")]
    app.start_catalog_load(None);

    if let Some(path) = app.pending_initial.take() {
        jobs::loader::mark("opening initial path");
        app.open_from_user(path);
        jobs::loader::mark("initial open() returned");
    } else {
        app.restore_last_session();
    }
}

/// Reports a failure that leaves no window to show and stops the event loop.
/// Native records the reason on `app` so `main` can exit non-zero, and shows a
/// blocking dialog so a Finder/Dock/Explorer launch (where stderr goes nowhere)
/// does not just vanish with no window.
fn startup_failed(app: &mut App, event_loop: &ActiveEventLoop, msg: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        eprintln!("[lightphotos] can't start: {msg}");
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("LightPhotos")
            .set_description(format!("{}\n\n{msg}", crate::i18n::t().startup_failed))
            .show();
        app.startup_error = Some(msg.to_string());
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        web_sys::console::error_1(&format!("[lightphotos] can't start: {msg}").into());
        web::unsupported::show();
    }
    event_loop.exit();
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("LightPhotos");
        #[cfg(not(target_arch = "wasm32"))]
        let attrs = shell::window_rect::apply(attrs, event_loop);
        #[cfg(target_arch = "wasm32")]
        let attrs = attrs.with_inner_size(winit::dpi::LogicalSize::new(1100.0, 800.0));
        // Create the window hidden and show it once the renderer is ready. wgpu
        // setup blocks this thread, and under a software rasterizer (llvmpipe)
        // it takes seconds. A visible X11/Wayland window that stops pumping
        // events that long gets a "not responding" dialog.
        #[cfg(not(target_arch = "wasm32"))]
        let attrs = attrs.with_visible(false);
        jobs::loader::mark("resumed: creating window");
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => return startup_failed(self, event_loop, &format!("create window: {e}")),
        };
        jobs::loader::mark("window created; initializing wgpu");

        // `Renderer::new` is async because WebGPU device setup is a browser
        // Promise, and the browser main thread can't block on it. Native blocks
        // with `pollster`.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let size = window.inner_size();
            let renderer = match pollster::block_on(Renderer::new(window.clone(), size)) {
                Ok(r) => r,
                Err(e) => return startup_failed(self, event_loop, &e),
            };
            jobs::loader::mark("wgpu ready");
            finish_window_setup(self, window.clone(), renderer, size);
            window.set_visible(true);
            window.request_redraw();
        }
        #[cfg(target_arch = "wasm32")]
        {
            // winit creates a <canvas> on wasm but doesn't add it to the page.
            // `attach` adds it and returns the real size.
            let size = match web::web_canvas::attach(&window) {
                Ok(size) => size,
                Err(e) => return startup_failed(self, event_loop, &e),
            };
            self.window = Some(window.clone());
            let tx = self.renderer_init_tx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                match Renderer::new(window, size).await {
                    Ok(renderer) => {
                        let _ = tx.send((renderer, size));
                    }
                    Err(e) => {
                        web_sys::console::error_1(
                            &format!("[lightphotos] can't start: {e}").into(),
                        );
                        web::unsupported::show();
                    }
                }
            });
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::OpenFile(path) => {
                // Opening a folder in Finder grants it, as picking it does.
                #[cfg(not(target_arch = "wasm32"))]
                if path.is_dir() {
                    shell::access::remember(&path);
                }
                if self.renderer.is_some() {
                    self.open_from_user(path);
                } else {
                    self.pending_initial = Some(path);
                }
            }
            #[cfg(target_os = "macos")]
            UserEvent::Menu(cmd) => self.run_menu_command(cmd),
            UserEvent::Control(request, reply) => self.answer_control(request, reply),
            #[cfg(not(target_arch = "wasm32"))]
            UserEvent::Assistant => self.poll_assistant(),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // Checked before egui, which consumes the key while a text field has focus.
        #[cfg(target_arch = "wasm32")]
        if let WindowEvent::KeyboardInput {
            event:
                winit::event::KeyEvent {
                    state: ElementState::Pressed,
                    physical_key: PhysicalKey::Code(code),
                    ..
                },
            ..
        } = event
        {
            self.request_web_paste(code);
        }
        #[cfg(not(target_arch = "wasm32"))]
        match &event {
            WindowEvent::MouseInput { state, .. } => self.note_input(match state {
                ElementState::Pressed => app::Input::ButtonDown,
                ElementState::Released => app::Input::ButtonUp,
            }),
            WindowEvent::CursorMoved { .. } => self.note_input(app::Input::Light),
            WindowEvent::MouseWheel { .. }
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::Touch(_)
            | WindowEvent::Ime(_) => self.note_input(app::Input::Heavy),
            WindowEvent::Focused(true) => self.window_focused(),
            WindowEvent::Focused(false) => self.window_unfocused(),
            _ => {}
        }
        // egui sees each event first. Events it consumes skip the app.
        let consumed =
            if let (Some(window), Some(state)) = (self.window.clone(), self.egui_state.as_mut()) {
                let response = state.on_window_event(&window, &event);
                #[cfg(target_arch = "wasm32")]
                if let WindowEvent::ModifiersChanged(m) = &event {
                    App::use_mac_command_key(&mut state.egui_input_mut().modifiers, m.state());
                }
                // egui_winit asks for a repaint on `RedrawRequested` itself.
                // Honoring that would redraw forever and `ControlFlow::Wait`
                // would never wait.
                if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
                    window.request_redraw();
                }
                response.consumed
            } else {
                false
            };
        // End a pan even when egui consumes the release (a release over a
        // panel), or the drag and its grab cursor would stick.
        if self.dragging
            && matches!(
                event,
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                }
            )
        {
            self.dragging = false;
            self.request_redraw();
        }
        if let WindowEvent::KeyboardInput { event, .. } = &event {
            if let PhysicalKey::Code(code) = event.physical_key {
                self.key_input(code, event.state, consumed);
            }
            return;
        }
        // Compare's photo and zoom marker are egui areas only to
        // claim their drags; the wheel and pinch over them still zoom the
        // Loupe beneath.
        let compare_zoom = self.compare_photo_hovered()
            && matches!(
                event,
                WindowEvent::MouseWheel { .. } | WindowEvent::PinchGesture { .. }
            );
        if consumed && !compare_zoom {
            return;
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),

            WindowEvent::Resized(size) => {
                self.win_size = (size.width.max(1) as f32, size.height.max(1) as f32);
                // A display mode change or a move to another display resizes.
                if let Some(w) = &self.window {
                    self.panel_scale = shell::display::panel_scale(w);
                    self.panel_monitor = w.current_monitor();
                }
                if let Some(r) = &mut self.renderer {
                    r.resize(size.width, size.height);
                }
                // Leaving OS full screen ends the Loupe's full-screen view.
                self.sync_fullscreen();
                // The preview decode is sized from the window, so a bigger
                // window may need a sharper one.
                self.try_show();
                self.request_redraw();
            }

            WindowEvent::RedrawRequested => {
                self.redraw();
            }

            // A move fires on every frame of a drag, so only a move onto
            // another display reads its modes again.
            WindowEvent::Moved(_) => {
                if let Some(w) = &self.window {
                    let monitor = w.current_monitor();
                    if monitor != self.panel_monitor {
                        self.panel_scale = shell::display::panel_scale(w);
                        self.panel_monitor = monitor;
                    }
                }
            }

            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                // In the browser this is `visibilitychange`: a tab switch,
                // or the first sign of a close, before `pagehide`.
                #[cfg(target_arch = "wasm32")]
                if occluded {
                    self.page_hidden();
                }
                // Frames are skipped while occluded, so redraw when visible again.
                if !occluded {
                    self.request_redraw();
                }
            }

            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
            }

            WindowEvent::CursorMoved { position, .. } => {
                if self.dragging && self.mode == ViewMode::Loupe {
                    // `position` and `pan` are both physical pixels.
                    let dx = position.x - self.last_drag.0;
                    let dy = position.y - self.last_drag.1;
                    self.pan.0 += dx as f32;
                    self.pan.1 += dy as f32;
                    self.fitted = false;
                    self.push_transform();
                }
                self.last_drag = (position.x, position.y);
                self.cursor = (position.x, position.y);
            }

            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => match state {
                // A press reaches here only over the bare image; egui consumes
                // presses on its panels and the crop/touch-up/picker overlays.
                // A plain drag pans only a zoomed-in image; Space+drag always pans.
                ElementState::Pressed
                    if self.mode == ViewMode::Loupe
                        && (self.space_down || self.image_overflows()) =>
                {
                    self.dragging = true;
                    if self.space_down {
                        self.space_panned = true;
                    }
                    self.last_drag = self.cursor;
                    // Redraw so the grab cursor shows before the first move.
                    self.request_redraw();
                }
                _ => {}
            },

            WindowEvent::MouseWheel { delta, .. } => {
                if self.mode == ViewMode::Loupe {
                    let (dx, dy) = match delta {
                        MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                        MouseScrollDelta::LineDelta(x, y) => (x * 20.0, y * 20.0),
                    };
                    self.on_scroll(dx, dy);
                }
            }

            WindowEvent::PinchGesture { delta, .. }
                if self.mode == ViewMode::Loupe && delta != 0.0 =>
            {
                let factor = 1.0 + delta as f32;
                let (cx, cy) = self.cursor_in_loupe();
                self.zoom_at(factor, cx, cy);
            }

            _ => {}
        }
    }

    /// In the browser, `pagehide` into the back-forward cache. A page
    /// that unloads instead gets `exiting`.
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.page_hidden();
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(window) = &self.window {
            shell::window_rect::save(window);
        }
        self.save_edit();
        self.save_export_edits();
        // A relaunch on a folder this app holds waits for it a moment.
        #[cfg(not(target_arch = "wasm32"))]
        self.folder_store.begin_quit();
        // AppKit delivers this from `applicationWillTerminate:` and then calls
        // `exit()` itself, so `main`'s return is never reached on Cmd+Q and
        // this is the last chance to get queued sidecars onto the disk. The
        // bound is what a stuck filesystem can hold up the quit for; 20 000
        // queued writes drain in about 2.5 s on APFS, and the usual backlog
        // is one record.
        #[cfg(not(target_arch = "wasm32"))]
        self.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        // The sidecars are on the disk: a relaunch may have the folder now,
        // not after the flushes below. See docs/design/folder-lock.md §5.
        #[cfg(not(target_arch = "wasm32"))]
        self.folder_store.release_locks();
        // The catalog's copy of the marks follows the records just flushed.
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.sync_marks();
            self.catalog
                .flush_blocking(std::time::Duration::from_secs(10));
        }
        // Same last chance for the folder's derived signals. Losing them costs
        // only a recompute, so the bound is shorter than the folder store's.
        #[cfg(not(target_arch = "wasm32"))]
        self.signals
            .flush_blocking(std::time::Duration::from_secs(2));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        shell::menu::refresh(self);

        // Finish wasm window setup once the async renderer init lands.
        #[cfg(target_arch = "wasm32")]
        if let Ok((renderer, size)) = self.renderer_init_rx.try_recv() {
            jobs::loader::mark("wgpu ready (async)");
            if let Some(window) = self.window.clone() {
                finish_window_setup(self, window, renderer, size);
            }
            self.request_redraw();
        }

        #[cfg(not(target_arch = "wasm32"))]
        self.poll_assistant();
        let poll_delay = self.pump();
        let poll_delay = poll_delay.into_iter().chain(self.poll_control()).min();
        let now = web_time::Instant::now();
        if self.repaint_at.is_some_and(|at| at <= now) {
            // Cleared here rather than left for `redraw` to replace, so a
            // frame skipped while occluded can't spin this loop.
            self.repaint_at = None;
            self.request_redraw();
        }
        let poll_at = poll_delay.map(|d| now + d);
        let slide_at = self.tick_slideshow(now);
        // The next look at ComfyUI while Touch Up is open. A wake, not
        // work in flight, so an idle app stays idle between probes.
        #[cfg(not(target_arch = "wasm32"))]
        let comfy_at = self.comfy_wake_at();
        #[cfg(target_arch = "wasm32")]
        let comfy_at = None;
        #[cfg(not(target_arch = "wasm32"))]
        let index_at = self.auto_index_wake_at();
        #[cfg(target_arch = "wasm32")]
        let index_at = None;
        match poll_at
            .into_iter()
            .chain(self.repaint_at)
            .chain(slide_at)
            .chain(comfy_at)
            .chain(index_at)
            .min()
        {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

impl App {
    pub(crate) fn key_input(&mut self, code: KeyCode, state: ElementState, egui_consumed: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.note_input(app::Input::Heavy);
        if egui_consumed {
            let nav_key = state == ElementState::Pressed
                && matches!(
                    code,
                    KeyCode::ArrowLeft
                        | KeyCode::ArrowRight
                        | KeyCode::ArrowUp
                        | KeyCode::ArrowDown
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                        | KeyCode::Tab
                )
                && self.nav_key_should_fall_through();
            if !nav_key {
                return;
            }
        }
        match code {
            KeyCode::Space => match state {
                ElementState::Pressed if !self.space_down => {
                    self.space_down = true;
                    self.space_panned = false;
                }
                ElementState::Released if self.space_down => {
                    self.space_down = false;
                    if !self.space_panned {
                        self.handle_key(KeyCode::Space);
                    }
                }
                _ => {}
            },
            _ if state == ElementState::Pressed => self.handle_key(code),
            _ => {}
        }
    }

    pub(crate) fn pump(&mut self) -> Option<std::time::Duration> {
        // Outside the loader block below, because a queued sidecar write has
        // no loader to wait on and can outlive the folder it came from.
        self.pump_folder_store();
        let marks_waiting = self.sync_marks_if_due();
        self.catalog.pump();
        self.keep_status_alive();
        self.signals.flush_if_due();
        self.poll_delete();
        self.save_session_if_changed();

        // True while web folder picking or listing is in flight. Feeds the poll
        // interval below.
        #[cfg(target_arch = "wasm32")]
        let web_folder_pending = {
            let pick_pending = self.poll_folder_pick();
            let listing_pending = self.poll_dir_listing();
            pick_pending || listing_pending
        };

        self.sync_loupe_tiers();
        if let Some(loader) = &mut self.loader {
            let jobs::loader::Arrivals {
                full,
                thumbs,
                metas,
                exifs,
            } = loader.poll_all();
            let any = !full.is_empty()
                || !thumbs.is_empty()
                || !metas.is_empty()
                || !exifs.is_empty()
                || loader.has_baked();
            if !metas.is_empty() {
                self.on_sort_meta(metas);
            }
            if !exifs.is_empty() {
                self.on_exif_info(exifs);
            }
            // Runs even with no arrivals, so Auto Tone notices failed thumbnails.
            self.poll_auto_tone();
            if any {
                self.try_show();
                // Prefetch waits until the current photo is on screen, which
                // may now be true.
                self.request_neighbors();
                self.request_redraw();
            }
        }
        let folder_store_load_pending = self.poll_folder_store_load();
        self.resort_after_folder_store_change();
        #[cfg(not(target_arch = "wasm32"))]
        let folder_store_load_pending = self.poll_signal_load() || folder_store_load_pending;

        let outcomes = self.poll_exporter();
        #[cfg(not(target_arch = "wasm32"))]
        let immich_connecting = self.poll_immich_connect() | self.poll_album_add();
        #[cfg(target_arch = "wasm32")]
        let immich_connecting = false;
        let update_checking = self.poll_update_check();
        if !outcomes.is_empty() {
            self.on_export_outcomes(outcomes);
            self.request_redraw();
        }
        let image_pending = self
            .loader
            .as_ref()
            .is_some_and(|l| l.has_pending_image() || l.has_pending_exif())
            || self.selection_pending()
            || self.remove_ca_pending()
            || folder_store_load_pending
            || self.compare_wake_at().is_some();
        if self
            .compare_wake_at()
            .is_some_and(|t| web_time::Instant::now() >= t)
        {
            self.request_redraw();
        }
        #[cfg(target_arch = "wasm32")]
        let image_pending = image_pending || web_folder_pending || self.web_decode_pending();

        let thumbs_pending = self.request_working_thumbs();
        // The loader has no workers on wasm, so web decodes are polled here.
        #[cfg(target_arch = "wasm32")]
        {
            self.prepare_web_thumb_cache();
            let web_thumbs = self.poll_web_thumbs();
            if !web_thumbs.is_empty() {
                // Web thumbnails skip `loader.poll_all()`, so feed them to Auto
                // Tone here too.
                self.poll_auto_tone();
            }
            if self.request_web_thumbs() {
                self.request_redraw();
            }
            self.poll_web_preview();
            if self.request_web_preview() {
                self.request_redraw();
            }
            self.poll_web_full();
            if self.request_web_full() {
                self.request_redraw();
            }

            self.land_web_exports();
        }

        // Each `request_*` below returns true while background work is still
        // outstanding. Arrivals redraw when they land, so these only set the
        // poll interval below.
        let thumbs_pending =
            self.loader.as_ref().is_some_and(|l| l.bakes_pending()) || thumbs_pending;

        self.poll_face_quality();
        let vision_pending = self.request_face_quality();
        let scoring = self.pump_scoring();
        let geotagging = self.pump_geotag();
        let apple_photos = self.poll_apple_photos();
        #[cfg(not(target_arch = "wasm32"))]
        let indexing = self.pump_indexing();
        #[cfg(target_arch = "wasm32")]
        let indexing = false;

        // Segmentation starts from user actions, so it has no `request_*` call.
        self.poll_selection_mask();
        self.poll_coverage();
        self.poll_fills();
        #[cfg(not(target_arch = "wasm32"))]
        let generating = self.poll_generative();
        #[cfg(target_arch = "wasm32")]
        let generating = false;
        let detecting = self.coverage.busy() || self.fills_loading() || generating;
        let scanning_presets = self.poll_preset_scans();
        self.poll_remove_ca();

        // Worker threads don't wake winit, so poll on a timer while work is
        // pending. `WaitUntil` re-polls without redrawing every vsync. A loupe
        // decode or a thumbnail polls every 16 ms because the user is waiting
        // on it. An export only updates a toast, and a Vision pass takes longer
        // than 100 ms per photo, so 100 ms is enough for those. A write backlog
        // needs the tight interval on wasm, where `pump` is the scheduler; on
        // native the worker drains on its own and only the toast needs
        // refreshing.
        // An undecided lock is tried again each poll, for about 100 ms (or
        // while an app that is quitting holds it). The sidecar load itself is
        // in `image_pending`.
        #[cfg(not(target_arch = "wasm32"))]
        let lock_undecided = self.folder_store.lock_undecided();
        #[cfg(target_arch = "wasm32")]
        let lock_undecided = false;
        let poll_ms =
            if image_pending || thumbs_pending || self.bulk_delete_running() || lock_undecided {
                Some(16)
            } else if self.export_running()
                || self.folder_store.backlog() > 0
                || self.catalog.backlog() > 0
                || marks_waiting
                || immich_connecting
                || update_checking
                || vision_pending
                || scoring
                || geotagging
                || apple_photos
                || indexing
                || detecting
                || scanning_presets
            {
                Some(if cfg!(target_arch = "wasm32") {
                    16
                } else {
                    100
                })
            } else {
                None
            };
        #[cfg(not(target_arch = "wasm32"))]
        self.pump_auto_index(poll_ms.is_none());
        poll_ms.map(std::time::Duration::from_millis)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn print_usage_and_exit(code: i32) -> ! {
    eprintln!("Usage: lightphotos [--control <port>] [photo-or-folder]");
    eprintln!();
    eprintln!("  photo-or-folder  Optional path to a folder of photos (opens in");
    eprintln!("                   Grid) or a single photo (opens in Loupe). With");
    eprintln!("                   no path, the app opens on a landing page with a");
    eprintln!("                   \"Choose Folder\" button.");
    eprintln!("  --control <port> Accept JSON requests on 127.0.0.1:<port> (0 picks");
    eprintln!("                   a free port). See README.md, \"Control channel\".");
    std::process::exit(code);
}

#[cfg(not(target_arch = "wasm32"))]
#[hotpath::main(percentiles = [50, 95, 99])]
fn main() {
    // A GUI-subsystem program has nowhere to print. Launched from a terminal,
    // print to it; launched from Explorer, there is no parent console and the
    // call fails harmlessly.
    #[cfg(all(windows, not(debug_assertions)))]
    // SAFETY: AttachConsole takes a process id by value and touches no Rust
    // memory; failure is reported through its return value, ignored here.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    jobs::loader::start_clock();

    // Native only: `start_named` spawns the emit thread, and
    // wasm32-unknown-unknown has no thread to spawn, so on that target the
    // call panics rather than degrading.
    #[cfg(all(feature = "lightwatch", not(target_arch = "wasm32")))]
    lightwatch::start_named("lightphotos");

    // Returning rather than exiting: that drops the hotpath guard, which is
    // what prints the report.
    #[cfg(feature = "hotpath")]
    if shell::profile::run_from_args() {
        return;
    }

    // Before `--drive` too, which moves the settings to a scratch folder: a
    // sandboxed run reaches the folders the person has already picked.
    shell::access::restore_all();

    match shell::drive::Args::from_env() {
        Ok(Some(args)) => std::process::exit(shell::drive::run(args)),
        Ok(None) => {}
        Err(e) => {
            eprintln!("[drive] {e}");
            std::process::exit(2);
        }
    }

    // After `--drive`, whose runs keep a mirror of their own.
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    apple_photos::evict();

    // The path argument is optional. Without one the app opens on the landing
    // page. A packaged .app may instead get its path from Finder later.
    let (control_port, args) = match shell::control::tcp::split_args(std::env::args().skip(1)) {
        Ok(split) => split,
        Err(e) => {
            eprintln!("[control] {e}");
            std::process::exit(2);
        }
    };
    // The Mac App Store build has no network entitlement to listen with.
    if cfg!(feature = "app-store") && control_port.is_some() {
        eprintln!("[control] this version has no control channel");
        std::process::exit(2);
    }
    let initial = match args.first().map(String::as_str) {
        Some("-h" | "--help") => print_usage_and_exit(0),
        Some(s) => {
            let p = PathBuf::from(s);
            if p.exists() {
                Some(p)
            } else {
                eprintln!("[lightphotos] no such path: {s} — opening the folder picker");
                None
            }
        }
        None => None,
    };

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    // winit installs its default menu when the app finishes launching, which
    // would replace `shell::menu::install`'s.
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_default_menu(&mut builder, false);
    let event_loop = match builder.build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[lightphotos] can't start: build event loop: {e}");
            std::process::exit(1);
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);

    shell::macos_delegate::set_proxy(event_loop.create_proxy());
    if let Some(port) = control_port {
        if let Err(e) = shell::control::tcp::start(port, event_loop.create_proxy()) {
            eprintln!("[control] {e}");
            std::process::exit(2);
        }
    }
    #[cfg(target_os = "macos")]
    shell::menu::install(event_loop.create_proxy());
    if !shell::macos_delegate::install_open_handler() {
        eprintln!("[lightphotos] warning: could not install Finder open handler");
    }

    i18n::init();
    jobs::loader::mark("event loop built; constructing App");
    let mut app = App::new(initial);
    let proxy = event_loop.create_proxy();
    app.assistant
        .connect(move |event| proxy.send_event(event).is_ok());
    app.start_auto_index();
    jobs::loader::mark("App constructed; entering event loop");
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("[lightphotos] event loop failed: {e}");
        std::process::exit(1);
    }
    if app.startup_error.is_some() {
        std::process::exit(1);
    }
}

/// wasm entry point. Uses `spawn_app`, not the blocking `run_app`, because
/// the browser main thread must return to the browser's event loop.
#[cfg(target_arch = "wasm32")]
fn main() {
    web::analytics::start();
    #[cfg(feature = "heap-stats")]
    web::heap_stats::register();
    console_error_panic_hook::set_once();
    jobs::loader::install_panic_recovery();
    jobs::loader::start_clock();

    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            web_sys::console::error_1(&format!("[lightphotos] can't start: {e}").into());
            return;
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    web::web_mcp::register(event_loop.create_proxy());

    i18n::init();
    jobs::loader::mark("event loop built; constructing App");
    let app = App::new(None);
    jobs::loader::mark("App constructed; entering event loop");

    use winit::platform::web::EventLoopExtWebSys;
    event_loop.spawn_app(app);
}
