// SPDX-License-Identifier: GPL-3.0-only

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use windows::core::{Error as WindowsError, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, GetGlyphIndicesW, InvalidateRect, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, GGI_MARK_NONEXISTING_GLYPHS,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, IsWindow,
    LoadCursorW, RegisterClassExW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, EVENT_SYSTEM_DESKTOPSWITCH,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW,
    LWA_ALPHA, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SW_HIDE,
    SW_SHOWNOACTIVATE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_ERASEBKGND, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SHOWWINDOW,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::{DesktopLyricsWindowFailure, DesktopLyricsWindowSnapshot};

const LYRICS_WINDOW_LABEL: &str = "desktop-lyrics";
const LYRICS_WIDTH: f64 = 760.0;
const MIN_LYRICS_WIDTH: u32 = 480;
const MIN_LYRICS_HEIGHT: u32 = 130;
const MAX_LYRICS_WIDTH: u32 = 16_384;
const GEOMETRY_FILE: &str = "desktop-lyrics-window.json";
const HELPER_LOGICAL_SIZE: f64 = 38.0;
const HELPER_LOGICAL_INSET: f64 = 8.0;
// Fully transparent layered windows can be skipped by Windows hit testing.
// Keep a near-transparent pixel so the unlock hotspot remains discoverable.
const HELPER_IDLE_ALPHA: u8 = 1;
const HELPER_HOVER_ALPHA: u8 = 230;
const UNLOCK_GLYPH: u16 = 0xE785;
const _: () = assert!(HELPER_IDLE_ALPHA > 0 && HELPER_HOVER_ALPHA > HELPER_IDLE_ALPHA);
const HELPER_CLASS_NAME: PCWSTR = windows::w!("ResonaDesktopLyricsUnlock");
const TOPMOST_EVENTS: [u32; 3] = [
    EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_DESKTOPSWITCH,
    EVENT_SYSTEM_MINIMIZEEND,
];
static NEXT_RESOURCE_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct Lifecycle {
    visible: bool,
    locked: bool,
}

impl Lifecycle {
    fn snapshot(&self) -> DesktopLyricsWindowSnapshot {
        DesktopLyricsWindowSnapshot {
            supported: true,
            layer_shell: false,
            visible: self.visible,
            locked: self.locked,
        }
    }

    fn mark_visible(&mut self) {
        self.visible = true;
        self.locked = false;
    }

    fn mark_hidden(&mut self) {
        self.visible = false;
        self.locked = false;
    }

    fn ensure_lockable(&self) -> Result<(), DesktopLyricsWindowFailure> {
        if self.visible {
            Ok(())
        } else {
            Err(DesktopLyricsWindowFailure::new(
                "desktop_lyrics_not_visible",
                "desktop lyrics must be visible before locking",
            ))
        }
    }

    fn mark_locked(&mut self) {
        self.locked = true;
    }

    fn mark_unlocked(&mut self) {
        self.locked = false;
    }
}

struct WindowResources {
    generation: u64,
    _topmost_observer: TopmostObserver,
    native_helper: NativeUnlockHelper,
    lyrics_window: WebviewWindow,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct WindowGeometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Default)]
struct ServiceState {
    lifecycle: Lifecycle,
    resources: Option<WindowResources>,
    font_size: u32,
    window_ready: bool,
}

#[derive(Default)]
pub struct DesktopLyricsWindowService {
    state: Mutex<ServiceState>,
}

impl DesktopLyricsWindowService {
    pub fn snapshot(&self) -> DesktopLyricsWindowSnapshot {
        self.lock_state().lifecycle.snapshot()
    }

    pub fn show(
        self: &Arc<Self>,
        app: &AppHandle,
        font_size: Option<u32>,
    ) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        let (needs_create, requested_font_size) = {
            let mut state = self.lock_state();
            let requested_font_size = font_size.map(|value| value.clamp(16, 64));
            if let Some(value) = requested_font_size {
                state.font_size = value;
            } else if state.resources.is_none() {
                state.font_size = 28;
            }
            if state.resources.is_none() {
                state.window_ready = false;
            }
            (state.resources.is_none(), state.font_size)
        };

        // Window construction can synchronously emit resize/page events. Do not
        // hold the service mutex while Tauri creates the native window, otherwise
        // the event handler can re-enter this service and deadlock the UI thread.
        if needs_create {
            let generation = NEXT_RESOURCE_GENERATION.fetch_add(1, Ordering::Relaxed);
            let resources =
                match create_windows(app, Arc::downgrade(self), requested_font_size, generation) {
                    Ok(resources) => resources,
                    Err(error) => {
                        self.lock_state().window_ready = false;
                        return Err(error);
                    }
                };
            let mut state = self.lock_state();
            if state.resources.is_none() {
                state.resources = Some(resources);
            } else {
                // A concurrent show won the race. Close the redundant WebView
                // before dropping its native helper worker.
                drop(state);
                let _ = resources.lyrics_window.close();
            }
        }

        let mut state = self.lock_state();
        let resources = state.resources.as_ref().expect("desktop lyrics resources");
        let window = resources.lyrics_window.clone();
        resources
            .lyrics_window
            .set_ignore_cursor_events(false)
            .map_err(|error| window_failure("desktop_lyrics_unlock_failed", error))?;
        resources.native_helper.hide();
        state.lifecycle.mark_visible();
        let should_show = state.window_ready;
        let snapshot = state.lifecycle.snapshot();
        drop(state);
        if should_show {
            window
                .show()
                .map_err(|error| window_failure("desktop_lyrics_show_failed", error))?;
        }
        self.ensure_topmost()?;
        Ok(snapshot)
    }

    pub fn window_ready(&self) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        let (window, visible) = {
            let mut state = self.lock_state();
            state.window_ready = true;
            let window = state
                .resources
                .as_ref()
                .map(|resources| resources.lyrics_window.clone());
            (window, state.lifecycle.visible)
        };
        if visible {
            let window = window.ok_or_else(|| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_unavailable",
                    "desktop lyrics windows are not initialized",
                )
            })?;
            window
                .show()
                .map_err(|error| window_failure("desktop_lyrics_show_failed", error))?;
        }
        self.ensure_topmost()?;
        Ok(self.snapshot())
    }

    pub fn hide(
        &self,
        app: &AppHandle,
    ) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        self.persist_geometry(app);
        let resources = {
            let mut state = self.lock_state();
            state.lifecycle.mark_hidden();
            state.window_ready = false;
            state.resources.take()
        };
        if let Some(resources) = resources {
            resources
                .lyrics_window
                .set_ignore_cursor_events(false)
                .map_err(|error| window_failure("desktop_lyrics_unlock_failed", error))?;
            resources.native_helper.hide();
            resources
                .lyrics_window
                .close()
                .map_err(|error| window_failure("desktop_lyrics_hide_failed", error))?;
        }
        Ok(self.snapshot())
    }

    pub fn persist_geometry(&self, app: &AppHandle) {
        let window = {
            let state = self.lock_state();
            let Some(resources) = state.resources.as_ref() else {
                return;
            };
            resources.lyrics_window.clone()
        };
        let Ok(position) = window.outer_position() else {
            return;
        };
        let Ok(size) = window.outer_size() else {
            return;
        };
        let geometry = WindowGeometry {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        };
        let Ok(data_dir) = app.path().app_local_data_dir() else {
            return;
        };
        if let Err(error) = std::fs::create_dir_all(&data_dir).and_then(|_| {
            let bytes = serde_json::to_vec(&geometry).map_err(std::io::Error::other)?;
            crate::stored_state::write(&data_dir.join(GEOMETRY_FILE), &bytes)
        }) {
            eprintln!("desktop lyrics geometry save failed: {error}");
        }
    }

    pub fn lock(&self) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        let (window, helper, generation) = {
            let state = self.lock_state();
            state.lifecycle.ensure_lockable()?;
            if state.lifecycle.locked {
                return Ok(state.lifecycle.snapshot());
            }
            let resources = state.resources.as_ref().ok_or_else(|| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_unavailable",
                    "desktop lyrics windows are not initialized",
                )
            })?;
            (
                resources.lyrics_window.clone(),
                resources.native_helper.hwnd,
                resources.generation,
            )
        };
        // Geometry queries wait for the event thread, whose DPI callback takes this mutex.
        position_helper(&window, helper)?;
        let mut state = self.lock_state();
        state.lifecycle.ensure_lockable()?;
        let resources = state
            .resources
            .as_ref()
            .filter(|resources| resource_generation_matches(resources.generation, Some(generation)))
            .ok_or_else(|| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_unavailable",
                    "desktop lyrics window changed while locking",
                )
            })?;
        resources.native_helper.show()?;
        if let Err(error) = resources.lyrics_window.set_ignore_cursor_events(true) {
            resources.native_helper.hide();
            return Err(window_failure("desktop_lyrics_lock_failed", error));
        }
        state.lifecycle.mark_locked();
        let snapshot = state.lifecycle.snapshot();
        drop(state);
        self.ensure_topmost()?;
        Ok(snapshot)
    }

    pub fn unlock(&self) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        self.unlock_internal()
    }

    pub fn start_dragging(&self) -> Result<(), DesktopLyricsWindowFailure> {
        let window = {
            let state = self.lock_state();
            if !state.lifecycle.visible || state.lifecycle.locked {
                return Err(DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_drag_unavailable",
                    "desktop lyrics cannot be dragged in the current state",
                ));
            }
            state
                .resources
                .as_ref()
                .ok_or_else(|| {
                    DesktopLyricsWindowFailure::new(
                        "desktop_lyrics_unavailable",
                        "desktop lyrics window is not initialized",
                    )
                })?
                .lyrics_window
                .clone()
        };
        window
            .start_dragging()
            .map_err(|error| window_failure("desktop_lyrics_drag_failed", error))
    }

    pub fn fit_height(
        &self,
        font_size: u32,
    ) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        let window = {
            let mut state = self.lock_state();
            let window = state
                .resources
                .as_ref()
                .map(|resources| resources.lyrics_window.clone())
                .ok_or_else(|| {
                    DesktopLyricsWindowFailure::new(
                        "desktop_lyrics_unavailable",
                        "desktop lyrics window is not initialized",
                    )
                })?;
            state.font_size = font_size.clamp(16, 64);
            window
        };
        resize_height(&window, font_size.clamp(16, 64))?;
        self.ensure_topmost()?;
        Ok(self.snapshot())
    }

    pub fn enforce_height(&self) {
        let (window, font_size) = {
            let state = self.lock_state();
            let Some(resources) = state.resources.as_ref() else {
                return;
            };
            (resources.lyrics_window.clone(), state.font_size)
        };
        let Ok(size) = window.inner_size() else {
            return;
        };
        let Ok(scale) = window.scale_factor() else {
            return;
        };
        let expected = lyrics_height(font_size);
        let actual = f64::from(size.height) / scale;
        if (actual - expected).abs() > 0.5 {
            if let Err(error) = resize_height(&window, font_size) {
                eprintln!("desktop lyrics height correction failed: {}", error.message);
            }
        }
    }

    fn unlock_internal(&self) -> Result<DesktopLyricsWindowSnapshot, DesktopLyricsWindowFailure> {
        let mut state = self.lock_state();
        if let Some(resources) = state.resources.as_ref() {
            resources
                .lyrics_window
                .set_ignore_cursor_events(false)
                .map_err(|error| window_failure("desktop_lyrics_unlock_failed", error))?;
            resources.native_helper.hide();
        }
        state.lifecycle.mark_unlocked();
        let snapshot = state.lifecycle.snapshot();
        drop(state);
        self.ensure_topmost()?;
        Ok(snapshot)
    }

    pub fn maintain_topmost(&self) {
        if let Err(error) = self.ensure_topmost() {
            eprintln!(
                "desktop lyrics topmost correction failed: {}",
                error.message
            );
        }
    }

    fn ensure_topmost(&self) -> Result<(), DesktopLyricsWindowFailure> {
        self.ensure_topmost_for_generation(None)
    }

    fn ensure_topmost_for_generation(
        &self,
        expected_generation: Option<u64>,
    ) -> Result<(), DesktopLyricsWindowFailure> {
        let (window, helper) = {
            let state = self.lock_state();
            if !state.lifecycle.visible {
                return Ok(());
            }
            let resources = state.resources.as_ref().ok_or_else(|| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_unavailable",
                    "desktop lyrics windows are not initialized",
                )
            })?;
            if !resource_generation_matches(resources.generation, expected_generation) {
                return Ok(());
            }
            (
                resources.lyrics_window.clone(),
                state
                    .lifecycle
                    .locked
                    .then_some(resources.native_helper.hwnd),
            )
        };
        let lyrics = window
            .hwnd()
            .map_err(|error| window_failure("desktop_lyrics_handle_failed", error))?;
        set_native_topmost(HWND(lyrics.0 as isize))?;
        if let Some(helper) = helper {
            let position = window
                .outer_position()
                .map_err(|error| window_failure("desktop_lyrics_position_failed", error))?;
            let size = window
                .outer_size()
                .map_err(|error| window_failure("desktop_lyrics_size_failed", error))?;
            let scale = window
                .scale_factor()
                .map_err(|error| window_failure("desktop_lyrics_scale_failed", error))?;
            set_helper_bounds(helper, helper_bounds(position, size, scale))?;
        }
        Ok(())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ServiceState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn resource_generation_matches(actual: u64, expected: Option<u64>) -> bool {
    expected.is_none_or(|expected| actual == expected)
}

fn create_windows(
    app: &AppHandle,
    service: Weak<DesktopLyricsWindowService>,
    font_size: u32,
    generation: u64,
) -> Result<WindowResources, DesktopLyricsWindowFailure> {
    let height = lyrics_height(font_size);
    let lyrics_window = WebviewWindowBuilder::new(
        app,
        LYRICS_WINDOW_LABEL,
        WebviewUrl::App("index.html?window=desktop-lyrics".into()),
    )
    .title("Resona Desktop Lyrics")
    .inner_size(LYRICS_WIDTH, height)
    .min_inner_size(MIN_LYRICS_WIDTH as f64, MIN_LYRICS_HEIGHT as f64)
    .max_inner_size(MAX_LYRICS_WIDTH as f64, 240.0)
    .resizable(true)
    .closable(false)
    .decorations(false)
    .transparent(true)
    .background_color((0, 0, 0, 0).into())
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .focused(false)
    .visible(false)
    .center()
    .build()
    .map_err(|error| window_failure("desktop_lyrics_create_failed", error))?;

    restore_geometry(app, &lyrics_window, height);

    let lyrics_hwnd = lyrics_window
        .hwnd()
        .map_err(|error| window_failure("desktop_lyrics_handle_failed", error))?;
    let owner = lyrics_hwnd.0 as isize;
    let native_helper = match NativeUnlockHelper::create(app, owner, service.clone()) {
        Ok(helper) => helper,
        Err(error) => {
            let _ = lyrics_window.close();
            return Err(error);
        }
    };
    if let Err(error) = set_native_topmost(HWND(owner)) {
        let _ = lyrics_window.close();
        return Err(error);
    }
    let topmost_observer = match TopmostObserver::create(app, service, generation) {
        Ok(observer) => observer,
        Err(error) => {
            let _ = lyrics_window.close();
            return Err(error);
        }
    };

    Ok(WindowResources {
        generation,
        _topmost_observer: topmost_observer,
        native_helper,
        lyrics_window,
    })
}

fn restore_geometry(app: &AppHandle, window: &WebviewWindow, height: f64) {
    let Ok(data_dir) = app.path().app_local_data_dir() else {
        return;
    };
    let Ok(bytes) = std::fs::read(data_dir.join(GEOMETRY_FILE)) else {
        return;
    };
    let Ok(saved) = serde_json::from_slice::<WindowGeometry>(&bytes) else {
        eprintln!("desktop lyrics geometry file is invalid; using centered defaults");
        return;
    };
    let Ok(monitors) = app.available_monitors() else {
        return;
    };
    let Some(monitor) = select_restore_monitor(&saved, &monitors) else {
        return;
    };
    let restored = constrain_geometry(saved, monitor.work_area(), monitor.scale_factor(), height);

    // Move the hidden window to the target monitor before applying its physical
    // size so mixed-DPI restoration does not use the primary monitor's scale.
    if let Err(error) = window.set_position(PhysicalPosition::new(restored.x, restored.y)) {
        eprintln!("desktop lyrics position restore failed: {error}");
    }
    if let Err(error) = window.set_size(PhysicalSize::new(restored.width, restored.height)) {
        eprintln!("desktop lyrics size restore failed: {error}");
    }
    // A cross-monitor DPI transition can apply a suggested native rectangle.
    // Reassert the saved physical origin after the final size is known.
    if let Err(error) = window.set_position(PhysicalPosition::new(restored.x, restored.y)) {
        eprintln!("desktop lyrics position restore failed: {error}");
    }
}

fn lyrics_height(font_size: u32) -> f64 {
    (56.0 + 2.24 * f64::from(font_size)).clamp(MIN_LYRICS_HEIGHT as f64, 240.0)
}

fn resize_height(window: &WebviewWindow, font_size: u32) -> Result<(), DesktopLyricsWindowFailure> {
    let size = window
        .inner_size()
        .map_err(|error| window_failure("desktop_lyrics_size_failed", error))?;
    let scale = window
        .scale_factor()
        .map_err(|error| window_failure("desktop_lyrics_scale_failed", error))?;
    let width = f64::from(size.width) / scale;
    window
        .set_size(LogicalSize::new(width, lyrics_height(font_size)))
        .map_err(|error| window_failure("desktop_lyrics_resize_failed", error))
}

fn constrain_geometry(
    saved: WindowGeometry,
    area: &tauri::PhysicalRect<i32, u32>,
    scale_factor: f64,
    logical_height: f64,
) -> WindowGeometry {
    let minimum_width = physical_dimension(MIN_LYRICS_WIDTH as f64, scale_factor)
        .min(area.size.width)
        .max(1);
    let width = saved.width.clamp(minimum_width, area.size.width);
    let height = physical_dimension(logical_height, scale_factor)
        .min(area.size.height)
        .max(1);
    let x = saved.x.clamp(
        area.position.x,
        area.position.x + area.size.width as i32 - width as i32,
    );
    let y = saved.y.clamp(
        area.position.y,
        area.position.y + area.size.height as i32 - height as i32,
    );
    WindowGeometry {
        x,
        y,
        width,
        height,
    }
}

fn physical_dimension(logical: f64, scale_factor: f64) -> u32 {
    (logical * scale_factor).round().clamp(1.0, u32::MAX as f64) as u32
}

fn select_restore_monitor<'a>(
    saved: &WindowGeometry,
    monitors: &'a [tauri::Monitor],
) -> Option<&'a tauri::Monitor> {
    let work_areas = monitors
        .iter()
        .map(tauri::Monitor::work_area)
        .collect::<Vec<_>>();
    select_restore_area_index(saved, &work_areas).and_then(|index| monitors.get(index))
}

fn select_restore_area_index(
    saved: &WindowGeometry,
    work_areas: &[&tauri::PhysicalRect<i32, u32>],
) -> Option<usize> {
    work_areas
        .iter()
        .enumerate()
        .filter_map(|(index, area)| {
            let overlap = intersection_area(saved, area);
            (overlap > 0).then_some((index, overlap))
        })
        .max_by_key(|(_, overlap)| *overlap)
        .map(|(index, _)| index)
        .or_else(|| {
            work_areas
                .iter()
                .enumerate()
                .min_by_key(|(_, area)| squared_center_distance(saved, area))
                .map(|(index, _)| index)
        })
}

fn intersection_area(saved: &WindowGeometry, area: &tauri::PhysicalRect<i32, u32>) -> u64 {
    let left = i64::from(saved.x).max(i64::from(area.position.x));
    let top = i64::from(saved.y).max(i64::from(area.position.y));
    let right = (i64::from(saved.x) + i64::from(saved.width))
        .min(i64::from(area.position.x) + i64::from(area.size.width));
    let bottom = (i64::from(saved.y) + i64::from(saved.height))
        .min(i64::from(area.position.y) + i64::from(area.size.height));
    let width = (right - left).max(0) as u64;
    let height = (bottom - top).max(0) as u64;
    width.saturating_mul(height)
}

fn squared_center_distance(saved: &WindowGeometry, area: &tauri::PhysicalRect<i32, u32>) -> i128 {
    let saved_x = i128::from(saved.x) * 2 + i128::from(saved.width);
    let saved_y = i128::from(saved.y) * 2 + i128::from(saved.height);
    let area_x = i128::from(area.position.x) * 2 + i128::from(area.size.width);
    let area_y = i128::from(area.position.y) * 2 + i128::from(area.size.height);
    let dx = saved_x - area_x;
    let dy = saved_y - area_y;
    dx * dx + dy * dy
}

fn position_helper(window: &WebviewWindow, helper: HWND) -> Result<(), DesktopLyricsWindowFailure> {
    let position = window
        .outer_position()
        .map_err(|error| window_failure("desktop_lyrics_position_failed", error))?;
    let size = window
        .outer_size()
        .map_err(|error| window_failure("desktop_lyrics_size_failed", error))?;
    let scale = window
        .scale_factor()
        .map_err(|error| window_failure("desktop_lyrics_scale_failed", error))?;
    set_helper_bounds(helper, helper_bounds(position, size, scale))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HelperBounds {
    x: i32,
    y: i32,
    size: u32,
}

fn helper_bounds(
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
) -> HelperBounds {
    let helper_size = (HELPER_LOGICAL_SIZE * scale).round().max(1.0) as u32;
    let inset = (HELPER_LOGICAL_INSET * scale).round() as i32;
    HelperBounds {
        x: position.x + (size.width as i32 - helper_size as i32) / 2,
        y: position.y + inset,
        size: helper_size,
    }
}

fn window_failure(code: &str, error: impl std::fmt::Display) -> DesktopLyricsWindowFailure {
    DesktopLyricsWindowFailure::new(
        code,
        format!("desktop lyrics window operation failed: {error}"),
    )
}

fn set_native_topmost(hwnd: HWND) -> Result<(), DesktopLyricsWindowFailure> {
    let positioned = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
        )
    };
    if positioned.as_bool() {
        Ok(())
    } else {
        Err(window_failure(
            "desktop_lyrics_topmost_failed",
            WindowsError::from_win32(),
        ))
    }
}

#[derive(Default)]
struct CorrectionGate(AtomicBool);

impl CorrectionGate {
    fn begin(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    fn finish(&self) {
        self.0.store(false, Ordering::Release);
    }
}

struct TopmostObserverState {
    app: AppHandle,
    service: Weak<DesktopLyricsWindowService>,
    generation: u64,
    pending: CorrectionGate,
    last_event: AtomicU32,
}

impl TopmostObserverState {
    fn request_correction(self: &Arc<Self>, event: u32) {
        self.last_event.store(event, Ordering::Relaxed);
        if !self.pending.begin() {
            return;
        }

        let state = Arc::clone(self);
        let app = self.app.clone();
        if let Err(error) = app.run_on_main_thread(move || {
            if let Some(service) = state.service.upgrade() {
                if let Err(error) = service.ensure_topmost_for_generation(Some(state.generation)) {
                    eprintln!(
                        "desktop lyrics topmost event correction failed (event {}): {}",
                        state.last_event.load(Ordering::Relaxed),
                        error.message
                    );
                }
            }
            state.pending.finish();
        }) {
            self.pending.finish();
            eprintln!(
                "desktop lyrics topmost event dispatch failed (event {}): {error}",
                self.last_event.load(Ordering::Relaxed)
            );
        }
    }
}

struct TopmostObserver {
    hooks: Vec<isize>,
    _state: Arc<TopmostObserverState>,
}

impl TopmostObserver {
    fn create(
        app: &AppHandle,
        service: Weak<DesktopLyricsWindowService>,
        generation: u64,
    ) -> Result<Self, DesktopLyricsWindowFailure> {
        let state = Arc::new(TopmostObserverState {
            app: app.clone(),
            service,
            generation,
            pending: CorrectionGate::default(),
            last_event: AtomicU32::new(0),
        });
        let state_for_main = Arc::clone(&state);
        let (result_sender, result_receiver) = mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let result = install_topmost_hooks(&state_for_main);
            if let Err(result) = result_sender.send(result) {
                if let Ok(hooks) = result.0 {
                    uninstall_topmost_hooks(&hooks);
                }
            }
        })
        .map_err(|error| window_failure("desktop_lyrics_topmost_hook_dispatch_failed", error))?;

        let hooks = result_receiver
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_topmost_hook_dispatch_failed",
                    format!(
                        "desktop lyrics topmost observer did not respond within 5 seconds: {error}"
                    ),
                )
            })??;
        Ok(Self {
            hooks,
            _state: state,
        })
    }
}

impl Drop for TopmostObserver {
    fn drop(&mut self) {
        // WinEvent hooks must be removed on the thread that installed them.
        let hooks = std::mem::take(&mut self.hooks);
        if let Err(error) = self
            ._state
            .app
            .run_on_main_thread(move || uninstall_topmost_hooks(&hooks))
        {
            eprintln!("desktop lyrics topmost observer removal dispatch failed: {error}");
        }
    }
}

type TopmostObserverRegistry = Mutex<HashMap<isize, Weak<TopmostObserverState>>>;

fn topmost_observer_registry() -> &'static TopmostObserverRegistry {
    static REGISTRY: OnceLock<TopmostObserverRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn install_topmost_hooks(
    state: &Arc<TopmostObserverState>,
) -> Result<Vec<isize>, DesktopLyricsWindowFailure> {
    let mut hooks = Vec::with_capacity(TOPMOST_EVENTS.len());
    for event in TOPMOST_EVENTS {
        let hook = unsafe {
            SetWinEventHook(
                event,
                event,
                HINSTANCE(0),
                Some(topmost_win_event_callback),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.0 == 0 {
            let error = WindowsError::from_win32();
            uninstall_topmost_hooks(&hooks);
            return Err(DesktopLyricsWindowFailure::new(
                "desktop_lyrics_topmost_hook_failed",
                format!("failed to observe Windows event {event}: {error}"),
            ));
        }
        topmost_observer_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(hook.0, Arc::downgrade(state));
        hooks.push(hook.0);
    }
    Ok(hooks)
}

fn uninstall_topmost_hooks(hooks: &[isize]) {
    {
        let mut registry = topmost_observer_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for hook in hooks {
            registry.remove(hook);
        }
    }
    for hook in hooks {
        if !unsafe { UnhookWinEvent(HWINEVENTHOOK(*hook)) }.as_bool() {
            eprintln!(
                "desktop lyrics topmost observer removal failed: {}",
                WindowsError::from_win32()
            );
        }
    }
}

unsafe extern "system" fn topmost_win_event_callback(
    hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _object_id: i32,
    _child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let state = topmost_observer_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&hook.0)
        .and_then(Weak::upgrade);
    if let Some(state) = state {
        state.request_correction(event);
    }
}

enum NativeHelperCommand {
    Unlock,
    Shutdown,
}

struct NativeHelperData {
    commands: Sender<NativeHelperCommand>,
    hovered: Cell<bool>,
    tracking_leave: Cell<bool>,
}

struct NativeUnlockHelper {
    hwnd: HWND,
    commands: Sender<NativeHelperCommand>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl NativeUnlockHelper {
    fn create(
        app: &AppHandle,
        owner: isize,
        service: Weak<DesktopLyricsWindowService>,
    ) -> Result<Self, DesktopLyricsWindowFailure> {
        let (commands, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("resona-desktop-lyrics-unlock".to_owned())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        NativeHelperCommand::Unlock => {
                            if let Some(service) = service.upgrade() {
                                if let Err(error) = service.unlock_internal() {
                                    eprintln!(
                                        "desktop lyrics native unlock failed: {}",
                                        error.message
                                    );
                                }
                            } else {
                                break;
                            }
                        }
                        NativeHelperCommand::Shutdown => break,
                    }
                }
            })
            .map_err(|error| {
                DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_helper_worker_failed",
                    format!("failed to start desktop lyrics helper worker: {error}"),
                )
            })?;

        let helper_commands = commands.clone();
        let (result_sender, result_receiver) = mpsc::sync_channel(1);
        if let Err(error) = app.run_on_main_thread(move || {
            let result = create_native_helper_window(owner, helper_commands);
            let _ = result_sender.send(result);
        }) {
            let _ = commands.send(NativeHelperCommand::Shutdown);
            let _ = worker.join();
            return Err(window_failure(
                "desktop_lyrics_helper_dispatch_failed",
                error,
            ));
        }

        let hwnd = match result_receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => HWND(hwnd),
            Ok(Err(error)) => {
                let _ = commands.send(NativeHelperCommand::Shutdown);
                let _ = worker.join();
                return Err(error);
            }
            Err(error) => {
                let _ = commands.send(NativeHelperCommand::Shutdown);
                let _ = worker.join();
                return Err(DesktopLyricsWindowFailure::new(
                    "desktop_lyrics_helper_dispatch_failed",
                    format!(
                        "desktop lyrics helper creation did not respond within 5 seconds: {error}"
                    ),
                ));
            }
        };

        Ok(Self {
            hwnd,
            commands,
            worker: Mutex::new(Some(worker)),
        })
    }

    fn show(&self) -> Result<(), DesktopLyricsWindowFailure> {
        if !unsafe { IsWindow(self.hwnd) }.as_bool() {
            return Err(DesktopLyricsWindowFailure::new(
                "desktop_lyrics_helper_unavailable",
                "desktop lyrics helper window is no longer available",
            ));
        }
        set_helper_alpha(self.hwnd, HELPER_IDLE_ALPHA);
        unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
        set_native_topmost(self.hwnd)
    }

    fn hide(&self) {
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
}

fn set_helper_bounds(hwnd: HWND, bounds: HelperBounds) -> Result<(), DesktopLyricsWindowFailure> {
    let size = i32::try_from(bounds.size).unwrap_or(i32::MAX);
    let radius = (size / 3).max(2);
    let region = unsafe { CreateRoundRectRgn(0, 0, size + 1, size + 1, radius, radius) };
    if region.0 == 0 {
        return Err(DesktopLyricsWindowFailure::new(
            "desktop_lyrics_helper_shape_failed",
            "failed to create desktop lyrics helper window region",
        ));
    }
    if unsafe { SetWindowRgn(hwnd, region, true) } == 0 {
        unsafe { DeleteObject(region) };
        return Err(DesktopLyricsWindowFailure::new(
            "desktop_lyrics_helper_shape_failed",
            "failed to apply desktop lyrics helper window region",
        ));
    }
    let positioned = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            bounds.x,
            bounds.y,
            size,
            size,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
    if !positioned.as_bool() {
        return Err(window_failure(
            "desktop_lyrics_helper_position_failed",
            WindowsError::from_win32(),
        ));
    }
    Ok(())
}

impl Drop for NativeUnlockHelper {
    fn drop(&mut self) {
        let _ = self.commands.send(NativeHelperCommand::Shutdown);
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

fn create_native_helper_window(
    owner: isize,
    commands: Sender<NativeHelperCommand>,
) -> Result<isize, DesktopLyricsWindowFailure> {
    register_helper_class()?;
    // Creation is synchronous. The caller owns the data until WM_NCCREATE takes it.
    let mut pending = Some(Rc::new(NativeHelperData {
        commands,
        hovered: Cell::new(false),
        tracking_leave: Cell::new(false),
    }));
    let instance = unsafe { GetModuleHandleW(None) }
        .map_err(|error| window_failure("desktop_lyrics_helper_module_handle_failed", error))?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            HELPER_CLASS_NAME,
            windows::w!("Resona Unlock Desktop Lyrics"),
            WS_POPUP,
            0,
            0,
            HELPER_LOGICAL_SIZE as i32,
            HELPER_LOGICAL_SIZE as i32,
            HWND(owner),
            None,
            instance,
            Some(std::ptr::addr_of_mut!(pending).cast()),
        )
    };
    if hwnd.0 == 0 {
        return Err(window_failure(
            "desktop_lyrics_helper_create_failed",
            WindowsError::from_win32(),
        ));
    }
    if !unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA) }.as_bool() {
        unsafe { DestroyWindow(hwnd) };
        return Err(window_failure(
            "desktop_lyrics_helper_alpha_failed",
            WindowsError::from_win32(),
        ));
    }
    Ok(hwnd.0)
}

fn register_helper_class() -> Result<(), DesktopLyricsWindowFailure> {
    static REGISTRATION: OnceLock<Result<(), String>> = OnceLock::new();
    let registration = REGISTRATION.get_or_init(|| {
        let instance = unsafe { GetModuleHandleW(None) }.map_err(|error| error.to_string())?;
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|error| error.to_string())?;
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(helper_window_proc),
            hInstance: HINSTANCE(instance.0),
            hCursor: cursor,
            lpszClassName: HELPER_CLASS_NAME,
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            Err(WindowsError::from_win32().to_string())
        } else {
            Ok(())
        }
    });
    registration.clone().map_err(|error| {
        DesktopLyricsWindowFailure::new(
            "desktop_lyrics_helper_class_failed",
            format!("failed to register desktop lyrics helper class: {error}"),
        )
    })
}

unsafe extern "system" fn helper_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        let pending = &mut *create.lpCreateParams.cast::<Option<Rc<NativeHelperData>>>();
        let Some(data) = pending.take() else {
            return LRESULT(0);
        };
        let ptr = Rc::into_raw(data);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != ptr as isize {
            drop(Rc::from_raw(ptr));
            return LRESULT(0);
        }
        return LRESULT(1);
    }
    let reference_data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut NativeHelperData;
    if reference_data.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Rc::from_raw(reference_data));
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    // Win32 calls can re-enter this procedure, including destruction.
    Rc::increment_strong_count(reference_data);
    let data = Rc::from_raw(reference_data);
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SHOWWINDOW => {
            set_helper_alpha(hwnd, HELPER_IDLE_ALPHA);
            data.hovered.set(false);
            data.tracking_leave.set(false);
            InvalidateRect(hwnd, None, false);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            set_helper_alpha(hwnd, HELPER_HOVER_ALPHA);
            if !data.tracking_leave.get() {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tracking).as_bool() {
                    data.tracking_leave.set(true);
                } else {
                    log::warn!(
                        "lyrics helper mouse-leave tracking failed: {}",
                        WindowsError::from_win32()
                    );
                }
            }
            if !data.hovered.get() {
                data.hovered.set(true);
                InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            set_helper_alpha(hwnd, HELPER_IDLE_ALPHA);
            data.hovered.set(false);
            data.tracking_leave.set(false);
            InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = data.commands.send(NativeHelperCommand::Unlock);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_helper(hwnd, data.hovered.get());
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn set_helper_alpha(hwnd: HWND, alpha: u8) {
    unsafe {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

unsafe fn paint_helper(hwnd: HWND, hovered: bool) {
    let mut paint = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut paint);
    let mut rect = RECT::default();
    GetClientRect(hwnd, &mut rect);

    let background = if hovered {
        COLORREF(0x004C4C52)
    } else {
        COLORREF(0x00323236)
    };
    let brush = CreateSolidBrush(background);
    FillRect(hdc, &rect, brush);
    DeleteObject(brush);

    if !hovered {
        EndPaint(hwnd, &paint);
        return;
    }

    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let font_height = -(width.min(height) * 18 / HELPER_LOGICAL_SIZE as i32).max(12);
    if let Some(font) = create_unlock_font(hdc, font_height) {
        let old_font = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00FFFFFF));
        let mut glyph = [UNLOCK_GLYPH];
        DrawTextW(
            hdc,
            &mut glyph,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(hdc, old_font);
        DeleteObject(font);
    }
    EndPaint(hwnd, &paint);
}

unsafe fn create_unlock_font(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    height: i32,
) -> Option<windows::Win32::Graphics::Gdi::HFONT> {
    for face in [
        windows::w!("Segoe Fluent Icons"),
        windows::w!("Segoe MDL2 Assets"),
    ] {
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32,
            face,
        );
        if font.0 == 0 {
            continue;
        }
        let old_font = SelectObject(hdc, font);
        let glyph_text = [UNLOCK_GLYPH, 0];
        let mut glyph_index = u16::MAX;
        let glyph_count = GetGlyphIndicesW(
            hdc,
            PCWSTR(glyph_text.as_ptr()),
            1,
            &mut glyph_index,
            GGI_MARK_NONEXISTING_GLYPHS,
        );
        SelectObject(hdc, old_font);
        if glyph_count != u32::MAX && glyph_index != u16::MAX {
            return Some(font);
        }
        DeleteObject(font);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(dev))]
    #[test]
    #[ignore = "requires an interactive Windows desktop; run scripts/test-windows-lyrics.ps1"]
    fn native_lyrics_geometry_and_lock_lifecycle() {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};

        crate::platform::initialize_process();
        let mut context = tauri::generate_context!();
        context.config_mut().identifier = std::env::var("RESONA_TEST_LYRICS_ID")
            .expect("run scripts/test-windows-lyrics.ps1 for manifest setup and profile cleanup");
        let service = Arc::new(DesktopLyricsWindowService::default());
        let events = Arc::clone(&service);
        let (finished, result) = mpsc::sync_channel(1);
        let app = tauri::Builder::default()
            .any_thread()
            .setup(move |app| {
                let app = app.handle().clone();
                thread::spawn(move || {
                    let directory = app.path().app_local_data_dir().unwrap();
                    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let monitors = app.available_monitors().unwrap();
                        assert!(!monitors.is_empty());
                        for monitor in monitors.iter().chain(monitors.iter().rev()) {
                            let area = monitor.work_area();
                            eprintln!(
                                "lyrics target: {:?}, scale={}",
                                area,
                                monitor.scale_factor()
                            );
                            service.show(&app, Some(28)).unwrap();
                            service.window_ready().unwrap();
                            let window = app.get_webview_window(LYRICS_WINDOW_LABEL).unwrap();
                            window.set_position(area.position).unwrap();
                            // Synchronous queries also let the event thread process DPI/resize.
                            assert_eq!(window.outer_position().unwrap(), area.position);
                            assert_eq!(window.scale_factor().unwrap(), monitor.scale_factor());
                            for font_size in [16, 64] {
                                assert!(service.lock().unwrap().locked);
                                service.fit_height(font_size).unwrap();
                                service.persist_geometry(&app);
                                let position = window.outer_position().unwrap();
                                let size = window.outer_size().unwrap();
                                let expected =
                                    helper_bounds(position, size, monitor.scale_factor());
                                let helper = service
                                    .lock_state()
                                    .resources
                                    .as_ref()
                                    .unwrap()
                                    .native_helper
                                    .hwnd;
                                let mut actual = RECT::default();
                                unsafe {
                                    assert!(IsWindowVisible(helper).as_bool());
                                    assert!(GetWindowRect(helper, &mut actual).as_bool());
                                }
                                assert_eq!((actual.left, actual.top), (expected.x, expected.y));
                                assert_eq!(actual.right - actual.left, expected.size as i32);
                                assert_eq!(
                                    size.height,
                                    physical_dimension(
                                        lyrics_height(font_size),
                                        monitor.scale_factor()
                                    )
                                );
                                assert!(!service.unlock().unwrap().locked);
                            }
                            let saved: WindowGeometry = serde_json::from_slice(
                                &std::fs::read(directory.join(GEOMETRY_FILE)).unwrap(),
                            )
                            .unwrap();
                            service.hide(&app).unwrap();
                            let closing = std::time::Instant::now();
                            while app.get_webview_window(LYRICS_WINDOW_LABEL).is_some() {
                                assert!(closing.elapsed() < Duration::from_secs(5));
                                thread::sleep(Duration::from_millis(10));
                            }
                            assert!(!service.window_ready().unwrap().visible);
                            service.show(&app, Some(64)).unwrap();
                            service.window_ready().unwrap();
                            let restored = app.get_webview_window(LYRICS_WINDOW_LABEL).unwrap();
                            let expected = constrain_geometry(
                                saved,
                                area,
                                monitor.scale_factor(),
                                lyrics_height(64),
                            );
                            assert_eq!(
                                restored.outer_position().unwrap(),
                                PhysicalPosition::new(expected.x, expected.y)
                            );
                            assert_eq!(
                                restored.outer_size().unwrap(),
                                PhysicalSize::new(expected.width, expected.height)
                            );
                            service.hide(&app).unwrap();
                            let closing = std::time::Instant::now();
                            while app.get_webview_window(LYRICS_WINDOW_LABEL).is_some() {
                                assert!(closing.elapsed() < Duration::from_secs(5));
                                thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }));
                    finished.send(checked.is_ok()).unwrap();
                    app.exit(0);
                });
                Ok(())
            })
            .build(context)
            .unwrap();
        assert_eq!(
            app.run_return(move |_, event| {
                if let tauri::RunEvent::WindowEvent { label, event, .. } = event {
                    if label == LYRICS_WINDOW_LABEL {
                        match event {
                            tauri::WindowEvent::Resized(_) => events.enforce_height(),
                            tauri::WindowEvent::ScaleFactorChanged { .. } => {
                                events.maintain_topmost()
                            }
                            _ => {}
                        }
                    }
                }
            }),
            0
        );
        assert!(result.recv_timeout(Duration::from_secs(30)).unwrap());
    }

    #[test]
    fn native_helper_hover_leave_and_reshow() {
        use windows::Win32::UI::WindowsAndMessaging::{GetLayeredWindowAttributes, SendMessageW};
        struct Helper(HWND);
        impl Drop for Helper {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }
        let (commands, receiver) = mpsc::channel();
        let helper = Helper(HWND(create_native_helper_window(0, commands).unwrap()));
        let hwnd = helper.0;
        let assert_state = |hovered: bool, expected_alpha: u8| unsafe {
            let data = &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const NativeHelperData);
            assert_eq!(data.hovered.get(), hovered);
            if !hovered {
                assert!(!data.tracking_leave.get());
            }
            let mut alpha = 0;
            assert!(GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), None).as_bool());
            assert_eq!(alpha, expected_alpha);
        };
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            assert_state(false, HELPER_IDLE_ALPHA);
            for _ in 0..2 {
                SendMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), LPARAM(0));
                assert_state(true, HELPER_HOVER_ALPHA);
                SendMessageW(hwnd, WM_MOUSELEAVE, WPARAM(0), LPARAM(0));
                assert_state(false, HELPER_IDLE_ALPHA);
            }
            SendMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), LPARAM(0));
            ShowWindow(hwnd, SW_HIDE);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            assert_state(false, HELPER_IDLE_ALPHA);
            SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
        }
        assert!(matches!(
            receiver.try_recv(),
            Ok(NativeHelperCommand::Unlock)
        ));
    }

    #[test]
    fn helper_bounds_follow_window_and_scale() {
        assert_eq!(
            helper_bounds(
                PhysicalPosition::new(100, 200),
                PhysicalSize::new(760, 148),
                1.0,
            ),
            HelperBounds {
                x: 461,
                y: 208,
                size: 38,
            }
        );
        assert_eq!(
            helper_bounds(
                PhysicalPosition::new(-1200, 80),
                PhysicalSize::new(1140, 222),
                1.5,
            ),
            HelperBounds {
                x: -659,
                y: 92,
                size: 57,
            }
        );
    }

    #[test]
    fn restored_geometry_is_constrained_to_a_visible_work_area_and_target_dpi() {
        let work_area = tauri::PhysicalRect {
            position: PhysicalPosition::new(-1920, 0),
            size: PhysicalSize::new(1920, 1040),
        };
        let restored = constrain_geometry(
            WindowGeometry {
                x: 5000,
                y: 4000,
                width: 320,
                height: 80,
            },
            &work_area,
            1.5,
            lyrics_height(28),
        );
        assert_eq!(restored.width, MIN_LYRICS_WIDTH * 3 / 2);
        assert_eq!(restored.height, 195);
        assert!(restored.x >= work_area.position.x);
        assert!(
            restored.x + restored.width as i32
                <= work_area.position.x + work_area.size.width as i32
        );
        assert!(restored.y >= work_area.position.y);
        assert!(
            restored.y + restored.height as i32
                <= work_area.position.y + work_area.size.height as i32
        );
    }

    #[test]
    fn restore_monitor_selection_uses_largest_visible_area() {
        let primary = tauri::PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(2560, 1440),
        };
        let secondary = tauri::PhysicalRect {
            position: PhysicalPosition::new(-960, 0),
            size: PhysicalSize::new(960, 1707),
        };
        let saved = WindowGeometry {
            x: -850,
            y: 120,
            width: 1443,
            height: 218,
        };

        assert_eq!(
            select_restore_area_index(&saved, &[&primary, &secondary]),
            Some(1)
        );
        let restored = constrain_geometry(saved, &secondary, 1.5, lyrics_height(28));
        assert_eq!(restored.x, secondary.position.x);
        assert_eq!(restored.width, secondary.size.width);
        assert!(restored.x < 0);
    }

    #[test]
    fn monitor_distance_handles_windows_outside_all_work_areas() {
        let primary = tauri::PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(2560, 1440),
        };
        let secondary = tauri::PhysicalRect {
            position: PhysicalPosition::new(-960, 0),
            size: PhysicalSize::new(960, 1707),
        };
        let saved = WindowGeometry {
            x: -1200,
            y: 2200,
            width: 760,
            height: 150,
        };

        assert!(
            squared_center_distance(&saved, &secondary) < squared_center_distance(&saved, &primary)
        );
        assert_eq!(
            select_restore_area_index(&saved, &[&primary, &secondary]),
            Some(1)
        );
        assert_eq!(select_restore_area_index(&saved, &[]), None);
    }

    #[test]
    fn lifecycle_snapshot_preserves_valid_visible_and_locked_state() {
        let mut lifecycle = Lifecycle::default();
        assert_eq!(
            lifecycle.ensure_lockable().unwrap_err().code,
            "desktop_lyrics_not_visible"
        );
        lifecycle.mark_visible();
        lifecycle.ensure_lockable().unwrap();
        lifecycle.mark_locked();
        assert_eq!(
            lifecycle.snapshot(),
            DesktopLyricsWindowSnapshot {
                supported: true,
                layer_shell: false,
                visible: true,
                locked: true,
            }
        );
        lifecycle.mark_unlocked();
        assert!(!lifecycle.snapshot().locked);
        lifecycle.mark_hidden();
        assert!(!lifecycle.snapshot().visible);
    }

    #[test]
    fn topmost_observer_only_subscribes_to_selected_system_events() {
        assert_eq!(
            TOPMOST_EVENTS,
            [
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_DESKTOPSWITCH,
                EVENT_SYSTEM_MINIMIZEEND,
            ]
        );
        assert!(TOPMOST_EVENTS
            .windows(2)
            .all(|events| events[0] != events[1]));
    }

    #[test]
    fn correction_gate_coalesces_events_until_the_task_finishes() {
        let gate = CorrectionGate::default();
        assert!(gate.begin());
        assert!(!gate.begin());
        gate.finish();
        assert!(gate.begin());
    }

    #[test]
    fn stale_resource_generations_are_ignored() {
        assert!(resource_generation_matches(7, None));
        assert!(resource_generation_matches(7, Some(7)));
        assert!(!resource_generation_matches(8, Some(7)));
    }
}
