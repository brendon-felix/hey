use objc2_app_kit::{
    NSColor, NSWindow, NSWindowButton, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_quartz_core::kCACornerCurveContinuous;
use tauri::WebviewWindow;

// Match Writeback/Subthread: the close button shares the center of the
// sidebar's 8pt inset + 19pt top-left corner, and its toggle centers at y=27.
const WINDOW_RADIUS: f64 = 29.0;
const LIGHT_CENTER: f64 = 27.0;
const LIGHT_SPACING: f64 = 20.0;

pub fn apply(window: &WebviewWindow) -> tauri::Result<()> {
    let window = window.clone();
    window.clone().run_on_main_thread(move || {
        let Ok(pointer) = window.ns_window() else {
            return;
        };
        // SAFETY: Tauri owns the NSWindow and AppKit is accessed on the UI thread.
        let native = unsafe { &*pointer.cast::<NSWindow>() };
        let desired = native.styleMask()
            | NSWindowStyleMask::FullSizeContentView
            | NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        if desired != native.styleMask() {
            native.setStyleMask(desired);
        }
        native.setTitlebarAppearsTransparent(true);
        native.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        native.setOpaque(false);
        native.setBackgroundColor(Some(&NSColor::clearColor()));
        native.setHasShadow(true);
        if let Some(content) = native.contentView() {
            content.setWantsLayer(true);
            if let Some(layer) = content.layer() {
                layer.setCornerRadius(WINDOW_RADIUS);
                // SAFETY: The curve name is an immutable QuartzCore constant.
                layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
                layer.setMasksToBounds(true);
            }
        }
        align(native);
        native.invalidateShadow();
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
                let mut origin = parent.convertPoint_fromView(center, Some(&content));
                origin.x -= size.width / 2.0;
                origin.y -= size.height / 2.0;
                control.setFrameOrigin(origin);
            }
        }
        center.x += LIGHT_SPACING;
    }
}
