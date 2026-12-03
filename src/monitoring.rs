use crate::config::{read_config, update_config};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;
use std::fs;
use std::time::{Duration, Instant};

pub(crate) const METRICS: [(&str, &str, &str); 4] = [
    ("cpu", "CPU", "computer-symbolic"),
    ("memory", "Memory", "drive-harddisk-solidstate-symbolic"),
    ("upload", "Upload", "go-up-symbolic"),
    ("download", "Download", "go-down-symbolic"),
];

pub(crate) const DEFAULT_COMMAND: &str = "gnome-system-monitor";
pub(crate) const COMMAND_KEY: &str = "systemMonitorCommand";

pub(crate) fn system_monitor_command(config: &serde_json::Value) -> &str {
    config["panel"][COMMAND_KEY]
        .as_str()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .unwrap_or(DEFAULT_COMMAND)
}

fn launch_system_monitor() -> Result<(), Box<dyn std::error::Error>> {
    let (config, _) = read_config(&config_file())?;
    let args = glib::shell_parse_argv(system_monitor_command(&config))?;
    let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
    gio::Subprocess::newv(&args, gio::SubprocessFlags::NONE)?;
    Ok(())
}

fn config_file() -> gio::File {
    gio::File::for_path(glib::user_config_dir().join("palobar/config.json"))
}

fn visibility() -> Result<[bool; 4], String> {
    let (config, _) = read_config(&config_file()).map_err(|error| error.to_string())?;
    Ok(METRICS.map(|(key, _, _)| config["panel"]["monitoring"][key].as_bool().unwrap_or(true)))
}

fn save_visibility(key: &str, visible: bool) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(glib::user_config_dir().join("palobar"))?;
    update_config(&config_file(), |config| {
        let panel = &mut config["panel"];
        if panel.is_null() {
            *panel = serde_json::json!({});
        }
        let panel = panel
            .as_object_mut()
            .ok_or("Panel settings must be an object.")?;
        let monitoring = panel
            .entry("monitoring")
            .or_insert_with(|| serde_json::json!({}));
        let monitoring = monitoring
            .as_object_mut()
            .ok_or("Monitoring settings must be an object.")?;
        monitoring.insert(key.to_owned(), visible.into());
        Ok(true)
    })
}

pub(crate) fn controls() -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.add_css_class("error");
    status.set_visible(false);
    let buttons = METRICS.map(|(key, name, _)| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let label = gtk::Label::new(Some(name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        row.append(&label);
        let button = gtk::Switch::builder().valign(gtk::Align::Center).build();
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        row.append(&button);
        content.append(&row);
        (key, button)
    });
    content.append(&status);
    let syncing = std::rc::Rc::new(Cell::new(false));
    for (key, button) in &buttons {
        let key = *key;
        let syncing = syncing.clone();
        let status = status.downgrade();
        button.connect_active_notify(move |button| {
            if syncing.get() {
                return;
            }
            let active = button.is_active();
            let result = save_visibility(key, active);
            if result.is_err() {
                syncing.set(true);
                button.set_active(!active);
                syncing.set(false);
            }
            if let Some(status) = status.upgrade() {
                status.set_visible(result.is_err());
                if let Err(error) = result {
                    status.set_text(&format!("Could not save monitoring settings. {error}"));
                }
            }
        });
    }
    content.connect_map(move |_| match visibility() {
        Ok(values) => {
            syncing.set(true);
            for ((_, button), visible) in buttons.iter().zip(values) {
                button.set_active(visible);
                button.set_sensitive(true);
            }
            syncing.set(false);
            status.set_visible(false);
        }
        Err(error) => {
            for (_, button) in &buttons {
                button.set_sensitive(false);
            }
            status.set_text(&format!("Could not read monitoring settings. {error}"));
            status.set_visible(true);
        }
    });
    content
}

pub(crate) struct View {
    parent: glib::WeakRef<gtk::Box>,
    applet: Option<Applet>,
}

impl View {
    pub(crate) fn new(parent: &gtk::Box) -> Self {
        Self {
            parent: parent.downgrade(),
            applet: None,
        }
    }

    fn update(&mut self, show: [bool; 4], values: &[String; 4]) {
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        if !show.contains(&true) {
            if let Some(button) = self
                .applet
                .take()
                .and_then(|applet| applet.button.upgrade())
            {
                button.popdown();
                button.set_popover(None::<&gtk::Popover>);
                parent.remove(&button);
            }
            return;
        }
        let applet = self.applet.get_or_insert_with(|| {
            let (button, applet) = build_applet();
            parent.prepend(&button);
            applet
        });
        let Some(indicators) = applet.indicators.upgrade() else {
            return;
        };
        let mut previous = None;
        for (index, row) in applet.rows.iter_mut().enumerate() {
            if !show[index] {
                if let Some(widget) = row.take().and_then(|(widget, _)| widget.upgrade()) {
                    indicators.remove(&widget);
                }
                continue;
            }
            if row.is_none() {
                let (_, name, symbol) = METRICS[index];
                let widget = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                widget.set_tooltip_text(Some(name));
                widget.append(&icon(symbol));
                let value = gtk::Label::new(None);
                widget.append(&value);
                indicators.insert_child_after(&widget, previous.as_ref());
                *row = Some((widget.downgrade(), value.downgrade()));
            }
            if let Some((widget, value)) = row {
                previous = widget.upgrade();
                if let Some(value) = value.upgrade() {
                    if value.text() != values[index] {
                        value.set_text(&values[index]);
                    }
                }
            }
        }
    }
}

struct Applet {
    button: glib::WeakRef<gtk::MenuButton>,
    indicators: glib::WeakRef<gtk::Box>,
    rows: [Option<(glib::WeakRef<gtk::Box>, glib::WeakRef<gtk::Label>)>; 4],
}

fn icon(name: &str) -> gtk::Image {
    let icon = gtk::Image::from_icon_name(name);
    icon.set_pixel_size(14);
    icon
}

fn build_applet() -> (gtk::MenuButton, Applet) {
    let button = gtk::MenuButton::builder()
        .tooltip_text("Monitoring")
        .build();
    button.add_css_class("monitoring-button");
    let indicators = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    button.set_child(Some(&indicators));

    let popover = gtk::Popover::new();
    popover.add_css_class("monitoring-menu");
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 6);
    menu.set_margin_start(8);
    menu.set_margin_end(8);
    menu.set_margin_top(8);
    menu.set_margin_bottom(8);
    let heading = gtk::Label::new(Some("Show"));
    heading.set_xalign(0.0);
    heading.add_css_class("dim-label");
    menu.append(&heading);
    menu.append(&controls());
    menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let open = gtk::Button::with_label("Open System Monitor");
    open.add_css_class("qs-mini-pill");
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    open.connect_clicked({
        let (popover, error) = (popover.downgrade(), error.downgrade());
        move |_| {
            let result = launch_system_monitor();
            if let Some(error) = error.upgrade() {
                error.set_visible(result.is_err());
                if let Err(message) = result {
                    error.set_text(&format!("Could not open System Monitor. {message}"));
                    return;
                }
            }
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        }
    });
    menu.append(&open);
    menu.append(&error);
    popover.set_child(Some(&menu));
    button.set_popover(Some(&popover));
    let right_click = gtk::GestureClick::builder()
        .button(gtk::gdk::BUTTON_SECONDARY)
        .build();
    right_click.connect_pressed(|gesture, _, _, _| {
        if let Some(button) = gesture.widget().and_downcast::<gtk::MenuButton>() {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            button.popup();
        }
    });
    button.add_controller(right_click);
    let applet = Applet {
        button: button.downgrade(),
        indicators: indicators.downgrade(),
        rows: Default::default(),
    };
    (button, applet)
}

#[derive(Default)]
struct Sample {
    cpu: Option<(u64, u64)>,
    net: Option<(Instant, u64, u64)>,
}

fn cpu_counters() -> Option<(u64, u64)> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let mut line = stat.lines().next()?.split_whitespace();
    if line.next()? != "cpu" {
        return None;
    }
    let mut counters = [0; 8];
    for counter in &mut counters {
        *counter = line.next()?.parse::<u64>().ok()?;
    }
    Some((counters.iter().sum(), counters[3] + counters[4]))
}

fn memory_usage() -> Option<f64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let read = |key: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    let total = read("MemTotal:")?;
    let available = read("MemAvailable:")?;
    (total != 0).then(|| 100.0 * total.saturating_sub(available) as f64 / total as f64)
}

fn network_counters() -> Option<(Instant, u64, u64)> {
    let stats = fs::read_to_string("/proc/net/dev").ok()?;
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in stats.lines().skip(2) {
        let (interface, counters) = line.split_once(':')?;
        if interface.trim() == "lo" {
            continue;
        }
        let mut counters = counters.split_whitespace();
        rx += counters.next()?.parse::<u64>().ok()?;
        tx += counters.nth(7)?.parse::<u64>().ok()?;
    }
    Some((Instant::now(), rx, tx))
}

fn rate(bytes: u64, seconds: f64) -> String {
    let kb = bytes as f64 / seconds / 1000.0;
    if kb >= 1000.0 {
        format!("{:.1} MB/s", kb / 1000.0)
    } else {
        format!("{kb:.1} kB/s")
    }
}

impl Sample {
    fn update(&mut self, show: [bool; 4]) -> [String; 4] {
        let missing = || "—".to_owned();
        let cpu = show[0].then(cpu_counters).flatten();
        let cpu_text = cpu
            .zip(self.cpu)
            .and_then(|((total, idle), (old_total, old_idle))| {
                let elapsed = total.checked_sub(old_total)?;
                let idle = idle.checked_sub(old_idle)?;
                (elapsed > 0).then(|| {
                    format!(
                        "{:.0}%",
                        100.0 * elapsed.saturating_sub(idle) as f64 / elapsed as f64
                    )
                })
            });
        self.cpu = cpu;

        let net = (show[2] || show[3]).then(network_counters).flatten();
        let (upload, download) = net.zip(self.net).map_or_else(
            || (missing(), missing()),
            |((now, rx, tx), (previous, old_rx, old_tx))| {
                let elapsed = now.duration_since(previous).as_secs_f64();
                (
                    rate(tx.saturating_sub(old_tx), elapsed),
                    rate(rx.saturating_sub(old_rx), elapsed),
                )
            },
        );
        self.net = net;
        [
            cpu_text.unwrap_or_else(missing),
            show[1]
                .then(memory_usage)
                .flatten()
                .map_or_else(missing, |value| format!("{value:.0}%")),
            upload,
            download,
        ]
    }
}

pub(crate) fn start(mut views: Vec<View>) {
    let mut sample = Sample::default();
    let mut show = [true; 4];
    let mut tick = move || {
        views.retain(|view| view.parent.upgrade().is_some());
        if views.is_empty() {
            return glib::ControlFlow::Break;
        }
        if let Ok(settings) = visibility() {
            show = settings;
        }
        let values = if show.contains(&true) {
            sample.update(show)
        } else {
            sample = Sample::default();
            [const { String::new() }; 4]
        };
        for view in &mut views {
            view.update(show, &values);
        }
        glib::ControlFlow::Continue
    };
    if tick().is_continue() {
        glib::timeout_add_local(Duration::from_secs(2), tick);
    }
}
