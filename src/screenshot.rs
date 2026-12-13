use chrono::Local;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

fn require_tools(tools: &[&str]) -> Result<(), String> {
    let missing: Vec<_> = tools
        .iter()
        .copied()
        .filter(|tool| glib::find_program_in_path(tool).is_none())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Install {} to use this capture mode.",
            missing.join(", ")
        ))
    }
}

fn select_region() -> Result<Option<String>, String> {
    let selection = Command::new("slurp")
        .output()
        .map_err(|error| error.to_string())?;
    if !selection.status.success() {
        let detail = String::from_utf8_lossy(&selection.stderr);
        if selection.status.code() == Some(1) && matches!(detail.trim(), "" | "selection cancelled")
        {
            return Ok(None);
        }
        return Err(format!("Could not select a region. {}", detail.trim()));
    }
    let region = std::str::from_utf8(&selection.stdout)
        .map_err(|error| error.to_string())?
        .trim();
    Ok((!region.is_empty()).then(|| region.to_owned()))
}

pub(crate) fn capture() -> Result<(), String> {
    require_tools(&["slurp", "grim", "wl-copy"])?;
    if let Some(region) = select_region()? {
        save_screenshot("-g", &region)?;
    }
    Ok(())
}

fn save_screenshot(option: &str, target: &str) -> Result<(), String> {
    require_tools(&["grim", "wl-copy"])?;
    let directory =
        glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
    fs::create_dir_all(&directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    let path = directory.join(format!(
        "Screenshot-{}-{}.png",
        Local::now().format("%Y-%m-%d_%H-%M-%S"),
        glib::uuid_string_random()
    ));
    let file = File::create_new(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let result = Command::new("grim")
        .args([option, target, "-t", "png", "-"])
        .stdout(Stdio::from(file))
        .output();
    match result {
        Ok(output) if output.status.success() => {}
        result => {
            let _ = fs::remove_file(&path);
            let detail = match result {
                Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                Err(error) => error.to_string(),
            };
            return Err(format!("Could not take the screenshot. {detail}"));
        }
    }

    let copy = || -> std::io::Result<_> {
        Command::new("wl-copy")
            .args(["--type", "image/png"])
            .stdin(Stdio::from(File::open(&path)?))
            .stdout(Stdio::null())
            .status()
    };
    println!("{}", path.display());
    match copy() {
        Ok(status) if status.success() => Ok(()),
        result => Err(format!(
            "Screenshot saved to {}. Could not copy it to the clipboard ({result:?}).",
            path.display()
        )),
    }
}

pub(crate) const ACTION: &str = "open-capture-menu";
const CLASS: &str = "capture-menu-window";

pub(crate) fn register_panel_action(app: &gtk::Application) {
    let action = gio::SimpleAction::new(ACTION, None);
    let app_ref = app.downgrade();
    action.connect_activate(move |_, _| {
        if let Some(app) = app_ref.upgrade() {
            open_first_monitor(&app);
        }
    });
    app.add_action(&action);
}

pub(crate) fn open_first_monitor(app: &gtk::Application) {
    if let Some(monitor) = gtk::gdk::Display::default()
        .and_then(|display| display.monitors().item(0))
        .and_downcast::<gtk::gdk::Monitor>()
    {
        open_menu(app, &monitor);
    }
}

thread_local! {
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    static RECORDING: RefCell<Option<gio::Subprocess>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Selection,
    Screen,
    Window,
}

fn prepare_recording(
    source: Source,
    output: &str,
) -> Result<Option<(Vec<String>, PathBuf)>, String> {
    require_tools(&["wl-screenrec"])?;
    let (option, target) = match source {
        Source::Selection => {
            require_tools(&["slurp"])?;
            let Some(region) = select_region()? else {
                return Ok(None);
            };
            ("--geometry", region)
        }
        Source::Screen => ("--output", output.to_owned()),
        Source::Window => return Err("Window recording is unavailable.".into()),
    };
    let directory =
        glib::user_special_dir(glib::UserDirectory::Videos).unwrap_or_else(glib::home_dir);
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let path = directory.join(format!(
        "Recording-{}-{}.mp4",
        Local::now().format("%Y-%m-%d_%H-%M-%S"),
        glib::uuid_string_random(),
    ));
    let mut args = vec!["wl-screenrec".into(), option.into(), target];
    if is_niri() {
        args.extend(["--capture-backend".into(), "wlr-screencopy".into()]);
    }
    Ok(Some((args, path)))
}

fn is_niri() -> bool {
    matches!(
        crate::compositor::detected_kind(),
        Some(crate::compositor::Kind::Niri)
    )
}

async fn notify(title: &str, message: &str) {
    if let Err(error) = crate::notifications::notify_user(title, message).await {
        eprintln!("[capture] {title}: {message} ({error})");
    }
}

async fn record(app: &gtk::Application, source: Source, output: String) -> Result<(), String> {
    let Some((args, path)) = gio::spawn_blocking(move || prepare_recording(source, &output))
        .await
        .map_err(|_| "Recording worker failed.")??
    else {
        return Ok(());
    };
    let mut argv: Vec<_> = args.iter().map(OsStr::new).collect();
    argv.extend([OsStr::new("-f"), path.as_os_str()]);
    let child = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDERR_PIPE)
        .map_err(|error| error.to_string())?;
    RECORDING.with_borrow_mut(|recording| *recording = Some(child.clone()));
    let handler = app.connect_shutdown({
        let child = child.clone();
        move |_| child.send_signal(libc::SIGINT)
    });
    let result = child.communicate_utf8_future(None).await;
    app.disconnect(handler);
    RECORDING.with_borrow_mut(|recording| recording.take());
    let (_, stderr) = result.map_err(|error| error.to_string())?;
    if !child.is_successful() {
        let detail = stderr.as_deref().unwrap_or_default().trim();
        return Err(format!("wl-screenrec exited unsuccessfully. {detail}"));
    }
    notify("Recording Saved", &path.to_string_lossy()).await;
    Ok(())
}

fn take_picture(source: Source, output: &str) -> Result<(), String> {
    use crate::compositor::{self, Action, Capability};
    let capability = match source {
        Source::Selection => Capability::ScreenshotRegion,
        Source::Screen => Capability::ScreenshotScreen,
        Source::Window => Capability::ScreenshotWindow,
    };
    if compositor::detected_kind().is_some_and(|kind| kind.supports(capability)) {
        let backend = compositor::active().map_err(|error| error.to_string())?;
        let action = match source {
            Source::Selection => Action::OpenScreenshot,
            Source::Screen => Action::ScreenshotScreen,
            Source::Window => {
                let Some(id) = backend.pick_window().map_err(|error| error.to_string())? else {
                    return Ok(());
                };
                Action::ScreenshotWindow(id)
            }
        };
        return backend.execute(action).map_err(|error| error.to_string());
    }
    match source {
        Source::Selection => capture(),
        Source::Screen => save_screenshot("-o", output),
        Source::Window => Err("Native window screenshots are unavailable.".into()),
    }
}

fn source_button(icon: &str, title: &str) -> gtk::ToggleButton {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(title)));
    let button = gtk::ToggleButton::builder().child(&content).build();
    button.add_css_class("capture-option");
    button
}

pub(crate) fn open_menu(app: &gtk::Application, monitor: &gtk::gdk::Monitor) {
    if let Some(window) = app
        .windows()
        .into_iter()
        .find(|window| window.has_css_class(CLASS))
    {
        window.present();
        return;
    }
    let output = monitor.connector().map(|name| name.to_string());
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::End)
        .margin_bottom(40)
        .build();
    card.add_css_class("capture-card");
    let window = crate::panel_popup::show_window(
        app,
        monitor,
        "Capture Screen",
        "palobar-capture",
        "quick-settings-window",
        &card,
        None,
    );
    window.add_css_class(CLASS);
    crate::panel_popup::close_others(app, Some(CLASS));
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("qs-circle-btn");
    close.set_halign(gtk::Align::End);
    close.set_tooltip_text(Some("Close Capture Menu"));
    let weak = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close();
        }
    });
    card.append(&close);

    if let Some(recording) = RECORDING.with_borrow(Clone::clone) {
        let stop = gtk::Button::with_label("Stop Recording");
        stop.add_css_class("qs-toggle-pill");
        let weak = window.downgrade();
        stop.connect_clicked(move |button| {
            button.set_sensitive(false);
            recording.send_signal(libc::SIGINT);
            if let Some(window) = weak.upgrade() {
                window.close();
            }
        });
        card.append(&stop);
    } else if CAPTURING.with(Cell::get) {
        card.append(&gtk::Label::new(Some("Capture in progress")));
    } else {
        let sources = gtk::Box::builder().spacing(6).homogeneous(true).build();
        let selection = source_button("edit-select-all-symbolic", "Selection");
        let screen = source_button("video-display-symbolic", "Screen");
        let focused = source_button("window-new-symbolic", "Window");
        screen.set_group(Some(&selection));
        focused.set_group(Some(&selection));
        screen.set_sensitive(output.is_some());
        selection.set_active(true);
        focused.set_tooltip_text(Some("Choose a window to capture"));
        for button in [&selection, &screen, &focused] {
            sources.append(button);
        }
        card.append(&sources);

        let actions = gtk::Box::builder()
            .spacing(8)
            .halign(gtk::Align::Center)
            .build();
        let image = gtk::ToggleButton::builder()
            .icon_name("camera-photo-symbolic")
            .tooltip_text("Screenshot")
            .active(true)
            .build();
        let video = gtk::ToggleButton::builder()
            .icon_name("camera-video-symbolic")
            .tooltip_text("Screen Recording")
            .build();
        video.set_group(Some(&image));
        for button in [&image, &video] {
            button.add_css_class("capture-option");
            actions.append(button);
        }
        let shutter = gtk::Button::new();
        shutter.add_css_class("capture-shutter");
        shutter.set_tooltip_text(Some("Take Screenshot"));
        shutter.update_property(&[gtk::accessible::Property::Label("Take Screenshot")]);
        actions.append(&shutter);
        card.append(&actions);
        let hint = gtk::Label::new(Some("Selection starts after pressing the capture button."));
        hint.add_css_class("qs-toggle-subtitle");
        card.append(&hint);

        let native_window = Rc::new(Cell::new(false));
        focused.set_sensitive(false);
        glib::spawn_future_local({
            let focused = focused.downgrade();
            let video = video.downgrade();
            let native_window = native_window.clone();
            async move {
                native_window.set(
                    gio::spawn_blocking(|| {
                        use crate::compositor::{self, Capability};
                        compositor::detected_kind()
                            .is_some_and(|kind| kind.supports(Capability::ScreenshotWindow))
                    })
                    .await
                    .unwrap_or(false),
                );
                if let (Some(focused), Some(video)) = (focused.upgrade(), video.upgrade()) {
                    focused.set_sensitive(native_window.get() && !video.is_active());
                }
            }
        });
        video.connect_toggled({
            let focused = focused.clone();
            let selection = selection.clone();
            let shutter = shutter.clone();
            let hint = hint.clone();
            move |video| {
                let recording = video.is_active();
                if recording && focused.is_active() {
                    selection.set_active(true);
                }
                focused.set_sensitive(native_window.get() && !recording);
                let label = if recording {
                    "Start Recording"
                } else {
                    "Take Screenshot"
                };
                shutter.set_tooltip_text(Some(label));
                shutter.update_property(&[gtk::accessible::Property::Label(label)]);
                hint.set_text(if recording {
                    "Open this menu again to stop recording."
                } else {
                    "Selection starts after pressing the capture button."
                });
            }
        });
        let weak = window.downgrade();
        let video = video.downgrade();
        shutter.connect_clicked(move |_| {
            let Some(window) = weak.upgrade() else { return };
            let Some(app) = window.application() else {
                return;
            };
            if CAPTURING.with(|busy| busy.replace(true)) {
                return;
            }
            let hold = app.hold();
            let source = if screen.is_active() {
                Source::Screen
            } else if focused.is_active() {
                Source::Window
            } else {
                Source::Selection
            };
            let recording = video.upgrade().is_some_and(|video| video.is_active());
            let output = output.clone().unwrap_or_default();
            window.close();
            glib::spawn_future_local(async move {
                let _hold = hold;
                glib::timeout_future(Duration::from_millis(150)).await;
                let result = if recording {
                    record(&app, source, output).await
                } else {
                    gio::spawn_blocking(move || take_picture(source, &output))
                        .await
                        .unwrap_or_else(|_| Err("Screenshot worker failed.".into()))
                };
                CAPTURING.with(|busy| busy.set(false));
                if let Err(error) = result {
                    eprintln!("[capture] {error}");
                    notify("Capture Failed", &error).await;
                }
            });
        });
    }
    window.present();
}
