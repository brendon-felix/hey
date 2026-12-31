use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use crate::{Reply, error};

const ACTION_EVENT: &str = "hey-desktop-action";

#[derive(Default)]
pub(crate) struct ShortcutListener(AtomicBool);

#[tauri::command]
pub(crate) fn desktop_shortcuts_ready(window: WebviewWindow, state: State<'_, ShortcutListener>) {
    if window.label() == "main" {
        state.0.store(true, Ordering::Release);
    }
}

/// Enables or disables the Conversation menu's actions, by their IDs, as the workspace changes.
#[tauri::command]
pub(crate) fn desktop_menu_state(
    window: WebviewWindow,
    enabled: HashMap<String, bool>,
) -> Reply<()> {
    if window.label() != "main" {
        return Err("Not the Hey workspace window.".into());
    }
    #[cfg(target_os = "macos")]
    if let Some(menu) = window.app_handle().menu()
        && let Some(conversation) = menu.get(CONVERSATION_MENU)
        && let Some(conversation) = conversation.as_submenu()
    {
        for (id, enabled) in enabled {
            if let Some(item) = conversation.get(&format!("{MENU_PREFIX}{id}"))
                && let Some(item) = item.as_menuitem()
            {
                item.set_enabled(enabled).map_err(error)?;
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = enabled;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum WindowAction {
    Close,
    Quit,
    Minimize,
    Fullscreen,
    Show,
}

#[tauri::command]
pub(crate) fn desktop_window_action(window: WebviewWindow, action: WindowAction) -> Reply<()> {
    if window.label() != "main" {
        return Err("Not the Hey workspace window.".into());
    }
    match action {
        WindowAction::Close => {
            // On macOS keep the single workspace around (including drafts) for Dock reopen.
            if cfg!(target_os = "macos") {
                window.hide().map_err(error)
            } else {
                window.app_handle().exit(0);
                Ok(())
            }
        }
        WindowAction::Quit => {
            window.app_handle().exit(0);
            Ok(())
        }
        WindowAction::Minimize => window.minimize().map_err(error),
        WindowAction::Fullscreen => window
            .is_fullscreen()
            .and_then(|fullscreen| window.set_fullscreen(!fullscreen))
            .map_err(error),
        WindowAction::Show => show(&window).map_err(error),
    }
}

fn show(window: &WebviewWindow) -> tauri::Result<()> {
    if window.is_minimized()? {
        window.unminimize()?;
    }
    window.show()?;
    window.set_focus()
}

pub(crate) fn request(app: &AppHandle, action: &str) -> bool {
    app.state::<ShortcutListener>().0.load(Ordering::Acquire)
        && app.get_webview_window("main").is_some()
        && app.emit_to("main", ACTION_EVENT, action).is_ok()
}

#[cfg(target_os = "macos")]
const MENU_PREFIX: &str = "hey-action-";
#[cfg(target_os = "macos")]
const CONVERSATION_MENU: &str = "hey-conversation";

#[cfg(target_os = "macos")]
pub(crate) fn menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{
        AboutMetadataBuilder, HELP_SUBMENU_ID, MenuBuilder, MenuItem, SubmenuBuilder,
        WINDOW_SUBMENU_ID,
    };

    let action = |id, title, accelerator: Option<&str>| {
        MenuItem::with_id(app, format!("{MENU_PREFIX}{id}"), title, true, accelerator)
    };
    let about = AboutMetadataBuilder::new()
        .name(Some("Hey"))
        .version(Some(app.package_info().version.to_string()))
        .build();
    let application = SubmenuBuilder::new(app, "Hey")
        .about(Some(about))
        .separator()
        .item(&action("settings", "Settings…", Some("Cmd+Comma"))?)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        // Predefined Quit can bypass Tauri's exit callback on macOS.
        .item(&action("quit", "Quit Hey", Some("Cmd+Q"))?)
        .build()?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&action("new", "New Conversation", Some("Cmd+N"))?)
        .item(&action("open", "Open Conversation…", Some("Cmd+O"))?)
        .separator()
        .item(&action("close", "Close Window", Some("Cmd+W"))?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let view = SubmenuBuilder::new(app, "View")
        .item(&action("sidebar", "Toggle Sidebar", Some("Cmd+B"))?)
        .item(&action(
            "commands",
            "Command Palette…",
            Some("Cmd+Shift+K"),
        )?)
        .item(&action("refresh", "Refresh Conversations", Some("Cmd+R"))?)
        .separator()
        .fullscreen()
        .build()?;
    // Disabled until the window reports what applies; see `desktop_menu_state`. Voice Control
    // commands can name these titles, so keep them stable.
    let contextual = |id, title| {
        MenuItem::with_id(
            app,
            format!("{MENU_PREFIX}{id}"),
            title,
            false,
            None::<&str>,
        )
    };
    let conversation = SubmenuBuilder::with_id(app, CONVERSATION_MENU, "Conversation")
        .item(&contextual("send", "Send Message")?)
        .item(&contextual("stop", "Stop Response")?)
        .separator()
        .item(&contextual("plan", "Toggle Plan Mode")?)
        .item(&contextual("tasks", "Show Tasks")?)
        .separator()
        .item(&contextual("insert-mode", "Insert Mode")?)
        .item(&contextual("normal-mode", "Normal Mode")?)
        .build()?;
    let history = SubmenuBuilder::new(app, "History")
        .item(&action("back", "Back", Some("Cmd+BracketLeft"))?)
        .item(&action("forward", "Forward", Some("Cmd+BracketRight"))?)
        .build()?;
    let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "Window")
        .minimize()
        .maximize_with_text("Zoom")
        .separator()
        .item(&action("show", "Show Hey", None)?)
        .build()?;
    let help = SubmenuBuilder::with_id(app, HELP_SUBMENU_ID, "Help")
        .item(&action(
            "help",
            "Keyboard Shortcuts",
            Some("Cmd+Shift+Slash"),
        )?)
        .build()?;
    MenuBuilder::new(app)
        .items(&[
            &application,
            &file,
            &edit,
            &view,
            &conversation,
            &history,
            &window,
            &help,
        ])
        .build()
}

#[cfg(target_os = "macos")]
pub(crate) fn menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let Some(action) = event.id().as_ref().strip_prefix(MENU_PREFIX) else {
        return;
    };
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    match action {
        "close" => {
            let _ = window.hide();
        }
        "quit" => {
            if !request(app, action) {
                app.exit(0);
            }
        }
        "show" => {
            let _ = show(&window);
        }
        _ => {
            let _ = show(&window);
            request(app, action);
        }
    }
}

pub(crate) fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() == "main"
        && let tauri::WindowEvent::CloseRequested { api, .. } = event
    {
        let handled = if cfg!(target_os = "macos") {
            window.hide().is_ok()
        } else {
            request(window.app_handle(), "close")
        };
        if handled {
            api.prevent_close();
        }
    }
}

pub(crate) fn on_run_event(app: &AppHandle, event: tauri::RunEvent) {
    match event {
        // Programmatic exit after confirmation carries an explicit code and bypasses this guard.
        tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } if request(app, "quit") => api.prevent_exit(),
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => {
            if let Some(window) = app.get_webview_window("main") {
                let _ = show(&window);
            }
        }
        _ => {}
    }
}
