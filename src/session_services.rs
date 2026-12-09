use crate::config::read_config;
use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

type Command = Vec<OsString>;

fn retry_delay(retries: u8) -> u32 {
    1_u32 << u32::from(retries.saturating_sub(1).min(5))
}

#[derive(Default)]
struct Child {
    command: Command,
    process: Option<gio::Subprocess>,
    retry: Option<glib::SourceId>,
    retries: u8,
}

impl Child {
    fn stop(&mut self) {
        if let Some(retry) = self.retry.take() {
            retry.remove();
        }
        if let Some(process) = self.process.take() {
            process.force_exit();
            let _ = process.wait(gio::Cancellable::NONE);
        }
        self.retries = 0;
    }

    fn update(slot: &Rc<RefCell<Self>>, command: Command) {
        {
            let mut child = slot.borrow_mut();
            if child.command == command
                && (command.is_empty() || child.process.is_some() || child.retry.is_some())
            {
                return;
            }
            child.stop();
            child.command = command;
        }
        Self::start(slot);
    }

    fn start(slot: &Rc<RefCell<Self>>) {
        let command = {
            let child = slot.borrow();
            if child.command.is_empty() || child.process.is_some() {
                return;
            }
            child.command.clone()
        };
        let argv: Vec<_> = command.iter().map(OsString::as_os_str).collect();
        match gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE) {
            Ok(process) => {
                slot.borrow_mut().process = Some(process.clone());
                let slot = Rc::downgrade(slot);
                let watched = process.clone();
                process
                    .clone()
                    .wait_async(gio::Cancellable::NONE, move |result| {
                        let Some(slot) = slot.upgrade() else {
                            return;
                        };
                        let exit = {
                            let mut child = slot.borrow_mut();
                            if child.process.as_ref() != Some(&watched) {
                                return;
                            }
                            child.process = None;
                            let status = if watched.has_exited() {
                                format!("exit status {}", watched.exit_status())
                            } else {
                                "terminated by signal".to_owned()
                            };
                            Some((child.command.first().cloned(), status))
                        };
                        if let Some((Some(program), status)) = exit {
                            let wait_status = result
                                .err()
                                .map(|error| format!("; wait error: {error}"))
                                .unwrap_or_default();
                            eprintln!(
                            "[palobar session] {:?} exited with {status}{wait_status}; retrying",
                            program
                        );
                            Self::schedule_retry(&slot);
                        }
                    });
            }
            Err(error) => {
                eprintln!(
                    "[palobar session] Could not start {:?}: {error}; retrying",
                    command[0]
                );
                Self::schedule_retry(slot);
            }
        }
    }

    fn schedule_retry(slot: &Rc<RefCell<Self>>) {
        let delay = {
            let mut child = slot.borrow_mut();
            if child.command.is_empty() || child.process.is_some() || child.retry.is_some() {
                return;
            }
            child.retries = child.retries.saturating_add(1);
            retry_delay(child.retries)
        };
        let program = slot.borrow().command.first().cloned();
        if let Some(program) = program {
            eprintln!("[palobar session] Restarting {:?} in {delay}s", program);
        }
        let weak = Rc::downgrade(slot);
        let retry = glib::timeout_add_seconds_local_once(delay, move || {
            if let Some(slot) = weak.upgrade() {
                slot.borrow_mut().retry.take();
                Self::start(&slot);
            }
        });
        slot.borrow_mut().retry = Some(retry);
    }
}

fn wallpaper(config: &Value) -> Result<Command, PathBuf> {
    if config["enabled"].as_bool() == Some(false) {
        return Ok(Vec::new());
    }
    let color = config["color"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or("#131316");
    let mut command: Command = ["swaybg", "-c", color]
        .into_iter()
        .map(Into::into)
        .collect();
    if let Some(path) = config["path"].as_str().filter(|path| !path.is_empty()) {
        if !Path::new(path).is_file() {
            return Err(PathBuf::from(path));
        }
        let mode = crate::background::MODES
            [crate::background::mode_index(config["mode"].as_str()) as usize];
        command.extend(["-m", mode, "-i", path].into_iter().map(OsString::from));
    }
    Ok(command)
}

fn seconds(value: &Value, default: f64, multiplier: f64) -> Option<u64> {
    let value = (value.as_f64().unwrap_or(default) * multiplier).round();
    (value.is_finite() && value > 0.0 && value < u64::MAX as f64).then_some(value as u64)
}

fn idle(power: &Value, lock: &Value, executable: &OsStr) -> Command {
    let mut command = Vec::new();
    let quoted_executable = glib::shell_quote(executable);
    let executable = quoted_executable.to_string_lossy();
    let lock_command = format!("{executable} action lock --no-wait");
    let lock_delay = lock["autoLockDelaySeconds"]
        .as_f64()
        .filter(|_| lock["enabled"].as_bool() != Some(false))
        .filter(|delay| *delay >= 0.0 && *delay < u64::MAX as f64)
        .map(|delay| delay.round() as u64);
    let blank_time = power["screenBlankEnabled"]
        .as_bool()
        .unwrap_or(true)
        .then(|| seconds(&power["screenBlankMinutes"], 10.0, 60.0))
        .flatten();
    if let Some(blank_time) = blank_time {
        let mut blank = format!("{executable} action power off");
        if lock_delay == Some(0) {
            blank.push_str(" && ");
            blank.push_str(&lock_command);
        }
        command.extend([
            "timeout".into(),
            blank_time.to_string().into(),
            blank.into(),
            "resume".into(),
            format!("{executable} action power on").into(),
        ]);
        if let Some(at) = lock_delay
            .filter(|delay| *delay > 0)
            .and_then(|delay| blank_time.checked_add(delay))
        {
            command.extend(["timeout".into(), at.to_string().into(), lock_command.into()]);
        }
    }
    if power["autoSuspendEnabled"].as_bool().unwrap_or(false) {
        if let Some(suspend_time) = seconds(&power["autoSuspendMinutes"], 120.0, 60.0) {
            command.extend([
                "timeout".into(),
                suspend_time.to_string().into(),
                "systemctl suspend".into(),
            ]);
        }
    }
    if command.is_empty() {
        command
    } else {
        ["swayidle".into(), "-w".into()]
            .into_iter()
            .chain(command)
            .collect()
    }
}

fn idle_with_caffeine(power: &Value, lock: &Value, executable: &OsStr, caffeine: bool) -> Command {
    if caffeine {
        Vec::new()
    } else {
        idle(power, lock, executable)
    }
}

fn caffeine_enabled(config: &Value) -> bool {
    config["caffeine"]["enabled"].as_bool().unwrap_or(false)
}

struct Services {
    config: gio::File,
    executable: PathBuf,
    wallpaper: Rc<RefCell<Child>>,
    idle: Rc<RefCell<Child>>,
    caffeine: Cell<bool>,
    pending: RefCell<Option<glib::SourceId>>,
    wallpaper_pending: RefCell<Option<glib::SourceId>>,
    wallpaper_retries: Cell<u8>,
}

impl Services {
    fn refresh(self: &Rc<Self>) {
        match read_config(&self.config) {
            Ok((config, _)) => {
                self.caffeine.set(caffeine_enabled(&config));
                match wallpaper(&config["wallpaper"]) {
                    Ok(command) => {
                        if let Some(retry) = self.wallpaper_pending.take() {
                            retry.remove();
                        }
                        self.wallpaper_retries.set(0);
                        Child::update(&self.wallpaper, command);
                        if let Some(process) = self.wallpaper.borrow().process.as_ref() {
                            let wallpaper = &config["wallpaper"];
                            crate::workspace_preview::prepare_managed_wallpaper(
                                process.identifier().map(|pid| pid.to_string()),
                                wallpaper["path"]
                                    .as_str()
                                    .filter(|path| !path.is_empty())
                                    .map(PathBuf::from),
                                wallpaper["color"].as_str().map(str::to_owned),
                            );
                        } else {
                            crate::workspace_preview::prepare_managed_wallpaper(None, None, None);
                        }
                    }
                    Err(path) => self.wait_for_wallpaper(path),
                }
                Child::update(
                    &self.idle,
                    idle_with_caffeine(
                        &config["power"],
                        &config["lockscreen"],
                        self.executable.as_os_str(),
                        self.caffeine.get(),
                    ),
                );
            }
            Err(error) => eprintln!("[palobar session] Could not read the configuration: {error}"),
        }
    }

    fn wait_for_wallpaper(self: &Rc<Self>, path: PathBuf) {
        if self.wallpaper_pending.borrow().is_some() {
            return;
        }
        let retries = self.wallpaper_retries.get().saturating_add(1);
        self.wallpaper_retries.set(retries);
        let delay = retry_delay(retries);
        eprintln!(
            "[palobar session] Wallpaper image is not available yet: {}; retrying in {delay}s",
            path.display()
        );
        let services = Rc::downgrade(self);
        let retry = glib::timeout_add_seconds_local_once(delay, move || {
            if let Some(services) = services.upgrade() {
                services.wallpaper_pending.take();
                services.refresh();
            }
        });
        self.wallpaper_pending.replace(Some(retry));
    }
}

pub(crate) fn start(app: &gtk::Application) {
    if let Err(error) = start_services(app) {
        eprintln!("[palobar session] Could not start desktop services: {error}");
    }
}

fn start_services(app: &gtk::Application) -> Result<(), Box<dyn std::error::Error>> {
    let directory = glib::user_config_dir().join("palobar");
    std::fs::create_dir_all(&directory)?;
    let monitor = gio::File::for_path(&directory)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)?;
    let config = gio::File::for_path(directory.join("config.json"));
    let caffeine_enabled = read_config(&config)
        .ok()
        .map(|(config, _)| caffeine_enabled(&config))
        .unwrap_or(false);
    let services = Rc::new(Services {
        config,
        executable: std::env::current_exe()?,
        wallpaper: Rc::default(),
        idle: Rc::default(),
        caffeine: Cell::new(caffeine_enabled),
        pending: RefCell::default(),
        wallpaper_pending: RefCell::default(),
        wallpaper_retries: Cell::default(),
    });
    monitor.connect_changed({
        let services = Rc::downgrade(&services);
        move |_, file, other, _| {
            let Some(services) = services.upgrade() else {
                return;
            };
            if !file.equal(&services.config)
                && !other.is_some_and(|file| file.equal(&services.config))
            {
                return;
            }
            if let Some(source) = services.pending.take() {
                source.remove();
            }
            let weak = Rc::downgrade(&services);
            services.pending.replace(Some(glib::timeout_add_local_once(
                Duration::from_millis(120),
                move || {
                    if let Some(services) = weak.upgrade() {
                        services.pending.take();
                        services.refresh();
                    }
                },
            )));
        }
    });
    services.refresh();
    let registration = app.dbus_connection().and_then(|connection| {
        let result = gio::DBusNodeInfo::for_xml(
            r#"<node><interface name="io.Palobar.Session">
                <method name="GetCaffeine"><arg type="b" direction="out"/></method>
                <method name="ToggleCaffeine"><arg type="b" direction="out"/></method>
            </interface></node>"#,
        )
        .and_then(|node| {
            let interface = node
                .lookup_interface("io.Palobar.Session")
                .expect("session interface");
            let services = Rc::downgrade(&services);
            connection
                .register_object("/io/Palobar/Session", &interface)
                .method_call(move |_, _, _, _, method, _, call| {
                    let Some(services) = services.upgrade() else {
                        return;
                    };
                    if method == "ToggleCaffeine" {
                        let enabled = !services.caffeine.get();
                        let result = crate::config::update_config(&services.config, |config| {
                            if !config["caffeine"].is_object() {
                                config["caffeine"] = serde_json::json!({});
                            }
                            config["caffeine"]["enabled"] = serde_json::json!(enabled);
                            Ok(true)
                        });
                        match result {
                            Ok(()) => {
                                services.caffeine.set(enabled);
                                services.refresh();
                                call.return_value(Some(&(enabled,).to_variant()));
                            }
                            Err(error) => call.return_dbus_error(
                                "io.Palobar.Session.ConfigError",
                                &error.to_string(),
                            ),
                        }
                    } else {
                        call.return_value(Some(&(services.caffeine.get(),).to_variant()));
                    }
                })
                .build()
                .map(|id| (connection, id))
        });
        match result {
            Ok(registration) => Some(registration),
            Err(error) => {
                eprintln!("[palobar session] Could not register the Caffeine control: {error}");
                None
            }
        }
    });
    let registration = RefCell::new(registration);
    app.connect_shutdown(move |_| {
        monitor.cancel();
        if let Some(source) = services.pending.take() {
            source.remove();
        }
        if let Some(source) = services.wallpaper_pending.take() {
            source.remove();
        }
        services.idle.borrow_mut().stop();
        services.wallpaper.borrow_mut().stop();
        if let Some((connection, id)) = registration.take() {
            let _ = connection.unregister_object(id);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_retry_delay_is_bounded() {
        assert_eq!(retry_delay(0), 1);
        assert_eq!(retry_delay(1), 1);
        assert_eq!(retry_delay(2), 2);
        assert_eq!(retry_delay(6), 32);
        assert_eq!(retry_delay(u8::MAX), 32);
    }

    #[test]
    fn wallpaper_waits_for_configured_image_and_keeps_color_only_default() {
        let directory =
            std::env::temp_dir().join(format!("palobar-wallpaper-{}", glib::uuid_string_random()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("wallpaper.webp");
        let config = serde_json::json!({
            "path": path,
            "color": "#ffffff",
            "mode": "fill"
        });
        assert_eq!(wallpaper(&config), Err(directory.join("wallpaper.webp")));

        std::fs::write(directory.join("wallpaper.webp"), b"image").unwrap();
        let command = wallpaper(&config).unwrap();
        let args: Vec<_> = command
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0..4], ["swaybg", "-c", "#ffffff", "-m"]);
        assert_eq!(args[4], "fill");
        assert_eq!(args[5], "-i");
        assert_eq!(args[6], directory.join("wallpaper.webp").to_string_lossy());

        let color_only = wallpaper(&serde_json::json!({"color": "#112233"})).unwrap();
        let color_args: Vec<_> = color_only
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(color_args, ["swaybg", "-c", "#112233"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn caffeine_setting_defaults_to_disabled_and_reads_the_json_value() {
        assert!(!caffeine_enabled(&Value::Null));
        assert!(!caffeine_enabled(
            &serde_json::json!({"caffeine": {"enabled": false}})
        ));
        assert!(caffeine_enabled(
            &serde_json::json!({"caffeine": {"enabled": true}})
        ));
    }

    #[test]
    fn combines_screen_blank_lock_and_suspend() {
        let power = serde_json::json!({"screenBlankMinutes": 1, "autoSuspendEnabled": true, "autoSuspendMinutes": 15});
        let execute = |delay| {
            idle(
                &power,
                &serde_json::json!({"autoLockDelaySeconds": delay}),
                OsStr::new("/path with spaces/palobar"),
            )
            .into_iter()
            .map(|argument| argument.into_string().unwrap())
            .collect::<Vec<_>>()
        };
        assert_eq!(
            &execute(30)[7..],
            [
                "timeout",
                "90",
                "'/path with spaces/palobar' action lock --no-wait",
                "timeout",
                "900",
                "systemctl suspend"
            ]
        );
        assert_eq!(
            &execute(0)[4..7],
            [
                "'/path with spaces/palobar' action power off && '/path with spaces/palobar' action lock --no-wait",
                "resume",
                "'/path with spaces/palobar' action power on",
            ]
        );
        let disabled = serde_json::json!({"screenBlankEnabled": false});
        assert!(idle(&disabled, &Value::Null, OsStr::new("palobar")).is_empty());
    }

    #[test]
    fn caffeine_disables_the_session_idle_service_until_toggled_off() {
        let power = serde_json::json!({"screenBlankMinutes": 1, "autoSuspendEnabled": true, "autoSuspendMinutes": 15});
        let lock = serde_json::json!({"autoLockDelaySeconds": 30});
        let executable = OsStr::new("palobar");
        assert!(!idle_with_caffeine(&power, &lock, executable, false).is_empty());
        assert!(idle_with_caffeine(&power, &lock, executable, true).is_empty());
    }
}
