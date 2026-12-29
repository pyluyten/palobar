#[path = "launcher/search.rs"]
mod search_view;

use crate::dock::{self, ApplicationsButton};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::rc::Rc;

const ACTION: &str = "launcher-command";
const OVERVIEW_CLASS: &str = "overview-launcher";
const APP_ID: &str = "io.Palobar.Launcher";

thread_local! {
    static FOCUSED_REQUEST_PENDING: Cell<bool> = const { Cell::new(false) };
}

fn debug(message: std::fmt::Arguments<'_>) {
    if std::env::var_os("PALOBAR_DEBUG_LAUNCHER").is_some() {
        eprintln!("[launcher pid={}] {message}", std::process::id());
    }
}

struct App {
    id: String,
    name: String,
    icon: Option<String>,
    description: Option<String>,
    folded: String,
    terms: Vec<String>,
}

fn installed_apps() -> Vec<App> {
    let mut apps: Vec<_> = gio::AppInfo::all()
        .into_iter()
        .filter(|app| app.should_show())
        .filter_map(|app| {
            let desktop = app.downcast::<gio::DesktopAppInfo>().ok()?;
            let id = desktop.id()?;
            let name = desktop.display_name();
            let mut terms = vec![
                id.to_lowercase(),
                desktop.executable().to_string_lossy().to_lowercase(),
            ];
            terms.extend(
                desktop
                    .keywords()
                    .into_iter()
                    .map(|value| value.to_lowercase()),
            );
            terms.extend(desktop.generic_name().map(|value| value.to_lowercase()));
            terms.extend(desktop.description().map(|value| value.to_lowercase()));
            Some(App {
                id: id.into(),
                folded: name.to_lowercase(),
                name: name.into(),
                icon: desktop
                    .icon()
                    .and_then(|icon| icon.to_string())
                    .map(Into::into),
                description: desktop.description().map(Into::into),
                terms,
            })
        })
        .collect();
    apps.sort_by(|a, b| a.folded.cmp(&b.folded).then_with(|| a.id.cmp(&b.id)));
    apps
}

type CatalogTarget = (std::rc::Weak<Launcher>, glib::WeakRef<gtk::Entry>);

#[derive(Default)]
struct Catalog {
    apps: Option<Rc<[App]>>,
    targets: Vec<CatalogTarget>,
    loading: bool,
    invalidated: bool,
    monitor: Option<gio::AppInfoMonitor>,
}

thread_local! {
    static CATALOG: RefCell<Catalog> = RefCell::default();
}

fn load_catalog(launcher: &Rc<Launcher>, entry: &gtk::Entry) {
    let start = CATALOG.with_borrow_mut(|catalog| {
        if catalog.monitor.is_none() {
            let monitor = gio::AppInfoMonitor::get();
            monitor.connect_changed(|_| {
                CATALOG.with_borrow_mut(|catalog| {
                    catalog.apps = None;
                    catalog.invalidated = catalog.loading;
                });
            });
            catalog.monitor = Some(monitor);
        }
        if let Some(apps) = &catalog.apps {
            launcher.set_apps(apps.clone(), &entry.text());
            return false;
        }
        catalog
            .targets
            .retain(|(launcher, _)| launcher.strong_count() != 0);
        catalog
            .targets
            .push((Rc::downgrade(launcher), entry.downgrade()));
        !std::mem::replace(&mut catalog.loading, true)
    });
    if start {
        glib::spawn_future_local(async {
            loop {
                let result = gio::spawn_blocking(installed_apps).await;
                let delivery = CATALOG.with_borrow_mut(|catalog| {
                    if std::mem::take(&mut catalog.invalidated) && !catalog.targets.is_empty() {
                        return None;
                    }
                    catalog.loading = false;
                    let apps: Option<Rc<[App]>> = result.ok().map(Rc::from);
                    catalog.apps = apps.clone();
                    Some((
                        apps.unwrap_or_default(),
                        std::mem::take(&mut catalog.targets),
                    ))
                });
                if let Some((apps, targets)) = delivery {
                    for (launcher, entry) in targets {
                        if let (Some(launcher), Some(entry)) = (launcher.upgrade(), entry.upgrade())
                        {
                            launcher.set_apps(apps.clone(), &entry.text());
                        }
                    }
                    break;
                }
            }
        });
    }
}

fn score(text: &str, query: &str) -> Option<usize> {
    if text == query {
        return Some(0);
    }
    if text.starts_with(query) {
        return Some(1);
    }
    if text
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(query))
    {
        return Some(2);
    }
    if text.contains(query) {
        return Some(3);
    }
    let mut remaining = query.chars();
    let mut next = remaining.next()?;
    for c in text.chars() {
        if c == next {
            match remaining.next() {
                Some(ch) => next = ch,
                None => return Some(5),
            }
        }
    }
    None
}

fn search(apps: &[App], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    if words.is_empty() {
        return (0..apps.len()).collect();
    }
    let mut matches: Vec<_> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| {
            let mut rank = 0;
            for word in &words {
                let name = score(&app.folded, word);
                let term = app
                    .terms
                    .iter()
                    .filter_map(|text| score(text, word))
                    .filter(|score| *score < 5)
                    .min()
                    .map(|score| score + 6);
                rank += name.or(term)?;
            }
            let phrase = score(&app.folded, &query).unwrap_or(7);
            Some((phrase, rank, index))
        })
        .collect();
    matches.sort_unstable();
    matches.into_iter().map(|(_, _, index)| index).collect()
}

struct Tile {
    child: gtk::FlowBoxChild,
    icon: gtk::Image,
    label: gtk::Label,
    index: Cell<Option<usize>>,
}

struct Grid {
    root: gtk::FlowBox,
    tiles: Vec<Tile>,
}

impl Grid {
    fn new(columns: u32, size: usize, icon_size: i32) -> Self {
        let root = gtk::FlowBox::builder()
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Center)
            .homogeneous(true)
            .min_children_per_line(columns)
            .max_children_per_line(columns)
            .row_spacing(12)
            .column_spacing(12)
            .selection_mode(gtk::SelectionMode::Single)
            .activate_on_single_click(true)
            .build();
        root.add_css_class("launcher-grid");
        let mut tiles = Vec::with_capacity(size);
        for _ in 0..size {
            let icon = gtk::Image::builder().pixel_size(icon_size).build();
            let label = gtk::Label::builder()
                .max_width_chars(13)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            label.add_css_class("launcher-tile-label");
            let tile = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(8)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();
            tile.append(&icon);
            tile.append(&label);
            let child = gtk::FlowBoxChild::builder()
                .child(&tile)
                .visible(false)
                .build();
            child.add_css_class("launcher-flow-child");
            root.insert(&child, -1);
            tiles.push(Tile {
                child,
                icon,
                label,
                index: Cell::new(None),
            });
        }
        Self { root, tiles }
    }
}

struct Launcher {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    apps: RefCell<Option<Rc<[App]>>>,
    icon_theme: gtk::IconTheme,
    scale: i32,
    icon_size: i32,
    grids: [Grid; 2],
    stack: gtk::Stack,
    dots: gtk::Box,
    previous: gtk::Button,
    next: gtk::Button,
    empty: gtk::Label,
    results: RefCell<Vec<usize>>,
    current_page: Cell<usize>,
    active_grid: Cell<usize>,
    pending_filter: Cell<Option<glib::SourceId>>,
    content_stack: gtk::Stack,
    search_view: Rc<search_view::SearchView>,
}

impl Launcher {
    fn launch(&self, index: usize) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let context = gtk::prelude::WidgetExt::display(&window).app_launch_context();
        let apps = self.apps.borrow();
        let Some(app) = apps.as_deref().and_then(|apps| apps.get(index)) else {
            return;
        };
        let Some(desktop) = gio::DesktopAppInfo::new(&app.id) else {
            return;
        };
        match desktop.launch(&[], Some(&context)) {
            Ok(()) => window.close(),
            Err(error) => eprintln!("[launcher] Could not launch {}: {error}", app.name),
        }
    }

    fn fill(&self) {
        let grid = &self.grids[self.active_grid.get()];
        let apps = self.apps.borrow();
        let results = self.results.borrow();
        let start = self.current_page.get() * grid.tiles.len();
        grid.root.unselect_all();
        for (slot, tile) in grid.tiles.iter().enumerate() {
            let index = results.get(start + slot).copied();
            if tile.index.replace(index) == index {
                continue;
            }
            if let Some(app) = index.and_then(|index| apps.as_deref()?.get(index)) {
                let icon = app
                    .icon
                    .as_deref()
                    .and_then(|icon| gio::Icon::for_string(icon).ok())
                    .unwrap_or_else(|| gio::ThemedIcon::new("application-x-executable").upcast());
                let paintable = self.icon_theme.lookup_by_gicon(
                    &icon,
                    self.icon_size,
                    self.scale,
                    tile.icon.direction(),
                    gtk::IconLookupFlags::empty(),
                );
                tile.icon.set_paintable(Some(&paintable));
                tile.label.set_text(&app.name);
                let tooltip = app.description.as_deref();
                tile.child.set_tooltip_text(tooltip.or(Some(&app.name)));
            } else {
                tile.icon.clear();
                tile.label.set_text("");
                tile.child.set_tooltip_text(None);
            }
            tile.child.set_visible(index.is_some());
        }
        if let Some(first) = grid.tiles.first().filter(|tile| tile.index.get().is_some()) {
            grid.root.select_child(&first.child);
        }
        self.empty.set_visible(apps.is_some() && results.is_empty());
    }

    fn update_pages(self: &Rc<Self>) {
        let count = self
            .results
            .borrow()
            .len()
            .div_ceil(self.grids[0].tiles.len());
        let pagination_opacity = if count > 1 { 1.0 } else { 0.0 };
        self.previous.set_opacity(pagination_opacity);
        self.next.set_opacity(pagination_opacity);
        self.previous.set_sensitive(self.current_page.get() > 0);
        self.next.set_sensitive(self.current_page.get() + 1 < count);
        self.dots.set_opacity(pagination_opacity);
        self.dots.set_sensitive(count > 1);
        let mut children = self.dots.first_child();
        for page in 0..count.max(1) {
            let button = match children.and_downcast::<gtk::Button>() {
                Some(button) => {
                    children = button.next_sibling();
                    button
                }
                None => {
                    children = None;
                    let button = gtk::Button::new();
                    button.add_css_class("launcher-dot");
                    button.set_tooltip_text(Some(&format!("Page {}", page + 1)));
                    let weak = Rc::downgrade(self);
                    button.connect_clicked(move |_| {
                        if let Some(launcher) = weak.upgrade() {
                            launcher.go(page);
                        }
                    });
                    self.dots.append(&button);
                    button
                }
            };
            if page == self.current_page.get() {
                button.add_css_class("active");
            } else {
                button.remove_css_class("active");
            }
        }
        while let Some(child) = children {
            children = child.next_sibling();
            self.dots.remove(&child);
        }
    }

    fn go(self: &Rc<Self>, page: usize) -> bool {
        let current = self.current_page.get();
        if page == current
            || page
                >= self
                    .results
                    .borrow()
                    .len()
                    .div_ceil(self.grids[0].tiles.len())
        {
            return false;
        }
        let active = 1 - self.active_grid.get();
        self.active_grid.set(active);
        self.current_page.set(page);
        self.fill();
        let direction = if page > current {
            gtk::StackTransitionType::SlideLeft
        } else {
            gtk::StackTransitionType::SlideRight
        };
        self.stack
            .set_visible_child_full(if active == 0 { "first" } else { "second" }, direction);
        self.update_pages();
        true
    }

    fn step(self: &Rc<Self>, forward: bool) -> bool {
        if forward {
            self.go(self.current_page.get() + 1)
        } else {
            self.current_page
                .get()
                .checked_sub(1)
                .is_some_and(|page| self.go(page))
        }
    }

    fn cancel_filter(&self) -> bool {
        if let Some(source) = self.pending_filter.take() {
            source.remove();
            true
        } else {
            false
        }
    }

    fn schedule_filter(self: &Rc<Self>, text: String) {
        self.cancel_filter();
        self.search_view.set_query(&text);
        self.content_stack
            .set_visible_child_name(if self.search_view.active() {
                "search"
            } else {
                "applications"
            });
        let weak = Rc::downgrade(self);
        let source =
            glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || {
                if let Some(launcher) = weak.upgrade() {
                    launcher.pending_filter.take();
                    launcher.filter(&text);
                }
            });
        self.pending_filter.set(Some(source));
    }

    fn set_apps(self: &Rc<Self>, apps: Rc<[App]>, text: &str) {
        self.cancel_filter();
        self.apps.replace(Some(apps));
        self.filter(text);
    }

    fn filter(self: &Rc<Self>, text: &str) {
        let results = self
            .apps
            .borrow()
            .as_deref()
            .map_or_else(Vec::new, |apps| search(apps, text));
        self.results.replace(results);
        self.current_page.set(0);
        if self.search_view.active() {
            self.empty.set_visible(false);
            let apps = self.apps.borrow();
            self.search_view
                .set_apps(apps.as_deref().unwrap_or_default(), &self.results.borrow());
        } else {
            self.fill();
            self.update_pages();
        }
    }

    fn bind_grid(self: &Rc<Self>, grid_index: usize) {
        let grid = &self.grids[grid_index];
        let weak = Rc::downgrade(self);
        grid.root.connect_child_activated(move |_, child| {
            let Some(launcher) = weak.upgrade() else {
                return;
            };
            if let Some(index) = launcher.grids[grid_index]
                .tiles
                .get(child.index() as usize)
                .and_then(|tile| tile.index.get())
            {
                launcher.launch(index);
            }
        });
        for (slot, tile) in grid.tiles.iter().enumerate() {
            let drag = gtk::DragSource::builder()
                .actions(gdk::DragAction::COPY)
                .build();
            let weak = Rc::downgrade(self);
            drag.connect_prepare(move |_, _, _| {
                let launcher = weak.upgrade()?;
                let index = launcher.grids[grid_index].tiles[slot].index.get()?;
                let apps = launcher.apps.borrow();
                let app = apps.as_deref()?.get(index)?;
                let desktop = gio::DesktopAppInfo::new(&app.id)?;
                Some(gdk::ContentProvider::new_union(&[
                    gdk::ContentProvider::for_value(&app.id.as_str().to_value()),
                    gdk::ContentProvider::for_value(
                        &crate::workspace_preview::DraggedApplication(desktop).to_value(),
                    ),
                ]))
            });
            let icon = tile.icon.downgrade();
            drag.connect_drag_begin(move |drag, _| {
                if let Some(icon) = icon.upgrade() {
                    drag.set_icon(Some(&gtk::WidgetPaintable::new(Some(&icon))), 27, 27);
                }
            });
            drag.connect_drag_end(|drag, _, _| drag.set_icon(gdk::Paintable::NONE, 0, 0));
            tile.child.add_controller(drag);
        }
    }
}

fn arrow(icon: &str, tooltip: &str) -> gtk::Button {
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(22);
    let button = gtk::Button::builder()
        .child(&image)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("launcher-nav-btn");
    button
}

pub(crate) fn corner_ripple(origin: &'static str, right: bool, bottom: bool) -> gtk::DrawingArea {
    const SIZE: i32 = 184;
    const DURATION_US: i64 = 1_450_000;
    let started = Rc::new(Cell::new(None::<i64>));
    let drawn = Rc::new(Cell::new(false));
    let timer_started = Rc::new(Cell::new(false));
    let ripple = gtk::DrawingArea::builder()
        .content_width(SIZE)
        .content_height(SIZE)
        .halign(if right {
            gtk::Align::End
        } else {
            gtk::Align::Start
        })
        .valign(if bottom {
            gtk::Align::End
        } else {
            gtk::Align::Start
        })
        .can_target(false)
        .build();
    ripple.set_overflow(gtk::Overflow::Hidden);
    let draw_started = started.clone();
    let draw_drawn = drawn.clone();
    ripple.set_draw_func(move |_, context, width, height| {
        let Some(started) = draw_started.get() else {
            return;
        };
        let elapsed = glib::monotonic_time() - started;
        if !draw_drawn.replace(true) && std::env::var_os("PALOBAR_DEBUG_RIPPLES").is_some() {
            eprintln!("[palobar ripple:{origin}] first draw: {width}x{height}, t={elapsed}us");
        }
        let scale = f64::from(width.min(height)) / f64::from(SIZE);
        context.translate(
            if right { f64::from(width) } else { 0.0 },
            if bottom { f64::from(height) } else { 0.0 },
        );
        context.scale(
            if right { -scale } else { scale },
            if bottom { -scale } else { scale },
        );
        for (delay, duration, start_scale, start_opacity, final_scale) in [
            (0_i64, 830_i64, 0.25_f64, 1.0_f64, 1.5_f64),
            (50, 1000, 0.0, 0.7, 1.25),
            (350, 1000, 0.0, 0.3, 1.0),
        ] {
            let progress =
                ((elapsed - delay * 1000) as f64 / (duration * 1000) as f64).clamp(0.0, 1.0);
            if elapsed < delay * 1000 || progress >= 1.0 {
                continue;
            }
            let eased_scale = progress * (2.0 - progress);
            let current_scale = start_scale + (final_scale - start_scale) * eased_scale;
            let opacity = start_opacity * (1.0 - progress).powi(2);
            let radius = 92.0 * current_scale;
            context.set_line_width((18.0 * current_scale).max(1.0));
            context.set_source_rgba(0.9, 0.93, 0.98, opacity * 0.58);
            context.arc(0.0, 0.0, radius, 0.0, std::f64::consts::TAU);
            let _ = context.stroke();
        }
    });
    ripple.connect_map({
        let started = started.clone();
        let timer_started = timer_started.clone();
        let weak = ripple.downgrade();
        move |ripple| {
            if timer_started.replace(true) {
                return;
            }
            let now = glib::monotonic_time();
            started.set(Some(now));
            if std::env::var_os("PALOBAR_DEBUG_RIPPLES").is_some() {
                eprintln!("[palobar ripple:{origin}] mapped; animation started");
            }
            ripple.queue_draw();
            let started = started.clone();
            let weak = weak.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
                let Some(ripple) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let Some(started) = started.get() else {
                    return glib::ControlFlow::Break;
                };
                if glib::monotonic_time() - started >= DURATION_US {
                    ripple.queue_draw();
                    if std::env::var_os("PALOBAR_DEBUG_RIPPLES").is_some() {
                        eprintln!("[palobar ripple:{origin}] animation finished");
                    }
                    return glib::ControlFlow::Break;
                }
                ripple.queue_draw();
                glib::ControlFlow::Continue
            });
        }
    });
    ripple.connect_unmap(move |ripple| {
        if std::env::var_os("PALOBAR_DEBUG_RIPPLES").is_some() {
            eprintln!(
                "[palobar ripple:{origin}] unmapped; visible={}",
                ripple.is_visible()
            );
        }
    });
    ripple
}

pub fn build(app: &gtk::Application, monitor: &gdk::Monitor, query: &str, overview: bool) {
    build_launcher(app, monitor, query, overview, false);
}

fn reserve_dock_space(
    launcher: &gtk::ApplicationWindow,
    monitor: &gdk::Monitor,
    dock: &gtk::Box,
    standalone: Option<&gtk::Window>,
    bottom_margin: i32,
) {
    // A fullscreen layer surface cannot reserve just the bottom edge.
    let reservation = gtk::Window::builder()
        .default_width(1)
        .default_height(1)
        .opacity(0.0)
        .build();
    reservation.init_layer_shell();
    reservation.set_namespace(Some("launcher-dock-reservation"));
    reservation.set_monitor(Some(monitor));
    // Keep the reservation on the panel layer, separate from the overlay dock.
    reservation.set_layer(Layer::Top);
    reservation.set_anchor(Edge::Bottom, true);
    reservation.set_keyboard_mode(KeyboardMode::None);
    reservation.connect_realize(|window| {
        if let Some(surface) = window.surface() {
            surface.set_input_region(&gtk::cairo::Region::create());
        }
    });
    reservation.connect_map(|window| {
        debug(format_args!(
            "reservation surface mapped: output={:?} zone={}",
            window.monitor().and_then(|monitor| monitor.connector()),
            window.exclusive_zone()
        ));
    });

    debug(format_args!(
        "reservation requested: output={:?} standalone={:?}",
        monitor.connector(),
        standalone.map(|window| (
            window.is_mapped(),
            window.monitor().and_then(|monitor| monitor.connector()),
            window.height(),
            window.exclusive_zone(),
        ))
    ));
    let initial_height = standalone
        .map(|window| window.height())
        .filter(|height| *height > 0)
        .unwrap_or(118);
    let reserved_height = Cell::new(initial_height);
    reservation.set_exclusive_zone(initial_height + bottom_margin);
    launcher.connect_map({
        let reservation = reservation.clone();
        let standalone = standalone.map(|window| window.downgrade());
        move |_| {
            if let Some(window) = standalone.as_ref().and_then(glib::WeakRef::upgrade) {
                window.set_visible(false);
                debug(format_args!("standalone dock hidden for the launcher"));
            }
            reservation.present();
        }
    });
    launcher.connect_unmap({
        let reservation = reservation.clone();
        let standalone = standalone.map(|window| window.downgrade());
        move |_| {
            reservation.set_visible(false);
            if let Some(window) = standalone.as_ref().and_then(glib::WeakRef::upgrade) {
                if window.application().is_some() {
                    window.set_visible(true);
                }
            }
            debug(format_args!("launcher unmapped; dock reservation released"));
        }
    });
    launcher.connect_destroy({
        let reservation = reservation.clone();
        move |_| reservation.destroy()
    });
    let dock = dock.downgrade();
    launcher.connect_realize(move |launcher| {
        let Some(clock) = launcher.frame_clock() else {
            return;
        };
        let dock = dock.clone();
        let reservation = reservation.clone();
        let reserved_height = reserved_height.clone();
        let handler = clock.connect_local("layout", true, move |_| {
            if let Some(dock) = dock.upgrade().filter(|dock| dock.is_mapped()) {
                let height = dock.height();
                if height > 0 && reserved_height.replace(height) != height {
                    reservation.set_exclusive_zone(height + bottom_margin);
                }
            }
            None
        });
        let handler = RefCell::new(Some(handler));
        launcher.connect_unrealize(move |_| {
            if let Some(handler) = handler.take() {
                clock.disconnect(handler);
            }
        });
    });
}

fn build_launcher(
    app: &gtk::Application,
    monitor: &gdk::Monitor,
    query: &str,
    overview: bool,
    hot_corner: bool,
) {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Applications")
        .build();
    window.add_css_class("launcher-window");
    if overview {
        window.add_css_class(OVERVIEW_CLASS);
    }
    window.init_layer_shell();
    window.set_namespace(Some("activities-launcher"));
    window.set_monitor(Some(monitor));
    window.set_layer(Layer::Overlay);
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::Exclusive);
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }

    let geometry = monitor.geometry();
    let columns = ((geometry.width() - 100) / 108).clamp(3, 8) as u32;
    let rows = ((geometry.height() - 230) / 120).clamp(1, 3) as usize;
    let icon_size = if geometry.width() < 1000 { 64 } else { 81 };
    let grids = std::array::from_fn(|_| Grid::new(columns, columns as usize * rows, icon_size));
    let stack = gtk::Stack::builder()
        .transition_duration(220)
        .hexpand(true)
        .vexpand(true)
        .build();
    stack.add_named(&grids[0].root, Some("first"));
    stack.add_named(&grids[1].root, Some("second"));
    let previous = arrow("go-previous-symbolic", "Previous Page");
    let next = arrow("go-next-symbolic", "Next Page");
    let dots = gtk::Box::builder()
        .spacing(8)
        .halign(gtk::Align::Center)
        .build();
    let empty = gtk::Label::builder()
        .label("No Applications Found")
        .visible(false)
        .build();
    empty.add_css_class("launcher-empty");
    let content_stack = gtk::Stack::builder()
        .hexpand(true)
        .vexpand(true)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    let search_view = search_view::SearchView::new();
    search_view.root.set_halign(gtk::Align::Center);
    search_view
        .root
        .set_width_request(820.min(geometry.width() - 36));
    let launcher = Rc::new(Launcher {
        window: window.downgrade(),
        apps: RefCell::default(),
        icon_theme: gtk::IconTheme::for_display(&monitor.display()),
        scale: monitor.scale_factor(),
        icon_size,
        grids,
        stack,
        dots,
        next,
        previous,
        empty,
        results: RefCell::default(),
        current_page: Cell::default(),
        active_grid: Cell::default(),
        pending_filter: Cell::default(),
        content_stack,
        search_view,
    });
    launcher.search_view.bind(&launcher);
    launcher.bind_grid(0);
    launcher.bind_grid(1);

    let search = gtk::Entry::builder()
        .placeholder_text("Type to search")
        .primary_icon_name("system-search-symbolic")
        .text(query)
        .halign(gtk::Align::Center)
        .width_request(400.min(geometry.width() - 48))
        .build();
    search.add_css_class("launcher-search");
    let weak = Rc::downgrade(&launcher);
    search.connect_changed(move |entry| {
        if let Some(launcher) = weak.upgrade() {
            launcher.schedule_filter(entry.text().to_string());
        }
    });
    let weak = Rc::downgrade(&launcher);
    search.connect_activate(move |entry| {
        if let Some(launcher) = weak.upgrade() {
            if launcher.cancel_filter() {
                launcher.filter(&entry.text());
            }
            if launcher.search_view.active() {
                launcher.search_view.activate_selected(&launcher);
            } else if let Some(&index) = launcher.results.borrow().first() {
                launcher.launch(index);
            }
        }
    });
    for (button, forward) in [(&launcher.previous, false), (&launcher.next, true)] {
        let weak = Rc::downgrade(&launcher);
        button.connect_clicked(move |_| {
            if let Some(launcher) = weak.upgrade() {
                launcher.step(forward);
            }
        });
    }
    let grid_row = gtk::Box::builder()
        .spacing(12)
        .vexpand(true)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    grid_row.append(&launcher.previous);
    grid_row.append(&launcher.stack);
    grid_row.append(&launcher.next);
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let last_scroll = Cell::new(0);
    let weak = Rc::downgrade(&launcher);
    scroll.connect_scroll(move |_, dx, dy| {
        let now = glib::monotonic_time();
        let delta = if dx.abs() > dy.abs() { dx } else { dy };
        if delta.abs() > 0.2
            && now - last_scroll.get() >= 220_000
            && weak
                .upgrade()
                .is_some_and(|launcher| launcher.step(delta > 0.0))
        {
            last_scroll.set(now);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    grid_row.add_controller(scroll);

    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Fill)
        .margin_top(42)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .width_request(1020.min(geometry.width() - 36))
        .build();
    let standalone = dock::standalone(app)
        .filter(|window| window.is_mapped() && window.monitor().as_ref() == Some(monitor));
    let mode = if standalone.is_some() {
        dock::Mode::Standalone
    } else {
        dock::Mode::Overview
    };
    let dock = dock::widget(&window, ApplicationsButton::Hide, mode);
    dock.set_halign(gtk::Align::Center);
    container.append(&search);
    let workspaces = gtk::Box::new(gtk::Orientation::Vertical, 0);
    workspaces.set_margin_top(8);
    workspaces.set_visible(false);
    container.append(&workspaces);
    if let Some(action) = app.lookup_action(crate::workspace_preview::SETTINGS_ACTION) {
        let preview = Rc::new(RefCell::new(None::<crate::workspace_preview::Preview>));
        let refresh = {
            let (window, workspaces, monitor, preview) = (
                window.downgrade(),
                workspaces.downgrade(),
                monitor.clone(),
                preview.clone(),
            );
            move |action: &gio::Action| {
                let (Some(window), Some(workspaces)) = (window.upgrade(), workspaces.upgrade())
                else {
                    return;
                };
                let enabled = action
                    .state()
                    .and_then(|state| state.get::<bool>())
                    .unwrap_or(false);
                if enabled && preview.borrow().is_none() {
                    let view = crate::workspace_preview::build(&window, &monitor, overview);
                    workspaces.append(&view.widget);
                    workspaces.set_visible(true);
                    preview.replace(Some(view));
                } else if !enabled {
                    if let Some(view) = preview.take() {
                        workspaces.remove(&view.widget);
                    }
                    workspaces.set_visible(false);
                }
            }
        };
        refresh(&action);
        let handler = RefCell::new(Some(action.connect_state_notify(refresh)));
        window.connect_unrealize(move |_| {
            if let Some(handler) = handler.take() {
                action.disconnect(handler);
            }
            preview.take();
        });
    }
    container.append(&launcher.empty);
    launcher.search_view.set_query(query);
    launcher.filter(query);
    load_catalog(&launcher, &search);
    let animated_grid = crate::animation::slide_up(&grid_row, gtk::Align::Center);
    animated_grid.set_vexpand(false);
    animated_grid.set_valign(gtk::Align::Center);
    let app_pages = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::End)
        .spacing(16)
        .margin_bottom(56)
        .vexpand(true)
        .build();
    app_pages.append(&animated_grid);
    app_pages.append(&launcher.dots);
    launcher
        .content_stack
        .add_named(&app_pages, Some("applications"));
    launcher
        .content_stack
        .add_named(&launcher.search_view.root, Some("search"));
    launcher
        .content_stack
        .set_visible_child_name(if launcher.search_view.active() {
            "search"
        } else {
            "applications"
        });
    container.append(&launcher.content_stack);
    container.append(&dock);
    reserve_dock_space(
        &window,
        monitor,
        &dock,
        standalone.as_ref(),
        container.margin_bottom(),
    );
    if hot_corner {
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&container));
        overlay.add_overlay(&corner_ripple("hot-corner", false, false));
        window.set_child(Some(&overlay));
    } else {
        window.set_child(Some(&container));
    }
    crate::input_region::track(
        &window,
        &[
            search.upcast_ref(),
            workspaces.upcast_ref(),
            grid_row.upcast_ref(),
            launcher.dots.upcast_ref(),
            launcher.search_view.root.upcast_ref(),
            dock.upcast_ref(),
        ],
    );

    let click = gtk::GestureClick::new();
    let weak = window.downgrade();
    let weak_container = container.downgrade();
    click.connect_released(move |_, _, x, y| {
        if let Some(window) = weak.upgrade() {
            let picked = window.pick(x, y, gtk::PickFlags::DEFAULT);
            if picked.as_ref() == Some(window.upcast_ref())
                || picked == weak_container.upgrade().map(|box_| box_.upcast())
            {
                window.close();
            }
        }
    });
    window.add_controller(click);

    window.connect_unrealize({
        let weak = Rc::downgrade(&launcher);
        move |_| {
            if let Some(launcher) = weak.upgrade() {
                launcher.cancel_filter();
                launcher.search_view.cancel();
            }
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let search_ref = search.downgrade();
    keys.connect_key_pressed(move |controller, key, _, modifiers| {
        use gdk::{Key, ModifierType};
        if key == Key::Escape {
            if let Some(window) = launcher.window.upgrade() {
                window.close();
            }
            return glib::Propagation::Stop;
        }
        if modifiers.intersects(
            ModifierType::SHIFT_MASK
                | ModifierType::CONTROL_MASK
                | ModifierType::ALT_MASK
                | ModifierType::SUPER_MASK
                | ModifierType::META_MASK
                | ModifierType::HYPER_MASK,
        ) {
            return glib::Propagation::Proceed;
        }

        let (Some(window), Some(search)) = (launcher.window.upgrade(), search_ref.upgrade()) else {
            return glib::Propagation::Proceed;
        };
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        let in_search = focus.as_ref().is_some_and(|widget| {
            widget == search.upcast_ref::<gtk::Widget>() || widget.is_ancestor(&search)
        });
        if launcher.search_view.active() {
            launcher
                .search_view
                .note_timestamp(controller.current_event_time());
            let list = &launcher.search_view.list;
            let in_results = focus.as_ref().is_some_and(|widget| {
                widget == list.upcast_ref::<gtk::Widget>() || widget.is_ancestor(list)
            });
            if in_search
                && matches!(
                    key,
                    Key::Up
                        | Key::KP_Up
                        | Key::Down
                        | Key::KP_Down
                        | Key::Page_Up
                        | Key::KP_Page_Up
                        | Key::Page_Down
                        | Key::KP_Page_Down
                )
            {
                if launcher.cancel_filter() {
                    launcher.filter(&search.text());
                }
                if launcher.search_view.focus_results(matches!(
                    key,
                    Key::Up | Key::KP_Up | Key::Page_Up | Key::KP_Page_Up
                )) {
                    return glib::Propagation::Stop;
                }
            }
            if in_results
                && (key == Key::BackSpace
                    || key
                        .to_unicode()
                        .is_some_and(|character| !character.is_control()))
            {
                search.grab_focus();
                controller.forward(&search);
                return glib::Propagation::Stop;
            }
            // GTK handles selection, activation and scrolling in the result list.
            return glib::Propagation::Proceed;
        }
        let grid = &launcher.grids[launcher.active_grid.get()];
        let in_grid = focus
            .as_ref()
            .is_some_and(|widget| widget.is_ancestor(&grid.root));
        if !in_search && !in_grid && focus.is_some_and(|widget| widget.is::<gtk::Editable>()) {
            return glib::Propagation::Proceed;
        }

        if !matches!(
            key,
            Key::Left
                | Key::KP_Left
                | Key::Right
                | Key::KP_Right
                | Key::Up
                | Key::KP_Up
                | Key::Down
                | Key::KP_Down
                | Key::Page_Up
                | Key::KP_Page_Up
                | Key::Page_Down
                | Key::KP_Page_Down
        ) {
            return glib::Propagation::Proceed;
        }
        if launcher.cancel_filter() {
            launcher.filter(&search.text());
        }
        let grid = &launcher.grids[launcher.active_grid.get()];
        let current = if in_grid {
            grid.root
                .selected_children()
                .first()
                .map(|child| child.index() as usize)
        } else {
            None
        };
        let columns = columns as usize;
        let target = match key {
            Key::Page_Up | Key::KP_Page_Up | Key::Page_Down | Key::KP_Page_Down => {
                if !launcher.step(matches!(key, Key::Page_Down | Key::KP_Page_Down)) {
                    return glib::Propagation::Stop;
                }
                Some(0)
            }
            _ if current.is_none() => Some(0),
            Key::Left | Key::KP_Left => current
                .filter(|index| index % columns != 0)
                .map(|index| index - 1),
            Key::Right | Key::KP_Right => current
                .filter(|index| (index + 1) % columns != 0)
                .map(|index| index + 1),
            Key::Up | Key::KP_Up => current.and_then(|index| index.checked_sub(columns)),
            Key::Down | Key::KP_Down => current.map(|index| index + columns),
            _ => None,
        };
        let grid = &launcher.grids[launcher.active_grid.get()];
        if let Some(tile) = target
            .and_then(|index| grid.tiles.get(index))
            .filter(|tile| tile.index.get().is_some())
        {
            grid.root.select_child(&tile.child);
            tile.child.grab_focus();
        }
        glib::Propagation::Stop
    });
    window.add_controller(keys);
    glib::spawn_future_local(close_panel_popups());
    window.present();
    search.grab_focus();
    search.set_position(-1);
}

async fn close_panel_popups() {
    if let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await {
        let panel_id = crate::bar::APP_ID;
        let path = format!("/{}", panel_id.replace('.', "/"));
        let parameters = (
            "close-popups",
            Vec::<glib::Variant>::new(),
            HashMap::<String, glib::Variant>::new(),
        );
        let _ = bus
            .call_future(
                Some(panel_id),
                &path,
                "org.gtk.Actions",
                "Activate",
                Some(&parameters.to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                1000,
            )
            .await;
    }
}

pub fn launch(dock: &gtk::ApplicationWindow) -> Result<(), String> {
    if let Some(app) = dock.application().filter(|app| app.has_action(ACTION)) {
        if let Some(launcher) = window(&app) {
            launcher.close();
            return Ok(());
        }
        if let Some(monitor) = dock.monitor() {
            build(&app, &monitor, "", false);
            return Ok(());
        }
    }

    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    gio::Subprocess::newv(
        &[
            exe.as_os_str(),
            OsStr::new("toggle"),
            OsStr::new("launcher"),
        ],
        gio::SubprocessFlags::NONE,
    )
    .map(drop)
    .map_err(|error| error.to_string())
}

pub fn install_style(display: &gdk::Display) {
    crate::style::install_accent(display);
    dock::install_style(display);
    crate::style::install(display, "overview.css", include_str!("css/overview.css"));
}

pub fn window(app: &gtk::Application) -> Option<gtk::Window> {
    app.windows()
        .into_iter()
        .find(|window| window.has_css_class("launcher-window"))
}

pub fn close_overview_launcher(app: &gtk::Application) {
    if let Some(window) = window(app).filter(|window| window.has_css_class(OVERVIEW_CLASS)) {
        window.close();
    }
}

fn request(app: &gtk::Application, mode: &str, index: u32, query: &str) -> glib::ExitCode {
    debug(format_args!(
        "request mode={mode:?} monitor_index={index} query={query:?}"
    ));
    if let Some(window) = window(app) {
        debug(format_args!(
            "existing launcher found; visible={}",
            window.is_visible()
        ));
        if mode != "open-launcher" {
            window.close();
            debug(format_args!("closed existing launcher"));
        }
        return glib::ExitCode::SUCCESS;
    }
    if mode == "close-launcher" {
        return glib::ExitCode::SUCCESS;
    }
    if mode == "toggle-launcher" && index == u32::MAX {
        debug(format_args!(
            "no explicit monitor; resolving focused workspace output"
        ));
        request_focused(app, query);
        return glib::ExitCode::SUCCESS;
    }
    let Some(display) = gdk::Display::default() else {
        return glib::ExitCode::FAILURE;
    };
    let monitors = display.monitors();
    debug(format_args!("display has {} monitors", monitors.n_items()));
    if let Some(monitor) = monitors
        .item(index)
        .or_else(|| monitors.item(0))
        .and_downcast::<gdk::Monitor>()
    {
        debug(format_args!(
            "using indexed monitor connector={:?}",
            monitor.connector()
        ));
        build(app, &monitor, query, mode == "open-launcher");
        glib::ExitCode::SUCCESS
    } else {
        glib::ExitCode::FAILURE
    }
}

fn request_focused(app: &gtk::Application, query: &str) {
    if FOCUSED_REQUEST_PENDING.with(|pending| pending.replace(true)) {
        debug(format_args!(
            "focused-output request already pending; ignoring duplicate"
        ));
        return;
    }
    let hold = app.hold();
    let app = app.downgrade();
    let query = query.to_owned();
    glib::spawn_future_local(async move {
        let focused = crate::compositor::query(|backend| {
            backend.workspaces().map(|workspaces| {
                workspaces
                    .into_iter()
                    .find(|workspace| workspace.is_focused)
                    .map(|workspace| {
                        (
                            workspace.id,
                            workspace.idx,
                            workspace.name,
                            workspace.output,
                        )
                    })
            })
        })
        .await;
        let output = match focused {
            Ok(Some((id, idx, name, output))) => {
                debug(format_args!(
                    "focused workspace id={id} idx={idx} name={name:?} output={output:?}"
                ));
                output
            }
            Ok(None) => {
                debug(format_args!("compositor returned no focused workspace"));
                None
            }
            Err(error) => {
                debug(format_args!("focused workspace query failed: {error}"));
                None
            }
        };
        if let Some(app) = app.upgrade() {
            if window(&app).is_none() {
                let matched_monitor = output.as_deref().and_then(|output| {
                    let display = gdk::Display::default()?;
                    let monitors = display.monitors();
                    (0..monitors.n_items())
                        .filter_map(|index| monitors.item(index).and_downcast::<gdk::Monitor>())
                        .find(|monitor| monitor.connector().as_deref() == Some(output))
                });
                if let Some(output) = output.as_deref() {
                    debug(format_args!(
                        "matching GDK monitor for output {output:?}: {}",
                        matched_monitor.is_some()
                    ));
                }
                let used_fallback = matched_monitor.is_none();
                let monitor = matched_monitor.or_else(|| {
                    gdk::Display::default()?
                        .monitors()
                        .item(0)
                        .and_downcast::<gdk::Monitor>()
                });
                if let Some(monitor) = monitor {
                    debug(format_args!(
                        "showing launcher on connector={:?} geometry={:?} used_fallback={used_fallback}",
                        monitor.connector(),
                        monitor.geometry()
                    ));
                    build(&app, &monitor, &query, false);
                } else {
                    debug(format_args!("no GDK monitor available; launcher not shown"));
                }
            } else {
                debug(format_args!(
                    "launcher opened while resolving output; skipped duplicate"
                ));
            }
        } else {
            debug(format_args!(
                "application was closed before output resolution finished"
            ));
        }
        FOCUSED_REQUEST_PENDING.with(|pending| pending.set(false));
        drop(hold);
    });
}

pub(crate) fn open_from_hot_corner(app: &gtk::Application, monitor: &gdk::Monitor) {
    if window(app).is_none() {
        build_launcher(app, monitor, "", false, true);
    }
}

pub fn register_panel_action(app: &gtk::Application) {
    let weak = app.downgrade();
    let action = gio::SimpleAction::new(
        ACTION,
        Some(glib::VariantTy::new("(sus)").expect("launcher action signature")),
    );
    action.connect_activate(move |_, parameter| {
        if let (Some(app), Some((mode, monitor, query))) = (
            weak.upgrade(),
            parameter.and_then(|parameter| parameter.get::<(String, u32, String)>()),
        ) {
            debug(format_args!(
                "D-Bus action mode={mode:?} monitor_index={monitor} query={query:?}"
            ));
            request(&app, &mode, monitor, &query);
        } else {
            debug(format_args!(
                "D-Bus launcher action had invalid or unavailable parameters"
            ));
        }
    });
    app.add_action(&action);
}

fn arguments(args: &[OsString]) -> (&str, u32, &str) {
    let mode = args
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or("toggle-launcher");
    let monitor = args
        .get(1)
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(u32::MAX);
    let query = args
        .get(2)
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.strip_prefix("query="))
        .unwrap_or_default();
    (mode, monitor, query)
}

pub fn run(args: &[OsString]) -> glib::ExitCode {
    let (mode, monitor, query) = arguments(args);
    debug(format_args!(
        "run args={args:?}; parsed mode={mode:?} monitor_index={monitor} query={query:?}"
    ));
    if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        let panel_id = crate::bar::APP_ID;
        let path = format!("/{}", panel_id.replace('.', "/"));
        let parameters = (
            ACTION,
            vec![arguments(args).to_variant()],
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
            debug(format_args!(
                "launcher request delivered to panel over D-Bus"
            ));
            return glib::ExitCode::SUCCESS;
        }
        debug(format_args!(
            "panel D-Bus request unavailable; starting standalone launcher"
        ));
    }
    crate::style::prepare();
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.connect_startup(|app| {
        crate::workspace_preview::watch_config(app);
        if let Some(display) = gdk::Display::default() {
            install_style(&display);
        }
    });
    app.connect_command_line(|app, command| {
        let args = command.arguments();
        let (mode, monitor, query) = arguments(&args[1..]);
        request(app, mode, monitor, query)
    });
    let argv: Vec<_> = std::iter::once("palobar".into())
        .chain(args.iter().map(|arg| arg.to_string_lossy()))
        .collect();
    app.run_with_args(&argv)
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn ranks_exact_and_prefix_matches_ahead_of_fuzzy_matches() {
        assert_eq!(score("terminal", "terminal"), Some(0));
        assert_eq!(score("terminal emulator", "term"), Some(1));
        assert_eq!(score("gnome terminal", "term"), Some(2));
        assert_eq!(score("xterminal", "term"), Some(3));
        assert_eq!(score("terminal", "tml"), Some(5));
        assert_eq!(score("terminal", "xyz"), None);
    }
}
