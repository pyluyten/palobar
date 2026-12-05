mod animation;
mod background;
mod bar;
mod calendar;
mod clipboard;
mod compositor;
mod config;
mod dock;
mod history;
mod input_region;
mod launcher;
mod lockscreen;
mod monitoring;
mod notifications;
mod overview;
mod panel_popup;
mod polkit_agent;
mod preferences;
mod quick_settings;
mod run_command;
mod screenshot;
mod session_services;
mod style;
mod tray;
mod wayland_workspaces;
mod workspace_dialog;
mod workspace_preview;

use gtk::glib::ExitCode;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::process::Command;

const HELP: &str = "Usage: palobar <command>

Commands
  run-command            Open the command launcher
  run-panel              Open the panel
  run-session            Start the panel and desktop services
  toggle-dock            Toggle the standalone dock
  toggle-launcher        Toggle the applications launcher
  toggle-quick-settings  Toggle Quick Settings
  toggle-calendar        Toggle Calendar and Notifications
  toggle-clipboard       Toggle Clipboard History
  display-workspaces [MONITOR]  Open the workspace dialog
  prefs                  Open Palobar Settings
  lock                   Lock the Wayland session
  request-lock           Request locking and return immediately
  screenshot             Capture a region to a PNG and the clipboard
  output-power off|on    Turn the session displays off or on
  close-popup            Close the active panel popup
  get-active-popup       Print the active panel popup
  get-unread-count       Print the unread notification count
  get-bar-state          Print panel state as JSON
  get-compositor         Print the detected compositor
  window-prev            Focus the previous window across workspaces
  window-next            Focus the next window across workspaces
  quit                   Stop the Rust session or panel
  version                Print the Palobar version";

fn main() -> ExitCode {
    // Use the bundled loader registry, which includes WebP.
    if let Some(loaders) = option_env!("GDK_PIXBUF_MODULE_FILE") {
        std::env::set_var("GDK_PIXBUF_MODULE_FILE", loaders);
    }

    let mut args = std::env::args_os().skip(1);
    let command = args.next().map(|command| {
        if command == "launcher" {
            "toggle-launcher".into()
        } else {
            command
        }
    });
    let mut args: Vec<_> = args.collect();
    let mode = command.as_deref().and_then(std::ffi::OsStr::to_str);
    if matches!(mode, Some("toggle-launcher" | "close-launcher")) && args.is_empty()
        || mode == Some("open-launcher")
            && (1..=2).contains(&args.len())
            && args[0]
                .to_str()
                .is_some_and(|index| index.parse::<u32>().is_ok())
    {
        if mode == Some("open-launcher") && args.len() == 2 {
            let mut query = std::ffi::OsString::from("query=");
            query.push(&args[1]);
            args[1] = query;
        }
        args.insert(0, command.expect("launcher command"));
        return launcher::run(&args);
    }
    if mode == Some(preferences::PREVIEW_COMMAND) {
        return preferences::run_preview(&args);
    }
    if mode == Some(workspace_dialog::ACTION) {
        return workspace_dialog::run(&args);
    }
    if mode == Some("output-power") {
        let enabled = match args.as_slice() {
            [value] if value == "on" => true,
            [value] if value == "off" => false,
            _ => {
                eprintln!("Usage: palobar output-power off|on");
                return ExitCode::FAILURE;
            }
        };
        return match compositor::execute(compositor::Action::SetOutputPower(enabled)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("[palobar] Could not set display power: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if !args.is_empty() {
        eprintln!("{HELP}");
        return ExitCode::FAILURE;
    }

    match command
        .as_deref()
        .map(|arg| arg.to_str().unwrap_or_default())
    {
        Some("window-prev" | "window-next") => {
            match compositor::cycle_windows(mode == Some("window-next")) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("[palobar] Could not cycle windows: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("screenshot") => screenshot::run(),
        Some("run-command") => run_command::run(),
        Some("run-panel") => bar::run(),
        Some("run-session") => start_session(),
        Some("__run-session") => bar::run_session(),
        Some("quit") => panel_popup::control_action("quit"),
        Some("close-popup" | "close-popups") => panel_popup::control_action("close-popups"),
        Some("get-active-popup" | "get-unread-count" | "get-bar-state") => {
            panel_popup::print_state(mode.unwrap_or_default())
        }
        Some("toggle-dock") => dock::run(),
        Some(quick_settings::ACTION) => toggle_popup(
            quick_settings::ACTION,
            "io.Astal.Palobar.RustQuickSettings",
            style::install_panel,
            quick_settings::toggle_first_monitor,
        ),
        Some(calendar::ACTION) => toggle_popup(
            calendar::ACTION,
            "io.Astal.Palobar.RustCalendar",
            style::install_panel,
            calendar::toggle_first_monitor,
        ),
        Some(clipboard::ACTION) => toggle_popup(
            clipboard::ACTION,
            "io.Astal.Palobar.RustClipboard",
            style::install_panel,
            clipboard::toggle_first_monitor,
        ),
        Some("prefs") => preferences::run(),
        Some("lock") => lockscreen::run(),
        Some("request-lock") => lockscreen::request_lock(),
        Some("get-compositor") => match compositor::detected_kind() {
            Some(kind) => {
                println!("{}", kind.name().to_ascii_lowercase());
                ExitCode::SUCCESS
            }
            None => {
                println!("unknown");
                ExitCode::FAILURE
            }
        },
        Some("version") => {
            println!("{}", include_str!("../VERSION").trim());
            ExitCode::SUCCESS
        }
        None | Some("--help" | "-h") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{HELP}");
            ExitCode::FAILURE
        }
    }
}

fn start_session() -> ExitCode {
    let environment_file = glib::home_dir().join(".config/environment.d/envvars.conf");
    if !environment_file.is_file() {
        return bar::run_session();
    }
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("[palobar] Could not locate the session executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let error = Command::new("/bin/sh")
        .arg("-c")
        .arg("set -a; . \"$1\" || exit $?; set +a; shift; exec \"$@\"")
        .arg("palobar-session")
        .arg(environment_file)
        .arg(executable)
        .arg("__run-session")
        .exec();
    eprintln!("[palobar] Could not load the session environment: {error}");
    ExitCode::FAILURE
}

fn toggle_popup(
    action: &str,
    application_id: &str,
    install_style: fn(&gdk::Display),
    toggle: fn(&gtk::Application),
) -> glib::ExitCode {
    let panel_id = bar::APP_ID;
    if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        let path = format!("/{}", panel_id.replace('.', "/"));
        let parameters = (
            action,
            Vec::<glib::Variant>::new(),
            HashMap::<String, glib::Variant>::new(),
        );
        if bus
            .call_sync(
                Some(panel_id),
                &path,
                "org.gtk.Actions",
                "Activate",
                Some(&parameters.to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                1000,
                gio::Cancellable::NONE,
            )
            .is_ok()
        {
            return glib::ExitCode::SUCCESS;
        }
    }
    let app = gtk::Application::builder()
        .application_id(application_id)
        .build();
    app.connect_startup(move |_| {
        if let Some(display) = gdk::Display::default() {
            install_style(&display);
        }
    });
    app.connect_activate(toggle);
    app.run_with_args::<&str>(&[])
}
