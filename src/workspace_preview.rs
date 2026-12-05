use crate::compositor::{self, Action, Change, WindowId};
use gtk::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};
use std::cell::RefCell;

use crate::background::Background;
use std::path::{Path, PathBuf};

type Thumbnail = (Background, gdk::RGBA);

#[derive(Default)]
struct WallpaperCache {
    managed_pid: Option<String>,
    path: Option<PathBuf>,
    color: Option<String>,
    thumbnail: Option<Thumbnail>,
    loading: Option<glib::JoinHandle<()>>,
}

thread_local! {
    static WALLPAPER: RefCell<WallpaperCache> = RefCell::default();
}

async fn load_thumbnail(path: &Path, color: Option<&str>) -> Option<Thumbnail> {
    let stream = gio::File::for_path(path)
        .read_future(glib::Priority::DEFAULT)
        .await
        .ok()?;
    let pixbuf = gdk_pixbuf::Pixbuf::from_stream_at_scale_future(&stream, 384, 216, true)
        .await
        .map_err(|error| {
            eprintln!(
                "[workspaces] Could not decode wallpaper {}: {error}",
                path.display()
            )
        })
        .ok()?;
    let color = color
        .and_then(|color| gdk::RGBA::parse(color).ok())
        .unwrap_or_else(|| gdk::RGBA::new(0.13, 0.13, 0.15, 1.0));
    Some((Background::new(&pixbuf)?, color))
}

pub(crate) fn prepare_managed_wallpaper(
    pid: Option<String>,
    path: Option<PathBuf>,
    color: Option<String>,
) {
    WALLPAPER.with_borrow_mut(|cache| {
        if cache.managed_pid == pid && cache.path == path && cache.color == color {
            return;
        }
        if let Some(task) = cache.loading.take() {
            task.abort();
        }
        cache.managed_pid = pid;
        cache.path = path.clone();
        cache.color = color.clone();
        cache.thumbnail = None;
        if let Some(path) = path {
            cache.loading = Some(glib::spawn_future_local(async move {
                let thumbnail = load_thumbnail(&path, color.as_deref()).await;
                WALLPAPER.with_borrow_mut(|cache| {
                    cache.thumbnail = thumbnail;
                    cache.loading.take();
                });
            }));
        }
    });
}

enum ExternalWallpaper {
    Absent,
    Unavailable,
    Image(PathBuf),
}

fn external_wallpaper(
    output: Option<&str>,
    managed_pid: Option<&str>,
) -> std::io::Result<ExternalWallpaper> {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

    let uid = unsafe { libc::geteuid() };
    let mut matched = None;
    for entry in std::fs::read_dir("/proc")?.flatten() {
        if managed_pid.is_some_and(|pid| entry.file_name() == pid) {
            continue;
        }
        let process = entry.path();
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
            || !entry.metadata().is_ok_and(|metadata| metadata.uid() == uid)
        {
            continue;
        }
        let Ok(exe) = process.join("exe").read_link() else {
            continue;
        };
        if !matches!(
            exe.file_name().and_then(OsStr::to_str),
            Some("swaybg" | ".swaybg-wrapped")
        ) {
            continue;
        }
        let Ok(bytes) = std::fs::read(process.join("cmdline")) else {
            continue;
        };
        let mut args = bytes
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .skip(1);
        let mut current = b"*".as_slice();
        let mut global = None;
        let mut specific = None;
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .iter()
                .position(|byte| *byte == b'=')
                .map_or((arg, None), |index| {
                    (&arg[..index], Some(&arg[index + 1..]))
                });
            if matches!(
                flag,
                b"-o" | b"--output" | b"-i" | b"--image" | b"-c" | b"--color" | b"-m" | b"--mode"
            ) {
                let Some(value) = inline.or_else(|| args.next()) else {
                    break;
                };
                let settings = if current == b"*" {
                    Some(&mut global)
                } else if output.is_some_and(|output| output.as_bytes() == current) {
                    Some(&mut specific)
                } else {
                    None
                };
                match flag {
                    b"-o" | b"--output" => current = value,
                    b"-i" | b"--image" => {
                        if let Some(settings) = settings {
                            *settings = Some(Some(PathBuf::from(OsStr::from_bytes(value))));
                        }
                    }
                    _ => {
                        if let Some(settings) = settings {
                            if settings.is_none() {
                                *settings = Some(None);
                            }
                        }
                    }
                }
            }
        }
        if let Some(image) = specific.or(global) {
            if matched.is_some() {
                return Ok(ExternalWallpaper::Unavailable);
            }
            matched = Some(image.and_then(|path| {
                if path.is_absolute() {
                    Some(path)
                } else {
                    process
                        .join("cwd")
                        .read_link()
                        .ok()
                        .map(|cwd| cwd.join(path))
                }
            }));
        }
    }
    Ok(match matched {
        Some(Some(path)) => ExternalWallpaper::Image(path),
        Some(None) => ExternalWallpaper::Unavailable,
        None => ExternalWallpaper::Absent,
    })
}

#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "PalobarWorkspaceWindow")]
struct DraggedWindow(WindowId);

#[derive(Clone, glib::Boxed)]
#[boxed_type(name = "PalobarLauncherApplication")]
pub(crate) struct DraggedApplication(pub gio::DesktopAppInfo);

fn edit_name(
    entry: &gtk::Entry,
    id: compositor::WorkspaceId,
    status: glib::WeakRef<gtk::Label>,
    app: glib::WeakRef<gtk::Application>,
) {
    use std::{cell::Cell, rc::Rc, time::Duration};

    let timer = Rc::new(RefCell::new(None::<glib::SourceId>));
    let pending = Rc::new(RefCell::new(None::<String>));
    let busy = Rc::new(Cell::new(false));
    let save = {
        let (timer, pending, busy) = (timer.clone(), pending.clone(), busy.clone());
        move || {
            if let Some(source) = timer.take() {
                source.remove();
            }
            if pending.borrow().is_none() || busy.replace(true) {
                return;
            }
            let (timer, pending, busy, status) =
                (timer.clone(), pending.clone(), busy.clone(), status.clone());
            let hold = app.upgrade().map(|app| app.hold());
            glib::spawn_future_local(async move {
                let _hold = hold;
                while timer.borrow().is_none() {
                    let Some(name) = pending.take() else { break };
                    let result = compositor::query(move |backend| {
                        backend.execute(Action::SetWorkspaceName(id, Some(name)))
                    })
                    .await;
                    if let Some(status) = status.upgrade() {
                        status.set_visible(result.is_err());
                        if let Err(error) = result {
                            status.set_text(&format!("Could not rename workspace. {error}"));
                        }
                    }
                }
                busy.set(false);
            });
        }
    };
    entry.connect_changed({
        let save = save.clone();
        let timer = timer.clone();
        move |entry| {
            if let Some(source) = timer.take() {
                source.remove();
            }
            let text = entry.text();
            let name = text.trim();
            pending.replace((!name.is_empty()).then(|| name.to_owned()));
            if !name.is_empty() {
                let (timer_callback, save) = (timer.clone(), save.clone());
                timer.replace(Some(glib::timeout_add_local_once(
                    Duration::from_millis(300),
                    move || {
                        timer_callback.take();
                        save();
                    },
                )));
            }
        }
    });
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave({
        let save = save.clone();
        move |_| save()
    });
    entry.add_controller(focus);
    entry.connect_activate({
        let save = save.clone();
        move |_| save()
    });
    entry.connect_unmap(move |_| save());
}

pub(crate) fn build(
    window: &gtk::ApplicationWindow,
    monitor: &gdk::Monitor,
    overview: bool,
) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let cards = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .max_content_width((monitor.geometry().width() - 64).clamp(160, 940))
        .propagate_natural_width(true)
        .halign(gtk::Align::Center)
        .child(&cards)
        .build();
    let status = gtk::Label::new(None);
    status.add_css_class("error");
    status.set_wrap(true);
    status.set_visible(false);
    section.append(&scroll);
    section.append(&status);
    section.set_visible(false);

    let wallpaper = std::rc::Rc::new(RefCell::new(
        WALLPAPER.with_borrow(|cache| cache.thumbnail.clone()),
    ));
    let backdrops = std::rc::Rc::new(RefCell::new(Vec::<glib::WeakRef<gtk::DrawingArea>>::new()));
    let output = monitor.connector().map(|name| name.to_string());
    let wallpaper_task = glib::spawn_future_local({
        let (wallpaper, backdrops) = (wallpaper.clone(), backdrops.clone());
        async move {
            let managed_pid = WALLPAPER.with_borrow(|cache| cache.managed_pid.clone());
            let external = gio::spawn_blocking(move || {
                external_wallpaper(output.as_deref(), managed_pid.as_deref())
            })
            .await
            .ok()
            .and_then(Result::ok);
            let thumbnail = match external {
                Some(ExternalWallpaper::Image(path)) => load_thumbnail(&path, None).await,
                Some(ExternalWallpaper::Unavailable) => None,
                _ => {
                    while WALLPAPER.with_borrow(|cache| cache.loading.is_some()) {
                        glib::timeout_future(std::time::Duration::from_millis(40)).await;
                    }
                    WALLPAPER.with_borrow(|cache| cache.thumbnail.clone())
                }
            };
            let available = thumbnail.is_some();
            wallpaper.replace(thumbnail);
            for backdrop in backdrops.borrow().iter().filter_map(glib::WeakRef::upgrade) {
                if let Some(preview) = backdrop.parent() {
                    if available {
                        preview.remove_css_class("wallpaper-unavailable");
                    } else {
                        preview.add_css_class("wallpaper-unavailable");
                    }
                }
                backdrop.queue_draw();
            }
        }
    });
    window.connect_unrealize(move |_| wallpaper_task.abort());

    let launcher = window.downgrade();
    let app = window
        .application()
        .as_ref()
        .map(gtk::Application::downgrade)
        .unwrap_or_default();
    let display = gtk::prelude::WidgetExt::display(window);
    let cached = RefCell::new(None);
    let rendering = std::cell::Cell::new(false);
    let weak_section = section.downgrade();
    let weak_cards = cards.downgrade();
    let weak_status = status.downgrade();
    let render = std::rc::Rc::new(move |state: &compositor::State, change| {
        if rendering.get() || matches!(change, Change::Overview) {
            return;
        }
        let (Some(section), Some(cards)) = (weak_section.upgrade(), weak_cards.upgrade()) else {
            return;
        };
        if launcher
            .upgrade()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .is_some_and(|widget| {
                widget.has_css_class("workspace-preview-name")
                    || widget
                        .parent()
                        .is_some_and(|parent| parent.has_css_class("workspace-preview-name"))
            })
        {
            return;
        }
        let workspaces = state.workspaces.clone();
        let windows: Vec<_> = state
            .windows
            .iter()
            .filter(|window| {
                workspaces
                    .iter()
                    .any(|workspace| window.workspace_id == Some(workspace.id))
            })
            .cloned()
            .collect();
        let snapshot = (workspaces, windows);
        if cached.borrow().as_ref() == Some(&snapshot) {
            return;
        }
        rendering.set(true);
        section.set_visible(!snapshot.0.is_empty());
        backdrops.borrow_mut().clear();
        while let Some(child) = cards.first_child() {
            cards.remove(&child);
        }
        let report = {
            let status = weak_status.clone();
            move |action, context: &'static str| {
                let status = status.clone();
                glib::spawn_future_local(async move {
                    let result = compositor::query(move |backend| backend.execute(action)).await;
                    if let Some(status) = status.upgrade() {
                        status.set_visible(result.is_err());
                        if let Err(error) = result {
                            status.set_text(&format!("{context} {error}"));
                        }
                    }
                });
            }
        };
        for workspace in &snapshot.0 {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 12);
            let name = gtk::Entry::builder()
                .text(
                    workspace
                        .name
                        .clone()
                        .unwrap_or_else(|| workspace.idx.to_string()),
                )
                .width_chars(12)
                .max_width_chars(16)
                .build();
            name.add_css_class("workspace-preview-name");
            name.set_halign(gtk::Align::Start);
            name.set_size_request(168, -1);
            name.set_hexpand(false);
            name.update_property(&[gtk::accessible::Property::Label("Workspace Name")]);
            name.set_tooltip_text(Some("Rename workspace · Changes are saved automatically"));
            let id = workspace.id;
            edit_name(&name, id, weak_status.clone(), app.clone());
            card.append(&name);

            let preview = gtk::Overlay::new();
            preview.add_css_class("workspace-preview");
            preview.set_overflow(gtk::Overflow::Hidden);
            if workspace.is_active {
                preview.add_css_class("active");
            }
            let focus_workspace = {
                let launcher = launcher.clone();
                let status = weak_status.clone();
                move || {
                    let (launcher, status) = (launcher.clone(), status.clone());
                    glib::spawn_future_local(async move {
                        let result = compositor::query(move |backend| {
                            backend.execute(Action::FocusWorkspace(id))?;
                            if overview {
                                backend.execute(Action::CloseOverview)?;
                            }
                            Ok(())
                        })
                        .await;
                        match result {
                            Ok(()) => {
                                if let Some(window) = launcher.upgrade() {
                                    window.close();
                                }
                            }
                            Err(error) => {
                                if let Some(status) = status.upgrade() {
                                    status.set_text(&format!("Could not switch workspace and return to the desktop. {error}"));
                                    status.set_visible(true);
                                }
                            }
                        }
                    });
                }
            };
            let focus = gtk::GestureClick::builder()
                .button(gdk::BUTTON_PRIMARY)
                .build();
            let focus_from_preview = focus_workspace.clone();
            focus.connect_released(move |_, _, _, _| focus_from_preview());
            preview.set_cursor_from_name(Some("pointer"));
            preview.add_controller(focus);

            let backdrop = gtk::DrawingArea::builder()
                .content_width(239)
                .content_height(166)
                .build();
            if wallpaper.borrow().is_none() {
                preview.add_css_class("wallpaper-unavailable");
            }
            backdrops.borrow_mut().push(backdrop.downgrade());
            backdrop.set_draw_func({
                let wallpaper = wallpaper.clone();
                move |_, context, width, height| {
                    if let Some((image, color)) = wallpaper.borrow().as_ref() {
                        context.set_source_rgba(
                            color.red().into(),
                            color.green().into(),
                            color.blue().into(),
                            1.0,
                        );
                        let _ = context.paint();
                        image.draw(context, width, height, "fill", 1.0);
                    }
                }
            });
            preview.set_child(Some(&backdrop));
            let icons = gtk::FlowBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .max_children_per_line(5)
                .valign(gtk::Align::Start)
                .build();
            for window in snapshot
                .1
                .iter()
                .filter(|window| window.workspace_id == Some(id))
            {
                let icon = crate::workspace_dialog::window_icon(window, &display);
                icon.set_pixel_size(22);
                let tile = gtk::Button::builder().child(&icon).build();
                tile.add_css_class("workspace-preview-icon");
                tile.set_tooltip_text(window.title.as_deref().or(window.app_id.as_deref()));
                let focus_from_tile = focus_workspace.clone();
                tile.connect_clicked(move |_| focus_from_tile());
                tile.set_cursor_from_name(Some("grab"));
                let drag = gtk::DragSource::builder()
                    .actions(gdk::DragAction::MOVE)
                    .build();
                drag.set_content(Some(&gdk::ContentProvider::for_value(
                    &DraggedWindow(window.id).to_value(),
                )));
                let icon = icon.downgrade();
                drag.connect_drag_begin(move |drag, _| {
                    if let Some(paintable) = icon
                        .upgrade()
                        .map(|icon| gtk::WidgetPaintable::new(Some(&icon)))
                    {
                        drag.set_icon(Some(&paintable), 11, 11);
                    }
                });
                tile.add_controller(drag);
                icons.insert(&tile, -1);
            }
            let icon_scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .child(&icons)
                .build();
            preview.add_overlay(&icon_scroll);
            let drop = gtk::DropTarget::new(DraggedWindow::static_type(), gdk::DragAction::MOVE);
            let move_report = report.clone();
            drop.connect_drop(move |_, value, _, _| {
                let Ok(DraggedWindow(window)) = value.get::<DraggedWindow>() else {
                    return false;
                };
                move_report(
                    Action::MoveWindowToWorkspace(window, id),
                    "Could not move window.",
                );
                true
            });
            preview.add_controller(drop);
            let launch =
                gtk::DropTarget::new(DraggedApplication::static_type(), gdk::DragAction::COPY);
            let launcher = launcher.clone();
            let status = weak_status.clone();
            launch.connect_drop(move |_, value, _, _| {
                let Ok(DraggedApplication(app)) = value.get::<DraggedApplication>() else {
                    return false;
                };
                let (launcher, status) = (launcher.clone(), status.clone());
                glib::spawn_future_local(async move {
                    let result = async {
                        compositor::query(move |backend| {
                            backend.execute(Action::FocusWorkspace(id))
                        })
                        .await
                        .map_err(|error| error.to_string())?;
                        let window = launcher.upgrade().ok_or("Launcher closed.")?;
                        let context =
                            gtk::prelude::WidgetExt::display(&window).app_launch_context();
                        app.launch(&[], Some(&context))
                            .map_err(|error| error.to_string())
                    }
                    .await;
                    if let Some(status) = status.upgrade() {
                        status.set_visible(result.is_err());
                        if let Err(error) = result {
                            status.set_text(&format!("Could not launch application. {error}"));
                        }
                    }
                });
                true
            });
            preview.add_controller(launch);
            card.append(&preview);
            cards.append(&card);
        }
        cached.replace(Some(snapshot));
        rendering.set(false);
    });
    compositor::observe(window, {
        let render = render.clone();
        move |state, change| render(state, change)
    });
    let live = std::rc::Rc::downgrade(&compositor::live());
    window.connect_focus_widget_notify(move |_| {
        if let Some(live) = live.upgrade() {
            live.with_state(|state| render(state, Change::Initial));
        }
    });
    section
}
