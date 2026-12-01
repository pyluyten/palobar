use crate::compositor::{self, Action, Change, Workspace};
use crate::{
    calendar, clipboard, launcher, notifications, overview, quick_settings, tray, workspace_dialog,
};
use chrono::Local;
use gtk::gdk;
use gtk::prelude::*;
use gtk::{
    Application, ApplicationWindow, Box as GtkBox, Button, CenterBox, CssProvider,
    EventControllerKey, EventControllerScroll, GestureClick, Image, Label, Orientation,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::process::Command;
use std::time::Duration;

pub const APP_ID: &str = "io.Astal.Palobar.RustBar";
const PANEL_HEIGHT: i32 = 34;

fn workspace_button(name: &str, active: bool, focused: bool, urgent: bool) -> Button {
    let button = Button::new();
    button.add_css_class("workspace-pill");
    if active {
        button.add_css_class("active");
    }
    if focused {
        button.add_css_class("focused");
    }
    if urgent {
        button.add_css_class("urgent");
    }
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(name));

    let dot = GtkBox::new(Orientation::Horizontal, 0);
    dot.add_css_class("workspace-dot");
    button.set_child(Some(&dot));

    button
}

fn clear_workspace_widgets(box_: &GtkBox) {
    let mut child = box_.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        box_.remove(&widget);
    }
}

fn refresh_workspace_widgets(box_: &GtkBox, workspaces: &[Workspace]) {
    box_.remove_css_class("wayland-workspaces");
    clear_workspace_widgets(box_);
    for workspace in workspaces {
        let fallback = format!("Workspace {}", workspace.idx);
        let button = workspace_button(
            workspace.name.as_deref().unwrap_or(&fallback),
            workspace.is_active,
            workspace.is_focused,
            workspace.is_urgent,
        );
        let id = workspace.id;
        button.connect_clicked(move |_| compositor::dispatch(Action::FocusWorkspace(id)));
        box_.append(&button);
    }
}

fn format_date() -> String {
    let now = Local::now();
    format!(
        "{} {} {}  {}",
        now.format("%a"),
        now.format("%b"),
        now.format("%-d"),
        now.format("%H:%M")
    )
}

fn system_indicator_image(icon: &str) -> Image {
    let image = Image::from_icon_name(icon);
    image.set_pixel_size(15);
    image
}

fn network_icon() -> &'static str {
    let Ok(output) = Command::new("nmcli")
        .args(["-t", "-f", "TYPE,STATE", "device"])
        .output()
    else {
        return "network-offline-symbolic";
    };
    let devices = String::from_utf8_lossy(&output.stdout);
    let rows: Vec<_> = devices.lines().collect();
    if rows
        .iter()
        .any(|row| row.ends_with(":connected") && row.starts_with("ethernet:"))
    {
        return "network-wired-symbolic";
    }
    if rows
        .iter()
        .any(|row| row.ends_with(":connected") && row.starts_with("wifi:"))
    {
        let signal = Command::new("nmcli")
            .args(["-t", "-f", "IN-USE,SIGNAL", "device", "wifi"])
            .output()
            .ok()
            .map(|result| String::from_utf8_lossy(&result.stdout).to_string())
            .and_then(|text| {
                text.lines().find_map(|line| {
                    let (active, strength) = line.split_once(':')?;
                    (active == "*")
                        .then(|| strength.parse::<u8>().ok())
                        .flatten()
                })
            })
            .unwrap_or(0);
        return match signal {
            75..=100 => "network-wireless-signal-excellent-symbolic",
            50..=74 => "network-wireless-signal-good-symbolic",
            25..=49 => "network-wireless-signal-ok-symbolic",
            1..=24 => "network-wireless-signal-weak-symbolic",
            _ => "network-wireless-signal-none-symbolic",
        };
    }
    "network-offline-symbolic"
}

fn volume_icon() -> &'static str {
    let Ok(output) = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
    else {
        return "audio-volume-medium-symbolic";
    };
    quick_settings::volume_icon(&String::from_utf8_lossy(&output.stdout))
}

fn style_provider() -> CssProvider {
    let provider = CssProvider::new();
    provider.load_from_data(
        "window.panel-window { background: transparent; color: #f6f5f4; font-family: Cantarell, Inter, sans-serif; font-size: 13.5px; font-weight: 600; }\
         .panel { background-color: rgba(19, 19, 22, 0.92); min-height: 30px; padding: 2px 8px; border-bottom: 1px solid rgba(255,255,255,0.08); }\
         .panel-button { background: transparent; border: none; border-radius: 999px; padding: 2px 10px; color: #f6f5f4; }\
         .monitoring-button > button { background-color: #36363d; background-image: none; box-shadow: none; border: none; border-radius: 999px; padding: 2px 10px; color: #f6f5f4; }\
         .monitoring-button > button:hover { background-color: #484851; }\
         popover.monitoring-menu > contents, popover.monitoring-menu > arrow { background: #242429; color: #f6f5f4; border: 1px solid #494950; }\
         popover.monitoring-menu button { background: #131316f2; color: #f6f5f4; }\
         popover.monitoring-menu button:hover { background: #484851; }\
         .panel-button:hover { background-color: rgba(255,255,255,0.14); }\
         .panel-button.open { background-color: rgba(255,255,255,0.22); }\
         .panel-left, .panel-right { background: transparent; }\
         .workspaces { padding: 3px 8px; border-radius: 999px; }\
         .workspaces:hover { background-color: rgba(255,255,255,0.14); }\
         .workspace-pill { background: transparent; background-image: none; box-shadow: none; border: none; border-radius: 999px; padding: 3px 4px; min-width: 0; min-height: 0; }\
         .workspace-dot { min-width: 7px; min-height: 7px; border-radius: 999px; background-color: rgba(255,255,255,0.42); }\
         .workspace-pill:hover .workspace-dot { background-color: rgba(255,255,255,0.75); }\
         .workspace-pill.active .workspace-dot { background-color: rgba(255,255,255,0.65); }\
         .workspace-pill.focused .workspace-dot { min-width: 24px; min-height: 7px; background-color: #f6f5f4; }\
         .wayland-workspaces .active .workspace-dot { min-width: 24px; min-height: 7px; background-color: #f6f5f4; }\
         .workspace-pill.urgent .workspace-dot { background-color: #e01b24; }\
         .system-menu-button image, .clipboard-button image { -gtk-icon-size: 15px; }\
         .notif-badge { background-color: #3584e4; color: #ffffff; border-radius: 999px; padding: 0 6px; font-size: 11px; font-weight: 700; }",
    );
    provider
}

fn build_bar(
    app: &Application,
    monitor: &gdk::Monitor,
    index: u32,
    notifications: Option<&notifications::Service>,
    tray: Option<&tray::Tray>,
) -> crate::monitoring::View {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Palobar")
        .default_width(900)
        .default_height(PANEL_HEIGHT)
        .build();
    window.add_css_class("panel-window");
    window.init_layer_shell();
    window.set_namespace(Some(&format!("palobar-rust-panel-{index}")));
    window.set_monitor(Some(monitor));
    window.set_layer(Layer::Top);
    window.set_keyboard_mode(KeyboardMode::None);
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Left, true);
    window.set_anchor(Edge::Right, true);
    window.auto_exclusive_zone_enable();

    let left = GtkBox::new(Orientation::Horizontal, 8);
    left.add_css_class("panel-left");
    let workspace_box = GtkBox::new(Orientation::Horizontal, 2);
    workspace_box.add_css_class("workspaces");
    left.append(&workspace_box);
    let fallback = {
        let (window, workspace_box) = (window.downgrade(), workspace_box.downgrade());
        move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            let workspace_box = workspace_box.clone();
            compositor::observe(&window, move |state, change| {
                if matches!(
                    change,
                    Change::Initial | Change::Workspaces | Change::Disconnected
                ) {
                    if let Some(workspace_box) = workspace_box.upgrade() {
                        refresh_workspace_widgets(&workspace_box, &state.workspaces);
                    }
                }
            });
        }
    };
    let using_wayland = crate::wayland_workspaces::observe(
        &window,
        {
            let workspace_box = workspace_box.downgrade();
            move |workspaces| {
                let Some(workspace_box) = workspace_box.upgrade() else {
                    return;
                };
                workspace_box.add_css_class("wayland-workspaces");
                clear_workspace_widgets(&workspace_box);
                for (workspace, activation) in workspaces {
                    let button = workspace_button(
                        &workspace.name,
                        workspace.active,
                        false,
                        workspace.urgent,
                    );
                    button.set_sensitive(workspace.can_activate);
                    button.connect_clicked(move |_| activation.activate());
                    workspace_box.append(&button);
                }
            }
        },
        fallback.clone(),
    );
    if !using_wayland {
        fallback();
    }

    let right_click = GestureClick::new();
    right_click.set_button(gdk::BUTTON_SECONDARY);
    right_click.set_propagation_phase(gtk::PropagationPhase::Capture);
    right_click.connect_pressed({
        let app = app.downgrade();
        let monitor = monitor.clone();
        move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(app) = app.upgrade() {
                workspace_dialog::open(&app, &monitor);
            }
        }
    });
    workspace_box.add_controller(right_click);

    let scroll = EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    scroll.connect_scroll(|_, _, dy| {
        if dy == 0.0 {
            return gtk::glib::Propagation::Proceed;
        }
        compositor::dispatch(if dy < 0.0 {
            Action::PreviousWorkspace
        } else {
            Action::NextWorkspace
        });
        gtk::glib::Propagation::Stop
    });
    workspace_box.add_controller(scroll);

    let clock = Button::new();
    clock.add_css_class("panel-button");
    clock.add_css_class("clock-button");
    clock.set_tooltip_text(Some("Calendar and Notifications"));
    let clock_content = GtkBox::new(Orientation::Horizontal, 12);
    let badge = Label::new(None);
    badge.add_css_class("notif-badge");
    badge.set_visible(false);
    if let Some(notifications) = notifications {
        notifications.add_badge(&badge);
    }
    let date = Label::new(Some(&format_date()));
    clock_content.append(&badge);
    clock_content.append(&date);
    clock.set_child(Some(&clock_content));
    let weak_app = app.downgrade();
    let target_monitor = monitor.clone();
    clock.connect_clicked(move |button| {
        if let Some(app) = weak_app.upgrade() {
            calendar::toggle(&app, &target_monitor, Some(button));
        }
    });

    let right = GtkBox::new(Orientation::Horizontal, 4);
    right.add_css_class("panel-right");
    let clipboard = Button::builder()
        .tooltip_text("Clipboard History")
        .child(&system_indicator_image("edit-paste-symbolic"))
        .build();
    clipboard.add_css_class("panel-button");
    clipboard.add_css_class("clipboard-button");
    let system_menu = Button::new();
    system_menu.add_css_class("panel-button");
    system_menu.add_css_class("system-menu-button");
    system_menu.set_tooltip_text(Some("Quick Settings"));
    let indicators = GtkBox::new(Orientation::Horizontal, 8);
    let network = system_indicator_image(&network_icon());
    let volume = system_indicator_image(&volume_icon());
    let session = system_indicator_image("system-shutdown-symbolic");
    indicators.append(&network);
    indicators.append(&volume);
    indicators.append(&session);
    system_menu.set_child(Some(&indicators));
    let weak_app = app.downgrade();
    let target_monitor = monitor.clone();
    system_menu.connect_clicked(move |button| {
        if let Some(app) = weak_app.upgrade() {
            quick_settings::toggle(&app, &target_monitor, Some(button));
        }
    });
    let weak_app = app.downgrade();
    let target_monitor = monitor.clone();
    clipboard.connect_clicked(move |button| {
        if let Some(app) = weak_app.upgrade() {
            clipboard::toggle(&app, &target_monitor, Some(button));
        }
    });
    let view = crate::monitoring::View::new(&right);
    if let Some(tray) = tray {
        right.append(&tray.widget());
    }
    right.append(&clipboard);
    right.append(&system_menu);

    let center = CenterBox::new();
    center.add_css_class("panel");
    center.set_start_widget(Some(&left));
    center.set_center_widget(Some(&clock));
    center.set_end_widget(Some(&right));
    window.set_child(Some(&center));

    let outside_popup = GestureClick::builder()
        .button(0)
        .propagation_phase(gtk::PropagationPhase::Capture)
        .build();
    let weak_app = app.downgrade();
    let triggers = [
        (clock.downgrade(), calendar::CLASS),
        (system_menu.downgrade(), quick_settings::CLASS),
        (clipboard.downgrade(), clipboard::CLASS),
    ];
    outside_popup.connect_pressed(move |gesture, _, x, y| {
        let Some(app) = weak_app.upgrade() else {
            return;
        };
        let keep = if gesture.current_button() == gdk::BUTTON_PRIMARY {
            gesture
                .widget()
                .and_then(|window| window.pick(x, y, gtk::PickFlags::DEFAULT))
                .and_then(|target| {
                    triggers.iter().find_map(|(button, class)| {
                        let button = button.upgrade()?;
                        (target == button || target.is_ancestor(&button)).then_some(*class)
                    })
                })
        } else {
            None
        };
        crate::panel_popup::close_others(&app, keep);
    });
    window.add_controller(outside_popup);

    let date_copy = date.clone();
    gtk::glib::timeout_add_local(Duration::from_secs(10), move || {
        date_copy.set_text(&format_date());
        gtk::glib::ControlFlow::Continue
    });

    let network_copy = network.clone();
    let volume_copy = volume.clone();
    gtk::glib::timeout_add_local(Duration::from_secs(4), move || {
        network_copy.set_icon_name(Some(network_icon()));
        volume_copy.set_icon_name(Some(volume_icon()));
        gtk::glib::ControlFlow::Continue
    });

    let keys = EventControllerKey::new();
    let window_copy = window.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            window_copy.close();
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    window.add_controller(keys);
    window.present();
    view
}

pub fn run() -> gtk::glib::ExitCode {
    run_panel(false)
}

pub fn run_session() -> gtk::glib::ExitCode {
    run_panel(true)
}

fn run_panel(session: bool) -> gtk::glib::ExitCode {
    let app = Application::builder().application_id(APP_ID).build();
    quick_settings::register_panel_action(&app);
    calendar::register_panel_action(&app);
    clipboard::register_panel_action(&app);
    launcher::register_panel_action(&app);
    crate::dock::register_panel_action(&app);
    workspace_dialog::register_panel_action(&app);
    let close_popups = gtk::gio::SimpleAction::new("close-popups", None);
    let weak_app = app.downgrade();
    close_popups.connect_activate(move |_, _| {
        if let Some(app) = weak_app.upgrade() {
            crate::panel_popup::close_others(&app, None);
        }
    });
    app.add_action(&close_popups);
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let weak = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = weak.upgrade() {
            app.quit();
        }
    });
    app.add_action(&quit);
    let tray = std::rc::Rc::new(std::cell::OnceCell::new());
    app.connect_startup({
        let tray = tray.clone();
        move |app| {
            let service = tray::start(app)
                .map_err(|error| eprintln!("[tray] {error}"))
                .ok();
            let _ = tray.set(service);
        }
    });
    app.connect_activate(move |app| {
        if app
            .windows()
            .iter()
            .any(|window| window.has_css_class("panel-window"))
        {
            return;
        }
        let Some(display) = gdk::Display::default() else {
            eprintln!("[rust-bar] no GDK display available");
            app.quit();
            return;
        };
        quick_settings::install_style(&display);
        calendar::install_style(&display);
        clipboard::install_style(&display);
        clipboard::start_watcher(app);
        launcher::install_style(&display);
        workspace_dialog::install_style(&display);
        if compositor::active().is_ok_and(|backend| backend.supports_overview()) {
            overview::install(app, &display);
        }
        let provider = style_provider();
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let notifications = match notifications::start(app, &display) {
            Ok(service) => Some(service),
            Err(error) => {
                eprintln!("[notifications] {error}");
                None
            }
        };
        crate::panel_popup::register_state(app, notifications.as_ref());
        if session {
            crate::session_services::start(app);
        }
        let tray = tray.get().and_then(Option::as_ref);
        let monitors = display.monitors();
        let mut monitoring_views = Vec::new();
        for index in 0..monitors.n_items() {
            let Some(monitor) = monitors.item(index).and_downcast::<gdk::Monitor>() else {
                continue;
            };
            monitoring_views.push(build_bar(
                app,
                &monitor,
                index,
                notifications.as_deref(),
                tray,
            ));
        }
        crate::monitoring::start(monitoring_views);
    });
    if session {
        if let Err(error) = app.register(gtk::gio::Cancellable::NONE) {
            eprintln!("[palobar] Could not register the session: {error}");
            return gtk::glib::ExitCode::FAILURE;
        }
        if app.is_remote() {
            eprintln!("[palobar] A Rust panel is already running. Stop it with palobar quit.");
            app.run_with_args::<&str>(&[]);
            return gtk::glib::ExitCode::FAILURE;
        }
    }
    let signals = [libc::SIGTERM, libc::SIGINT].map(|signal| {
        let weak = app.downgrade();
        gtk::glib::unix_signal_add_local(signal, move || {
            if let Some(app) = weak.upgrade() {
                app.quit();
            }
            gtk::glib::ControlFlow::Continue
        })
    });
    let status = app.run_with_args::<&str>(&[]);
    for signal in signals {
        signal.remove();
    }
    status
}
