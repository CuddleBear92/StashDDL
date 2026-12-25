//! Persist only the main window's normal geometry, outside the library DB.
use std::{path::{Path, PathBuf}, sync::{Arc, mpsc}, time::Duration};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalRect, PhysicalSize, WebviewWindow, WindowEvent};

use crate::core::Rt;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct Bounds {
    x: i32, y: i32,
    width: u32, height: u32,
    maximized: bool,
}

impl Bounds {
    fn valid(self) -> bool {
        (100..=32_768).contains(&self.width) && (100..=32_768).contains(&self.height)
    }
}

/// Physical coordinates are signed: monitors left of the primary display are
/// valid. Use i64 so malformed saved positions cannot overflow the bounds.
fn intersection(b: Bounds, area: &PhysicalRect<i32, u32>) -> i64 {
    let left = i64::from(area.position.x);
    let top = i64::from(area.position.y);
    let w = (i64::from(b.x) + i64::from(b.width)).min(left + i64::from(area.size.width)) - i64::from(b.x).max(left);
    let h = (i64::from(b.y) + i64::from(b.height)).min(top + i64::from(area.size.height)) - i64::from(b.y).max(top);
    w.max(0) * h.max(0)
}

fn fit(mut b: Bounds, area: &PhysicalRect<i32, u32>, frame: PhysicalSize<u32>, center: bool) -> Bounds {
    b.width = b.width.min(area.size.width.saturating_sub(frame.width).max(1));
    b.height = b.height.min(area.size.height.saturating_sub(frame.height).max(1));
    let left = i64::from(area.position.x);
    let top = i64::from(area.position.y);
    let dx = i64::from(area.size.width.saturating_sub(b.width.saturating_add(frame.width)));
    let dy = i64::from(area.size.height.saturating_sub(b.height.saturating_add(frame.height)));
    b.x = (if center { left + dx / 2 } else { i64::from(b.x).clamp(left, left + dx) }).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    b.y = (if center { top + dy / 2 } else { i64::from(b.y).clamp(top, top + dy) }).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    b
}

fn read_normal(window: &WebviewWindow<Rt>) -> Option<Bounds> {
    let p = window.outer_position().ok()?;
    let s = window.inner_size().ok()?;
    let b = Bounds { x:p.x, y:p.y, width:s.width, height:s.height, maximized:false };
    b.valid().then_some(b)
}

fn restore(window: &WebviewWindow<Rt>, saved: Bounds) {
    let Ok(monitors) = window.available_monitors() else { return; };
    let best = monitors.iter().max_by_key(|m| intersection(saved, m.work_area()));
    let on_screen = best.is_some_and(|m| intersection(saved, m.work_area()) > 0);
    let primary = window.primary_monitor().ok().flatten();
    let Some(monitor) = (if on_screen { best } else { primary.as_ref().or(best) }) else { return; };
    let area = monitor.work_area();
    let frame = window.outer_size().ok().zip(window.inner_size().ok())
        .map(|(o,i)| PhysicalSize::new(o.width.saturating_sub(i.width),o.height.saturating_sub(i.height)))
        .unwrap_or_else(|| PhysicalSize::new(0,0));
    let b = fit(saved, area, frame, !on_screen);
    let _ = window.set_position(PhysicalPosition::new(b.x,b.y));
    let _ = window.set_size(PhysicalSize::new(b.width,b.height));
    if b.maximized { let _ = window.maximize(); }
}

struct Placement {
    path: PathBuf,
    // Latest normal bounds (+ maximize flag), last successfully written.
    bounds: parking_lot::Mutex<(Option<Bounds>, Option<Bounds>)>,
}

impl Placement {
    fn record(&self, window: &WebviewWindow<Rt>) {
        if window.is_minimized().unwrap_or(true) || window.is_fullscreen().unwrap_or(false) { return; }
        let mut bounds = self.bounds.lock();
        if window.is_maximized().unwrap_or(false) {
            if let Some(b) = &mut bounds.0 { b.maximized = true; }
        } else if let Some(b) = read_normal(window) {
            bounds.0 = Some(b);
        }
    }

    fn flush(&self) {
        let mut bounds = self.bounds.lock();
        if bounds.0 == bounds.1 { return; }
        let Some(b) = bounds.0 else { return; };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let dir = self.path.parent().ok_or("window state has no directory")?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(file.as_file_mut(), &b)?;
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            Ok(())
        })();
        match result {
            Ok(()) => bounds.1 = Some(b),
            Err(e) => log::debug!("could not save window placement: {e}"),
        }
    }
}

pub(crate) fn attach(app: &AppHandle<Rt>, window: &WebviewWindow<Rt>, data: &Path) {
    let path = data.join("window-placement.json");
    let saved = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Bounds>(&bytes).ok()).filter(|b| b.valid());
    let initial = saved.or_else(|| read_normal(window));
    let state = Arc::new(Placement { path, bounds: parking_lot::Mutex::new((initial, saved)) });
    if let Some(b) = saved { restore(window, b); }
    app.manage(state.clone());

    // Coalesce drag/resize events. Window movement must never query SQLite or
    // block the UI on a file write. Persist the latest state on normal exit too.
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let writer = state.clone();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            std::thread::sleep(Duration::from_millis(250));
            while rx.try_recv().is_ok() {}
            writer.flush();
        }
    });
    let window_copy = window.clone();
    window.on_window_event(move |event| {
        match event {
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Focused(_) => {
                state.record(&window_copy);
                let _ = tx.try_send(());
            }
            WindowEvent::CloseRequested { .. } => {
                state.record(&window_copy);
                state.flush();
            }
            _ => {}
        }
    });
}

pub(crate) fn flush(app: &AppHandle<Rt>) {
    if let Some(state) = app.try_state::<Arc<Placement>>() { state.flush(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: u32, h: u32) -> PhysicalRect<i32, u32> {
        PhysicalRect { position:PhysicalPosition::new(x,y), size:PhysicalSize::new(w,h) }
    }

    #[test]
    fn placement_preserves_negative_monitor_and_recovers_removed_monitor() {
        let b = Bounds { x:-1500, y:100, width:1100, height:700, maximized:false };
        let left = area(-1920,0,1920,1040);
        assert!(intersection(b,&left)>0);
        assert_eq!(fit(b,&left,PhysicalSize::new(16,40),false),b);
        let primary = area(0,0,1280,760);
        assert_eq!(intersection(b,&primary),0);
        let restored = fit(b,&primary,PhysicalSize::new(16,40),true);
        assert!(restored.x>=0 && restored.y>=0);
        assert!(restored.x as u32 + restored.width + 16 <= 1280);
        assert!(restored.y as u32 + restored.height + 40 <= 760);
        let huge = Bounds { width:20_000,height:20_000,maximized:true,..b };
        let clamped = fit(huge,&primary,PhysicalSize::new(16,40),false);
        assert_eq!((clamped.width,clamped.height),(1264,720));
        assert!(clamped.maximized);
        assert!(!Bounds { width:0,..b }.valid());
    }
}
