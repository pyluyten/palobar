use super::{App, Launcher};
use crate::search_provider::{self, Hit, Provider};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

const PROVIDER_LIMIT: usize = 5;

#[derive(Clone, PartialEq, Eq)]
enum Key {
    App(String),
    Provider(String, String),
}

#[derive(Clone)]
enum Action {
    App {
        index: usize,
        id: String,
        icon: Option<String>,
    },
    External {
        provider: Provider,
        hit: Hit,
        terms: Vec<String>,
    },
}

#[derive(Clone)]
struct Item {
    action: Action,
    title: String,
    description: Option<String>,
    header: Option<(String, Option<String>)>,
}

impl Item {
    fn key(&self) -> Key {
        match &self.action {
            Action::App { id, .. } => Key::App(id.clone()),
            Action::External { provider, hit, .. } => {
                Key::Provider(provider.desktop_id.clone(), hit.id.clone())
            }
        }
    }

    fn set_icon(&self, image: &gtk::Image) {
        match &self.action {
            Action::App { icon, .. } => {
                set_icon(image, icon.as_deref(), "application-x-executable")
            }
            Action::External { provider, hit, .. } => {
                if !hit.icon.as_ref().is_some_and(|icon| icon.set_image(image)) {
                    set_icon(image, provider.icon.as_deref(), "system-search-symbolic");
                }
            }
        }
    }
}

fn set_icon(image: &gtk::Image, icon: Option<&str>, fallback: &str) {
    if let Some(icon) = icon.and_then(|icon| gio::Icon::for_string(icon).ok()) {
        image.set_from_gicon(&icon);
    } else {
        image.set_icon_name(Some(fallback));
    }
}

fn text_label(class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .hexpand(true)
        .build();
    label.add_css_class(class);
    label
}

fn factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("launcher-result-header");
        let header_icon = gtk::Image::builder().pixel_size(22).build();
        header.append(&header_icon);
        header.append(&text_label("launcher-result-heading"));
        root.append(&header);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.add_css_class("launcher-result-row");
        let icon = gtk::Image::builder().pixel_size(36).build();
        row.append(&icon);
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 3);
        detail.set_hexpand(true);
        detail.append(&text_label("launcher-result-title"));
        detail.append(&text_label("launcher-result-description"));
        row.append(&detail);
        root.append(&row);
        item.set_child(Some(&root));
        let drag = gtk::DragSource::builder()
            .actions(gdk::DragAction::COPY)
            .build();
        let weak = item.downgrade();
        drag.connect_prepare(move |_, _, _| {
            let item = weak
                .upgrade()?
                .item()?
                .downcast::<glib::BoxedAnyObject>()
                .ok()?;
            let item = item.borrow::<Item>();
            let Action::App { id, .. } = &item.action else {
                return None;
            };
            let desktop = gio::DesktopAppInfo::new(id)?;
            Some(gdk::ContentProvider::new_union(&[
                gdk::ContentProvider::for_value(&id.as_str().to_value()),
                gdk::ContentProvider::for_value(
                    &crate::workspace_preview::DraggedApplication(desktop).to_value(),
                ),
            ]))
        });
        let weak_icon = icon.downgrade();
        drag.connect_drag_begin(move |drag, _| {
            if let Some(icon) = weak_icon.upgrade() {
                drag.set_icon(Some(&gtk::WidgetPaintable::new(Some(&icon))), 18, 18);
            }
        });
        drag.connect_drag_end(|drag, _, _| drag.set_icon(gdk::Paintable::NONE, 0, 0));
        row.add_controller(drag);
    });
    factory.connect_bind(|_, item| {
        let data = item.item().and_downcast::<glib::BoxedAnyObject>().unwrap();
        let data = data.borrow::<Item>();
        let root = item.child().and_downcast::<gtk::Box>().unwrap();
        let header = root.first_child().and_downcast::<gtk::Box>().unwrap();
        let header_icon = header.first_child().and_downcast::<gtk::Image>().unwrap();
        let header_label = header.last_child().and_downcast::<gtk::Label>().unwrap();
        header.set_visible(data.header.is_some());
        if let Some((name, icon)) = &data.header {
            set_icon(&header_icon, icon.as_deref(), "view-app-grid-symbolic");
            header_label.set_text(name);
        }
        let row = root.last_child().and_downcast::<gtk::Box>().unwrap();
        let icon = row.first_child().and_downcast::<gtk::Image>().unwrap();
        data.set_icon(&icon);
        let detail = row.last_child().and_downcast::<gtk::Box>().unwrap();
        let title = detail.first_child().and_downcast::<gtk::Label>().unwrap();
        title.set_text(&data.title);
        title.set_tooltip_text(Some(&data.title));
        let description = detail.last_child().and_downcast::<gtk::Label>().unwrap();
        let text = data.description.as_deref().unwrap_or_default();
        description.set_text(text.lines().next().unwrap_or_default());
        description.set_visible(!text.is_empty());
        description.set_tooltip_text((!text.is_empty()).then_some(text));
    });
    factory
}

pub(super) struct SearchView {
    pub(super) root: gtk::Box,
    pub(super) list: gtk::ListView,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    status: gtk::Label,
    terms: RefCell<Vec<String>>,
    apps: RefCell<Vec<Item>>,
    providers: RefCell<Option<Vec<Provider>>>,
    hits: RefCell<HashMap<String, Vec<Hit>>>,
    previous: RefCell<HashMap<String, (Vec<String>, Vec<String>)>>,
    pending: Cell<usize>,
    searching: Cell<bool>,
    failures: Cell<usize>,
    generation: Cell<u64>,
    debounce: Cell<Option<glib::SourceId>>,
    tasks: RefCell<Vec<glib::JoinHandle<()>>>,
    activating: Cell<bool>,
    timestamp: Cell<u32>,
}

impl SearchView {
    pub(super) fn new() -> Rc<Self> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(store.clone()));
        selection.set_autoselect(true);
        let list = gtk::ListView::new(Some(selection.clone()), Some(factory()));
        list.set_single_click_activate(true);
        list.add_css_class("launcher-results");
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        scroll.add_css_class("launcher-results-scroll");
        let status = text_label("launcher-result-status");
        status.set_halign(gtk::Align::Center);
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .vexpand(true)
            .build();
        root.append(&scroll);
        root.append(&status);
        let view = Rc::new(Self {
            root,
            list,
            store,
            selection,
            status,
            terms: RefCell::default(),
            apps: RefCell::default(),
            providers: RefCell::default(),
            hits: RefCell::default(),
            previous: RefCell::default(),
            pending: Cell::default(),
            searching: Cell::default(),
            failures: Cell::default(),
            generation: Cell::default(),
            debounce: Cell::default(),
            tasks: RefCell::default(),
            activating: Cell::default(),
            timestamp: Cell::default(),
        });
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&view);
        click.connect_pressed(move |gesture, _, _, _| {
            if let Some(view) = weak.upgrade() {
                view.timestamp.set(gesture.current_event_time());
            }
        });
        view.list.add_controller(click);
        view
    }

    pub(super) fn bind(self: &Rc<Self>, launcher: &Rc<Launcher>) {
        let weak = Rc::downgrade(self);
        let launcher = Rc::downgrade(launcher);
        self.list.connect_activate(move |_, position| {
            if let (Some(view), Some(launcher)) = (weak.upgrade(), launcher.upgrade()) {
                view.activate(position, &launcher, view.timestamp.get());
            }
        });
    }

    pub(super) fn active(&self) -> bool {
        !self.terms.borrow().is_empty()
    }

    pub(super) fn cancel(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(source) = self.debounce.take() {
            source.remove();
        }
        for task in self.tasks.borrow_mut().drain(..) {
            task.abort();
        }
    }

    pub(super) fn set_query(self: &Rc<Self>, text: &str) {
        let terms: Vec<_> = text.split_whitespace().map(str::to_owned).collect();
        if *self.terms.borrow() == terms {
            return;
        }
        self.cancel();
        if !search_provider::is_refinement(&self.terms.borrow(), &terms) {
            self.previous.borrow_mut().clear();
        }
        self.terms.replace(terms.clone());
        self.apps.borrow_mut().clear();
        self.hits.borrow_mut().clear();
        self.pending.set(0);
        self.failures.set(0);
        self.searching.set(!terms.is_empty());
        self.render();
        if terms.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        let generation = self.generation.get();
        self.debounce.set(Some(glib::timeout_add_local_once(
            Duration::from_millis(300),
            move || {
                if let Some(view) = weak.upgrade() {
                    view.debounce.take();
                    if view.generation.get() == generation {
                        view.query(terms, generation);
                    }
                }
            },
        )));
    }

    fn query(self: &Rc<Self>, terms: Vec<String>, generation: u64) {
        let weak = Rc::downgrade(self);
        let cached = self.providers.borrow().clone();
        let task = glib::spawn_future_local(async move {
            let providers = match cached {
                Some(providers) => Ok(providers),
                None => gio::spawn_blocking(search_provider::configured_providers)
                    .await
                    .map_err(|_| "Could not discover search providers.".to_owned())
                    .and_then(|result| result)
                    .map(|providers| {
                        providers
                            .into_iter()
                            .filter(|entry| entry.enabled)
                            .map(|entry| entry.provider)
                            .collect()
                    }),
            };
            let Some(view) = weak.upgrade() else { return };
            if view.generation.get() != generation {
                return;
            }
            let providers = match providers {
                Ok(providers) => providers,
                Err(error) => {
                    super::debug(format_args!("{error}"));
                    view.searching.set(false);
                    view.failures.set(1);
                    view.render();
                    return;
                }
            };
            view.providers.replace(Some(providers.clone()));
            if providers.is_empty() {
                view.searching.set(false);
                view.render();
                return;
            }
            drop(view);
            let bus = gio::bus_get_future(gio::BusType::Session).await;
            let Some(view) = weak.upgrade() else { return };
            if view.generation.get() != generation {
                return;
            }
            let bus = match bus {
                Ok(bus) => bus,
                Err(error) => {
                    super::debug(format_args!("search session bus: {error}"));
                    view.searching.set(false);
                    view.failures.set(1);
                    view.render();
                    return;
                }
            };
            view.pending.set(providers.len());
            for provider in providers {
                let previous = view
                    .previous
                    .borrow()
                    .get(&provider.desktop_id)
                    .cloned()
                    .filter(|(old, _)| search_provider::is_refinement(old, &terms))
                    .map(|(_, ids)| ids);
                let (weak, bus, terms) = (weak.clone(), bus.clone(), terms.clone());
                let task = glib::spawn_future_local(async move {
                    let report = search_provider::search_provider(
                        provider,
                        bus,
                        terms.clone(),
                        previous,
                        PROVIDER_LIMIT,
                    )
                    .await;
                    let Some(view) = weak.upgrade() else { return };
                    if view.generation.get() != generation {
                        return;
                    }
                    if let Some(error) = &report.error {
                        super::debug(format_args!(
                            "search provider {}: {error}",
                            report.provider.desktop_id
                        ));
                        view.failures.set(view.failures.get() + 1);
                    }
                    let id = report.provider.desktop_id;
                    if let Some(ids) = report.returned_ids {
                        view.previous.borrow_mut().insert(id.clone(), (terms, ids));
                    }
                    view.hits.borrow_mut().insert(id, report.hits);
                    view.pending.set(view.pending.get().saturating_sub(1));
                    if view.pending.get() == 0 {
                        view.searching.set(false);
                    }
                    view.render();
                });
                view.tasks.borrow_mut().push(task);
            }
        });
        self.tasks.borrow_mut().push(task);
    }

    pub(super) fn set_apps(&self, apps: &[App], indices: &[usize]) {
        let items = indices
            .iter()
            .filter_map(|&index| apps.get(index).map(|app| (index, app)))
            .enumerate()
            .map(|(position, (index, app))| Item {
                title: app.name.clone(),
                description: app.description.clone(),
                action: Action::App {
                    index,
                    id: app.id.clone(),
                    icon: app.icon.clone(),
                },
                header: (position == 0)
                    .then(|| ("Applications".into(), Some("view-app-grid-symbolic".into()))),
            })
            .collect();
        self.apps.replace(items);
        self.render();
    }

    fn render(&self) {
        let focused = self
            .list
            .root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .is_some_and(|widget| {
                &widget == self.list.upcast_ref::<gtk::Widget>() || widget.is_ancestor(&self.list)
            });
        let selected = self
            .selection
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|item| item.borrow::<Item>().key());
        let mut items = self.apps.borrow().clone();
        let terms = self.terms.borrow();
        if let Some(providers) = self.providers.borrow().as_ref() {
            let hits = self.hits.borrow();
            for provider in providers {
                if let Some(results) = hits.get(&provider.desktop_id) {
                    let total = self
                        .previous
                        .borrow()
                        .get(&provider.desktop_id)
                        .map_or(results.len(), |(_, ids)| ids.len());
                    let heading = if total > results.len() {
                        format!("{} · {} of {total} results", provider.name, results.len())
                    } else {
                        provider.name.clone()
                    };
                    items.extend(results.iter().enumerate().map(|(index, hit)| Item {
                        title: hit.name.clone(),
                        description: hit.description.clone(),
                        header: (index == 0).then(|| (heading.clone(), provider.icon.clone())),
                        action: Action::External {
                            provider: provider.clone(),
                            hit: hit.clone(),
                            terms: terms.clone(),
                        },
                    }));
                }
            }
        }
        let position = selected
            .and_then(|selected| items.iter().position(|item| item.key() == selected))
            .unwrap_or(0);
        let count = items.len();
        let objects: Vec<_> = items.into_iter().map(glib::BoxedAnyObject::new).collect();
        self.store.splice(0, self.store.n_items(), &objects);
        if count > 0 {
            self.selection.set_selected(position as u32);
            if focused {
                self.list.grab_focus();
            }
        }
        let message = if self.searching.get() {
            "Searching…".to_owned()
        } else if count == 0 && self.failures.get() > 0 {
            "No results found · Some search providers are unavailable".into()
        } else if count == 0 {
            "No results found".into()
        } else if self.failures.get() > 0 {
            "Some search providers are unavailable".into()
        } else {
            String::new()
        };
        self.status.set_text(&message);
        self.status.set_visible(!message.is_empty());
    }

    pub(super) fn focus_results(&self, last: bool) -> bool {
        let count = self.store.n_items();
        if count == 0 {
            return false;
        }
        self.selection
            .set_selected(if last { count - 1 } else { 0 });
        self.list.grab_focus();
        true
    }

    pub(super) fn note_timestamp(&self, timestamp: u32) {
        self.timestamp.set(timestamp);
    }

    pub(super) fn activate_selected(self: &Rc<Self>, launcher: &Rc<Launcher>) {
        self.activate(self.selection.selected(), launcher, self.timestamp.get());
    }

    fn activate(self: &Rc<Self>, position: u32, launcher: &Rc<Launcher>, timestamp: u32) {
        let Some(item) = self
            .store
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            return;
        };
        let action = item.borrow::<Item>().action.clone();
        match action {
            Action::App { index, .. } => launcher.launch(index),
            Action::External {
                provider,
                hit,
                terms,
            } => {
                if self.activating.replace(true) {
                    return;
                }
                let window = launcher.window.clone();
                // Copy immediately on the explicit activation, even if the application closes the launcher.
                if let (Some(window), Some(text)) =
                    (window.upgrade(), hit.clipboard_text.as_deref())
                {
                    gtk::prelude::WidgetExt::display(&window)
                        .clipboard()
                        .set_text(text);
                }
                let view = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let result = match gio::bus_get_future(gio::BusType::Session).await {
                        Ok(bus) => {
                            provider
                                .activate_result(&bus, &hit.id, &terms, timestamp)
                                .await
                        }
                        Err(error) => Err(error.to_string()),
                    };
                    if let Some(view) = view.upgrade() {
                        view.activating.set(false);
                    }
                    if let Some(window) = window.upgrade() {
                        match result {
                            Ok(()) => window.close(),
                            Err(error) => {
                                if let Some(view) = view.upgrade() {
                                    view.status
                                        .set_text(&format!("Could not activate result: {error}"));
                                    view.status.set_visible(true);
                                }
                            }
                        }
                    }
                });
            }
        }
    }
}

impl Drop for SearchView {
    fn drop(&mut self) {
        self.cancel();
    }
}
