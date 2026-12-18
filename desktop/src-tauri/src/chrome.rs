use objc2_app_kit::{NSWindow, NSWindowButton, NSWindowStyleMask};
use tauri::WebviewWindow;

// Align the native controls with the centerline of the webview's 52pt toolbar.
const LIGHT_CENTER: f64 = 26.0;
const LIGHT_SPACING: f64 = 23.0;

pub fn apply(window: &WebviewWindow) -> tauri::Result<()> {
    let window = window.clone();
    window.clone().run_on_main_thread(move || {
        let Ok(pointer) = window.ns_window() else {
            return;
        };
        // SAFETY: Tauri owns the NSWindow and AppKit is accessed on the UI thread.
        let native = unsafe { &*pointer.cast::<NSWindow>() };
        // Tauri creates a decorated overlay window. AppKit owns its corner
        // geometry and shadow; only the position of its buttons is customized.
        align(native);
        let _ = window.show();
        let _ = window.set_focus();
    })
}

pub fn realign(window: &WebviewWindow) -> tauri::Result<()> {
    let window = window.clone();
    window.clone().run_on_main_thread(move || {
        if let Ok(pointer) = window.ns_window() {
            // SAFETY: The native window is owned by Tauri; this runs on the UI thread.
            align(unsafe { &*pointer.cast::<NSWindow>() });
        }
    })
}

fn align(window: &NSWindow) {
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let Some(content) = window.contentView() else {
        return;
    };
    let bounds = content.bounds();
    let mut center = bounds.origin;
    center.x += LIGHT_CENTER;
    center.y += if content.isFlipped() {
        LIGHT_CENTER
    } else {
        bounds.size.height - LIGHT_CENTER
    };
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(control) = window.standardWindowButton(kind) {
            // SAFETY: The AppKit titlebar hierarchy is accessed on the UI thread.
            if let Some(parent) = unsafe { control.superview() } {
                let size = control.frame().size;
                // AppKit sets the frame origin, not its center. Convert from
                // webview points to the button parent's native coordinates.
                let mut origin = parent.convertPoint_fromView(center, Some(&content));
                origin.x -= size.width / 2.0;
                origin.y -= size.height / 2.0;
                control.setFrameOrigin(origin);
            }
        }
        center.x += LIGHT_SPACING;
    }
}
