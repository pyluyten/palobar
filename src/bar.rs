use crate::compositor::{self, Action, Change, Workspace};
use crate::{
    calendar, clipboard, launcher, notifications, overview, quick_settings, tray, workspace_dialog,
};
use chrono::Local;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk::{
    Application, ApplicationWindow, Box as GtkBox, Button, CenterBox, EventControllerKey,
    EventControllerScroll, GestureClick, Image, Label, Orientation,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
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

async fn indicator_command(args: &[&str]) -> Option<String> {
    glib::future_with_timeout(Duration::from_secs(2), quick_settings::command(args))
        .await
        .ok()?
        .ok()
}

async fn network_icon() -> &'static str {
    let Some(devices) = indicator_command(&["nmcli", "-t", "-f", "TYPE,STATE", "device"]).await
    else {
        return "network-offline-symbolic";
    };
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
        let signal = indicator_command(&["nmcli", "-t", "-f", "IN-USE,SIGNAL", "device", "wifi"])
            .await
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

async fn volume_icon() -> &'static str {
    let Some(output) = indicator_command(&["wpctl", "get-volume", "@DEFAULT_AUDIO_SINK@"]).await
    else {
        return "audio-volume-medium-symbolic";
    };
    quick_settings::volume_icon(&output)
}

type SystemIndicators = (glib::WeakRef<Image>, glib::WeakRef<Image>);

fn refresh_system_indicators(indicators: Vec<SystemIndicators>) -> glib::JoinHandle<()> {
    glib::spawn_future_local(async move {
        loop {
            let volume_icon = volume_icon().await;
            for (_, volume) in &indicators {
                if let Some(volume) = volume.upgrade() {
                    volume.set_icon_name(Some(volume_icon));
                }
            }
            let network_icon = network_icon().await;
            for (network, _) in &indicators {
                if let Some(network) = network.upgrade() {
                    network.set_icon_name(Some(network_icon));
                }
            }
            glib::timeout_future(Duration::from_secs(4)).await;
        }
    })
}

async fn active_keyboard_layout() -> Option<(&'static str, String)> {
    if let Some(engine) = indicator_command(&["ibus", "engine"]).await {
        let engine = engine.trim();
        if !engine.is_empty() && engine != "(null)" {
            return Some(("IBus", engine.to_owned()));
        }
    }

    if let Ok(Ok(bus)) = glib::future_with_timeout(
        Duration::from_secs(2),
        gtk::gio::bus_get_future(gtk::gio::BusType::Session),
    )
    .await
    {
        for (name, path, interface, method) in [
            (
                "org.fcitx.Fcitx5",
                "/controller",
                "org.fcitx.Fcitx.Controller1",
                "CurrentInputMethod",
            ),
            (
                "org.fcitx.Fcitx",
                "/inputmethod",
                "org.fcitx.Fcitx.InputMethod",
                "GetCurrentIM",
            ),
        ] {
            let reply = bus
                .call_future(
                    Some(name),
                    path,
                    interface,
                    method,
                    None,
                    Some(glib::VariantTy::new("(s)").unwrap()),
                    gtk::gio::DBusCallFlags::NO_AUTO_START,
                    1000,
                )
                .await;
            if let Some((engine,)) = reply.ok().and_then(|reply| reply.get::<(String,)>()) {
                if !engine.trim().is_empty() {
                    return Some(("Fcitx", engine));
                }
            }
        }
    }

    let layouts = compositor::query(|backend| backend.keyboard_layouts())
        .await
        .ok()?;
    layouts
        .names
        .get(layouts.current_idx)
        .cloned()
        .map(|name| ("Compositor", name))
}

fn keyboard_layout_applet(window: &ApplicationWindow) -> Label {
    let label = Label::new(Some("—"));
    label.add_css_class("panel-button");
    label.add_css_class("keyboard-layout");
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(12);
    label.set_tooltip_text(Some("Checking keyboard layout…"));
    let weak = label.downgrade();
    let task = glib::spawn_future_local(async move {
        loop {
            let layout = active_keyboard_layout().await;
            let Some(label) = weak.upgrade() else { break };
            if let Some((provider, name)) = layout {
                let short = name
                    .strip_prefix("keyboard-")
                    .or_else(|| name.strip_prefix("fcitx-keyboard-"))
                    .or_else(|| {
                        name.strip_prefix("xkb:")
                            .and_then(|rest| rest.split(':').next())
                    })
                    .unwrap_or(&name);
                label.set_text(short);
                label.set_tooltip_text(Some(&format!("Keyboard layout · {provider} · {name}")));
            } else {
                label.set_text("—");
                label.set_tooltip_text(Some("Keyboard layout unavailable"));
            }
            drop(label);
            glib::timeout_future(Duration::from_secs(2)).await;
        }
    });
    window.connect_unrealize(move |_| task.abort());
    label
}

pub(crate) const HOT_CORNER_SIZE: i32 = 12;
const HOT_CORNER_CLASS: &str = "palobar-hot-corner";
pub(crate) const HOT_CORNER_KEY: &str = "launcherHotCorner";

fn install_hot_corner(app: &Application, monitor: &gdk::Monitor) {
    const SIZE: i32 = HOT_CORNER_SIZE;
    let target = gtk::DrawingArea::builder()
        .content_width(SIZE)
        .content_height(SIZE)
        .build();
    // Commit a buffer even though the hot corner is visually unobtrusive.
    target.set_draw_func(|_, context, _, _| {
        context.set_source_rgba(0.0, 0.0, 0.0, 0.01);
        let _ = context.paint();
    });
    let window = ApplicationWindow::builder()
        .application(app)
        .decorated(false)
        .child(&target)
        .default_width(SIZE)
        .default_height(SIZE)
        .build();
    window.add_css_class(HOT_CORNER_CLASS);
    window.init_layer_shell();
    window.set_namespace(Some(HOT_CORNER_CLASS));
    window.set_monitor(Some(monitor));
    window.set_layer(Layer::Overlay);
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Left, true);
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::None);
    window.connect_realize(|window| {
        if let Some(surface) = window.surface() {
            surface.set_input_region(&gtk::cairo::Region::create_rectangle(
                &gtk::cairo::RectangleInt::new(0, 0, SIZE, SIZE),
            ));
        }
    });
    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    let app = app.downgrade();
    let monitor = monitor.clone();
    motion.connect_enter(move |_, _, _| {
        if let Some(app) = app.upgrade() {
            launcher::open_from_hot_corner(&app, &monitor);
        }
    });
    window.add_controller(motion);
    window.present();
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PanelSettings {
    visible: bool,
    hot_corner: bool,
    applets: [bool; PANEL_APPLETS.len()],
}

pub(crate) const PANEL_APPLETS: [(&str, &str); 6] = [
    ("workspaces", "Workspaces"),
    ("calendar", "Calendar"),
    ("systemTray", "System Tray"),
    ("keyboardLayout", "Keyboard Layout"),
    ("clipboard", "Clipboard History"),
    ("quickSettings", "Quick Settings"),
];

impl PanelSettings {
    fn read(file: &gtk::gio::File) -> Option<Self> {
        let (config, _) = crate::config::read_config(file).ok()?;
        let panel = &config["panel"];
        Some(Self {
            visible: panel["visible"].as_bool().unwrap_or(true),
            hot_corner: panel[HOT_CORNER_KEY].as_bool().unwrap_or(false),
            applets: PANEL_APPLETS.map(|(key, _)| panel[key].as_bool().unwrap_or(true)),
        })
    }
}

fn build_bar(
    app: &Application,
    monitor: &gdk::Monitor,
    index: u32,
    notifications: Option<&notifications::Service>,
    tray: Option<&tray::Tray>,
    settings: PanelSettings,
) -> (crate::monitoring::View, Option<SystemIndicators>) {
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

    let [workspaces, calendar, system_tray, keyboard_layout, clipboard_history, quick] =
        settings.applets;
    let left = GtkBox::new(Orientation::Horizontal, 8);
    left.add_css_class("panel-left");
    if workspaces {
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
    }
    let clock = calendar.then(|| {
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
        let timer = gtk::glib::timeout_add_local(Duration::from_secs(10), {
            let date = date.clone();
            move || {
                date.set_text(&format_date());
                gtk::glib::ControlFlow::Continue
            }
        });
        let timer = std::cell::Cell::new(Some(timer));
        window.connect_unrealize(move |_| {
            if let Some(timer) = timer.take() {
                timer.remove();
            }
        });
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

        clock
    });
    let right = GtkBox::new(Orientation::Horizontal, 4);
    right.add_css_class("panel-right");
    if system_tray {
        if let Some(tray) = tray {
            right.append(&tray.widget());
        }
    }
    if keyboard_layout {
        right.append(&keyboard_layout_applet(&window));
    }
    let clipboard = clipboard_history.then(|| {
        let clipboard = Button::builder()
            .tooltip_text("Clipboard History")
            .child(&system_indicator_image("edit-paste-symbolic"))
            .build();
        clipboard.add_css_class("panel-button");
        clipboard.add_css_class("clipboard-button");
        let weak_app = app.downgrade();
        let target_monitor = monitor.clone();
        clipboard.connect_clicked(move |button| {
            if let Some(app) = weak_app.upgrade() {
                clipboard::toggle(&app, &target_monitor, Some(button));
            }
        });
        right.append(&clipboard);
        clipboard
    });
    let mut system_indicators = None;
    let system_menu = quick.then(|| {
        let system_menu = Button::new();
        system_menu.add_css_class("panel-button");
        system_menu.add_css_class("system-menu-button");
        system_menu.set_tooltip_text(Some("Quick Settings"));
        let indicators = GtkBox::new(Orientation::Horizontal, 8);
        let network = system_indicator_image("network-offline-symbolic");
        let volume = system_indicator_image("audio-volume-medium-symbolic");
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
        system_indicators = Some((network.downgrade(), volume.downgrade()));
        right.append(&system_menu);
        system_menu
    });
    let view = crate::monitoring::View::new(&right);
    let center = CenterBox::new();
    center.add_css_class("panel");
    center.set_start_widget(Some(&left));
    center.set_center_widget(clock.as_ref());
    center.set_end_widget(Some(&right));
    window.set_child(Some(&center));

    let outside_popup = GestureClick::builder()
        .button(0)
        .propagation_phase(gtk::PropagationPhase::Capture)
        .build();
    let weak_app = app.downgrade();
    let triggers = [
        (clock.as_ref().map(Button::downgrade), calendar::CLASS),
        (
            system_menu.as_ref().map(Button::downgrade),
            quick_settings::CLASS,
        ),
        (clipboard.as_ref().map(Button::downgrade), clipboard::CLASS),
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
                        let button = button.as_ref()?.upgrade()?;
                        (target == button || target.is_ancestor(&button)).then_some(*class)
                    })
                })
        } else {
            None
        };
        crate::panel_popup::close_others(&app, keep);
    });
    window.add_controller(outside_popup);

    let keys = EventControllerKey::new();
    keys.connect_key_pressed(|controller, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(window) = controller.widget().and_downcast::<ApplicationWindow>() {
                window.close();
            }
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    window.add_controller(keys);
    window.present();
    (view, system_indicators)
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
    let dock = crate::dock::register_panel_action(&app);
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
    let started = std::cell::Cell::new(false);
    let notification_service = std::rc::Rc::new(std::cell::OnceCell::new());
    let active_notifications = notification_service.clone();
    app.connect_activate(move |app| {
        if started.replace(true) {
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
        crate::style::install(&display, "bar.css", include_str!("css/bar.css"));
        let notifications = match notifications::start(app, &display) {
            Ok(service) => Some(service),
            Err(error) => {
                eprintln!("[notifications] {error}");
                None
            }
        };
        crate::panel_popup::register_state(app, notifications.as_ref());
        if let Some(service) = &notifications {
            let _ = active_notifications.set(service.clone());
        }
        if session {
            crate::session_services::start(app);
            crate::polkit_agent::start(app);
        }
        dock.watch_workspace_activity(app);
        let directory = gtk::glib::user_config_dir().join("palobar");
        let file = gtk::gio::File::for_path(directory.join("config.json"));
        let previous = std::cell::Cell::new(None);
        let indicator_task =
            std::rc::Rc::new(std::cell::Cell::<Option<glib::JoinHandle<()>>>::new(None));
        app.connect_shutdown({
            let indicator_task = indicator_task.clone();
            move |_| {
                if let Some(task) = indicator_task.take() {
                    task.abort();
                }
            }
        });
        let refresh = {
            let tray = tray.clone();
            let app = app.downgrade();
            move || {
                let Some(app) = app.upgrade() else { return };
                let settings =
                    PanelSettings::read(&file)
                        .or(previous.get())
                        .unwrap_or(PanelSettings {
                            visible: true,
                            hot_corner: false,
                            applets: [true; PANEL_APPLETS.len()],
                        });
                if previous.replace(Some(settings)) == Some(settings) {
                    return;
                }
                if let Some(task) = indicator_task.take() {
                    task.abort();
                }
                crate::panel_popup::close_others(&app, None);
                for window in app.windows() {
                    if window.has_css_class("panel-window")
                        || window.has_css_class(HOT_CORNER_CLASS)
                    {
                        window.destroy();
                    }
                }
                let tray = tray.get().and_then(Option::as_ref);
                let monitors = display.monitors();
                let mut views = Vec::new();
                let mut indicators = Vec::new();
                for index in 0..monitors.n_items() {
                    if let Some(monitor) = monitors.item(index).and_downcast::<gdk::Monitor>() {
                        if settings.visible {
                            let (view, system_indicators) = build_bar(
                                &app,
                                &monitor,
                                index,
                                notifications.as_deref(),
                                tray,
                                settings,
                            );
                            views.push(view);
                            indicators.extend(system_indicators);
                        }
                        if settings.hot_corner {
                            install_hot_corner(&app, &monitor);
                        }
                    }
                }
                crate::monitoring::start(views);
                if !indicators.is_empty() {
                    indicator_task.set(Some(refresh_system_indicators(indicators)));
                }
            }
        };
        refresh();
        match std::fs::create_dir_all(&directory)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                gtk::gio::File::for_path(directory)
                    .monitor_directory(
                        gtk::gio::FileMonitorFlags::WATCH_MOVES,
                        gtk::gio::Cancellable::NONE,
                    )
                    .map_err(|error| error.to_string())
            }) {
            Ok(monitor) => {
                monitor.connect_changed(move |_, file, other, _| {
                    let is_config = |file: &gtk::gio::File| {
                        file.basename()
                            .is_some_and(|name| name == std::path::Path::new("config.json"))
                    };
                    if is_config(file) || other.is_some_and(is_config) {
                        refresh();
                    }
                });
                app.connect_shutdown(move |_| {
                    monitor.cancel();
                });
            }
            Err(error) => eprintln!("[panel] Could not watch configuration: {error}"),
        }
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
    let _hold = app.hold();
    let status = app.run_with_args::<&str>(&[]);
    if let Some(service) = notification_service.get() {
        service.finish_saving();
    }
    for signal in signals {
        signal.remove();
    }
    status
}
