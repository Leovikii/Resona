// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, LogicalSize, Manager, PhysicalPosition, Runtime, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::compression::CompressionFailure;
use crate::platform::{window_geometry, window_material};

pub const LABEL: &str = "audio-compression";
const GEOMETRY_FILE: &str = "audio-compression-window.json";
const DEFAULT_WIDTH: f64 = 720.0;
const DEFAULT_HEIGHT: f64 = 500.0;
const MIN_WIDTH: u32 = 640;
const MIN_HEIGHT: u32 = 440;
const MAX_WIDTH: u32 = 960;
const MAX_HEIGHT: u32 = 720;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowGeometry {
    #[serde(default)]
    geometry_version: u8,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

pub fn show<R: Runtime>(app: &AppHandle<R>) -> Result<(), CompressionFailure> {
    if let Some(window) = app.get_webview_window(LABEL) {
        window
            .show()
            .map_err(|error| window_error("show_failed", error))?;
        window
            .unminimize()
            .map_err(|error| window_error("restore_failed", error))?;
        window
            .set_focus()
            .map_err(|error| window_error("focus_failed", error))?;
        return Ok(());
    }
    let material = window_material::preferred_for(LABEL);
    let url = format!(
        "index.html?window=audio-compression&material={}",
        material.query_value()
    );
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(url.into()))
        .title("Resona - Audio Compression")
        .inner_size(DEFAULT_WIDTH, DEFAULT_HEIGHT)
        .min_inner_size(MIN_WIDTH as f64, MIN_HEIGHT as f64)
        .resizable(true)
        .decorations(false)
        .background_color((16, 17, 19, 255).into())
        .visible(false)
        .center();
    let window = window_material::configure_builder(builder, material)
        .build()
        .or_else(|error| app.get_webview_window(LABEL).ok_or(error))
        .map_err(|error| window_error("create_failed", error))?;
    crate::platform::window_controls::apply(&window);
    crate::platform::file_drop::install(&window);
    restore_geometry(app, &window);
    Ok(())
}

pub fn persist_geometry<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window(LABEL) else {
        return;
    };
    let Ok(position) = window_geometry::position(&window) else {
        return;
    };
    if window.is_maximized().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(size) = window_geometry::inner_size(&window) else {
        return;
    };
    let geometry = WindowGeometry {
        geometry_version: 1,
        x: position.x,
        y: position.y,
        width: size.width.clamp(MIN_WIDTH, MAX_WIDTH),
        height: size.height.clamp(MIN_HEIGHT, MAX_HEIGHT),
    };
    let Ok(data_dir) = app.path().app_local_data_dir() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        eprintln!("audio compression geometry directory failed: {error}");
        return;
    }
    match serde_json::to_vec(&geometry) {
        Ok(bytes) => {
            if let Err(error) = crate::stored_state::write(&data_dir.join(GEOMETRY_FILE), &bytes) {
                eprintln!("audio compression geometry save failed: {error}");
            }
        }
        Err(error) => eprintln!("audio compression geometry serialization failed: {error}"),
    }
}

fn restore_geometry<R: Runtime>(app: &AppHandle<R>, window: &WebviewWindow<R>) {
    let Ok(data_dir) = app.path().app_local_data_dir() else {
        return;
    };
    let default = WindowGeometry {
        geometry_version: 1,
        x: 0,
        y: 0,
        width: DEFAULT_WIDTH as u32,
        height: DEFAULT_HEIGHT as u32,
    };
    let mut saved = match std::fs::read(data_dir.join(GEOMETRY_FILE)) {
        Ok(bytes) => serde_json::from_slice::<WindowGeometry>(&bytes).unwrap_or_else(|error| {
            eprintln!("audio compression geometry invalid; using defaults: {error}");
            default
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => default,
        Err(error) => {
            eprintln!("audio compression geometry read failed; using defaults: {error}");
            default
        }
    };
    let Ok(scale) = window.scale_factor() else {
        return;
    };
    if saved.geometry_version != 1 {
        saved = default;
    }
    saved.width = saved.width.clamp(MIN_WIDTH, MAX_WIDTH);
    saved.height = saved.height.clamp(MIN_HEIGHT, MAX_HEIGHT);
    match window_geometry::max_inner_size(window) {
        Ok(Some(max)) => {
            saved.width = saved.width.min(max.width);
            saved.height = saved.height.min(max.height);
        }
        Ok(None) => {}
        Err(error) => eprintln!("audio compression work area unavailable: {error}"),
    }
    if window_geometry::supports_absolute_position() {
        let Ok(monitors) = app.available_monitors() else {
            return;
        };
        let areas = monitors
            .iter()
            .map(|monitor| monitor.work_area())
            .collect::<Vec<_>>();
        let Some(restored) = constrain_geometry(saved, &areas, scale) else {
            return;
        };
        saved = restored;
        if let Err(error) = window.set_position(PhysicalPosition::new(saved.x, saved.y)) {
            eprintln!("audio compression position restore failed: {error}");
        }
    }
    if let Err(error) = window_geometry::resize(
        window,
        LogicalSize::new(saved.width, saved.height),
        LogicalSize::new(MIN_WIDTH.min(saved.width), MIN_HEIGHT.min(saved.height)),
    ) {
        eprintln!("audio compression size restore failed: {error}");
    }
}

fn constrain_geometry(
    saved: WindowGeometry,
    work_areas: &[&tauri::PhysicalRect<i32, u32>],
    scale: f64,
) -> Option<WindowGeometry> {
    let physical = LogicalSize::new(saved.width, saved.height).to_physical::<u32>(scale);
    let mut areas = work_areas
        .iter()
        .copied()
        .filter(|area| area.size.width > 0 && area.size.height > 0);
    let first = areas.clone().next()?;
    let area = areas
        .find(|area| {
            saved.x < area.position.x.saturating_add_unsigned(area.size.width)
                && saved.x.saturating_add_unsigned(physical.width) > area.position.x
                && saved.y < area.position.y.saturating_add_unsigned(area.size.height)
                && saved.y.saturating_add_unsigned(physical.height) > area.position.y
        })
        .unwrap_or(first);
    let logical_area = area.size.to_logical::<u32>(scale);
    let width = saved
        .width
        .clamp(MIN_WIDTH, MAX_WIDTH)
        .min(logical_area.width);
    let height = saved
        .height
        .clamp(MIN_HEIGHT, MAX_HEIGHT)
        .min(logical_area.height);
    let physical = LogicalSize::new(width, height).to_physical::<u32>(scale);
    let x = saved.x.clamp(
        area.position.x,
        area.position
            .x
            .saturating_add_unsigned(area.size.width.saturating_sub(physical.width)),
    );
    let y = saved.y.clamp(
        area.position.y,
        area.position
            .y
            .saturating_add_unsigned(area.size.height.saturating_sub(physical.height)),
    );
    Some(WindowGeometry {
        geometry_version: 1,
        x,
        y,
        width,
        height,
    })
}

fn window_error(code: &str, error: impl std::fmt::Display) -> CompressionFailure {
    CompressionFailure::new(
        &format!("audio_compression_window_{code}"),
        format!("audio compression window operation failed: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::PhysicalSize;

    #[test]
    fn fractional_scale_skips_empty_areas_and_handles_rounding_up() {
        let area = tauri::PhysicalRect {
            position: PhysicalPosition::new(-1000, 0),
            size: PhysicalSize::new(1000, 700),
        };
        let empty = tauri::PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(0, 0),
        };
        let saved = WindowGeometry {
            geometry_version: 1,
            x: 0,
            y: 0,
            width: MAX_WIDTH,
            height: MAX_HEIGHT,
        };
        let restored = constrain_geometry(saved, &[&empty, &area], 1.5).unwrap();
        assert_eq!((restored.x, restored.y), (-1000, 0));
    }

    #[test]
    fn restored_geometry_is_constrained_to_a_visible_work_area() {
        let area = tauri::PhysicalRect {
            position: PhysicalPosition::new(100, 80),
            size: PhysicalSize::new(1600, 900),
        };
        let restored = constrain_geometry(
            WindowGeometry {
                geometry_version: 1,
                x: 4000,
                y: -2000,
                width: 3000,
                height: 200,
            },
            &[&area],
            1.0,
        )
        .expect("constrain geometry");
        assert_eq!(restored.width, MAX_WIDTH);
        assert_eq!(restored.height, MIN_HEIGHT);
        assert_eq!(restored.x, 740);
        assert_eq!(restored.y, 80);
    }

    #[test]
    fn restored_geometry_caps_historical_large_dimensions() {
        let area = tauri::PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(2560, 1440),
        };
        let restored = constrain_geometry(
            WindowGeometry {
                geometry_version: 1,
                x: 100,
                y: 120,
                width: 1710,
                height: 1860,
            },
            &[&area],
            1.0,
        )
        .expect("constrain oversized geometry");
        assert_eq!(restored.width, MAX_WIDTH);
        assert_eq!(restored.height, MAX_HEIGHT);
        assert_eq!(restored.x, 100);
        assert_eq!(restored.y, 120);
    }
}
