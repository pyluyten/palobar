use super::label;
use crate::online_accounts::{self, CalendarStatus};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

enum Action {
    Load,
    Add(String, String, String),
    Enable(String, bool),
    Color(String, String),
    Sync(String),
    Remove(String),
}

impl Action {
    fn execute(self) -> Result<String, String> {
        match self {
            Self::Load => Ok(String::new()),
            Self::Add(name, url, color) => {
                online_accounts::add(name, url, color)?;
                Ok("Calendar added. It will synchronize automatically, or select Sync to download now.".into())
            }
            Self::Enable(id, enabled) => {
                online_accounts::set_enabled(&id, enabled)?;
                Ok(String::new())
            }
            Self::Color(id, color) => {
                online_accounts::set_color(&id, color)?;
                Ok(String::new())
            }
            Self::Sync(id) => match online_accounts::sync(&id)? {
                online_accounts::SyncResult::Updated(count) => Ok(format!(
                    "Calendar synchronized. {count} event entries downloaded."
                )),
                online_accounts::SyncResult::NotModified => {
                    Ok("Calendar synchronized. No changes.".into())
                }
            },
            Self::Remove(id) => {
                online_accounts::remove(&id)?;
                Ok("Calendar removed.".into())
            }
        }
    }
}

struct Page {
    controls: glib::WeakRef<gtk::Box>,
    list: glib::WeakRef<gtk::Box>,
    status: glib::WeakRef<gtk::Label>,
    dependencies: glib::WeakRef<gtk::Label>,
    name: glib::WeakRef<gtk::Entry>,
    url: glib::WeakRef<gtk::PasswordEntry>,
    entries: RefCell<Option<Vec<CalendarStatus>>>,
    generation: Cell<u64>,
}

impl Page {
    fn run(self: &Rc<Self>, action: Action) {
        let Some(controls) = self.controls.upgrade() else {
            return;
        };
        if !controls.is_sensitive() {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        controls.set_sensitive(false);
        if let Some(status) = self.status.upgrade() {
            status.set_text("Working…");
        }
        let add = matches!(&action, Action::Add(..));
        let page = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let result = action.execute();
                let entries = online_accounts::load();
                let missing: Vec<_> = ["secret-tool", "curl"]
                    .into_iter()
                    .filter(|program| glib::find_program_in_path(program).is_none())
                    .collect();
                (result, entries, missing)
            })
            .await;
            if let Some(controls) = page.controls.upgrade() {
                controls.set_sensitive(true);
            }
            let Some(status) = page.status.upgrade() else {
                return;
            };
            let Ok((result, entries, missing)) = result else {
                status.set_text("Calendar operation failed.");
                return;
            };
            if let Some(dependencies) = page.dependencies.upgrade() {
                dependencies.set_visible(!missing.is_empty());
                dependencies.set_text(&format!("Missing runtime tools: {}. Install libsecret for secret-tool and curl for calendar downloads.", missing.join(", ")));
            }
            if add && result.is_ok() {
                if let Some(name) = page.name.upgrade() {
                    name.set_text("");
                }
                if let Some(url) = page.url.upgrade() {
                    url.set_text("");
                }
            }
            match entries {
                Ok(entries) => {
                    // Restore controls after a rejected edit, even when persisted values are unchanged.
                    page.entries.replace(None);
                    page.render(entries);
                }
                Err(error) => {
                    status.set_text(&format!("Could not load calendars. {error}"));
                    return;
                }
            }
            status.set_text(&result.unwrap_or_else(|error| error));
        });
    }

    async fn refresh(self: &Rc<Self>) {
        let Some(controls) = self.controls.upgrade() else {
            return;
        };
        if !controls.is_sensitive() {
            return;
        }
        let generation = self.generation.get();
        let result = gio::spawn_blocking(online_accounts::load).await;
        if self.generation.get() == generation && controls.is_sensitive() {
            if let Ok(Ok(entries)) = result {
                self.render(entries);
            }
        }
    }

    fn render(self: &Rc<Self>, entries: Vec<CalendarStatus>) {
        if self.entries.borrow().as_ref() == Some(&entries) {
            return;
        }
        self.entries.replace(Some(entries.clone()));
        let Some(list) = self.list.upgrade() else {
            return;
        };
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        if entries.is_empty() {
            list.append(&label("No calendar accounts added.", "prefs-muted"));
            return;
        }
        for entry in entries {
            let calendar = entry.calendar;
            let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
            card.add_css_class("prefs-group");
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("prefs-row");
            let color = color_button(&calendar.color);
            row.append(&color);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 3);
            info.set_hexpand(true);
            info.append(&label(&calendar.name, "prefs-row-title"));
            let sync_status = entry.last_sync.map_or_else(
                || "Not synchronized yet".into(),
                |date| format!("Last synchronized: {date}"),
            );
            info.append(&label(&sync_status, "prefs-muted"));
            for (name, value) in [("ETag", entry.etag), ("Last-Modified", entry.last_modified)] {
                if let Some(value) = value {
                    let metadata = label(&format!("{name}: {value}"), "prefs-muted");
                    metadata.set_selectable(true);
                    metadata.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                    info.append(&metadata);
                }
            }
            row.append(&info);
            let enabled = gtk::Switch::builder()
                .active(calendar.enabled)
                .valign(gtk::Align::Center)
                .build();
            enabled.update_property(&[gtk::accessible::Property::Label("Enable calendar")]);
            row.append(&enabled);
            card.append(&row);
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            actions.set_halign(gtk::Align::End);
            actions.add_css_class("prefs-row");
            actions.add_css_class("last");
            let sync = gtk::Button::with_label("Sync");
            sync.set_sensitive(calendar.enabled);
            let remove = gtk::Button::with_label("Remove");
            remove.add_css_class("destructive-action");
            actions.append(&sync);
            actions.append(&remove);
            card.append(&actions);
            list.append(&card);

            let page = self.clone();
            let id = calendar.id.clone();
            color.connect_color_set(move |button| {
                page.run(Action::Color(id.clone(), color_string(button)))
            });
            let page = self.clone();
            let id = calendar.id.clone();
            enabled.connect_active_notify(move |toggle| {
                page.run(Action::Enable(id.clone(), toggle.is_active()))
            });
            let page = self.clone();
            let id = calendar.id.clone();
            sync.connect_clicked(move |_| page.run(Action::Sync(id.clone())));
            let page = self.clone();
            let id = calendar.id;
            remove.connect_clicked(move |_| page.run(Action::Remove(id.clone())));
        }
    }
}

fn color_button(value: &str) -> gtk::ColorButton {
    let color = gdk::RGBA::parse(value).unwrap_or_else(|_| gdk::RGBA::new(0.20, 0.50, 0.86, 1.0));
    let button = gtk::ColorButton::with_rgba(&color);
    button.set_use_alpha(false);
    button.set_title("Calendar Color");
    button.update_property(&[gtk::accessible::Property::Label("Calendar color")]);
    button
}

fn color_string(button: &gtk::ColorButton) -> String {
    let color = button.rgba();
    let [red, green, blue] =
        [color.red(), color.green(), color.blue()].map(|value| (value * 255.0).round() as u8);
    format!("#{red:02x}{green:02x}{blue:02x}")
}

pub(super) fn build() -> gtk::ScrolledWindow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("prefs-page-body");
    content.append(&label("Calendars", "prefs-group-title"));
    content.append(&label("Subscribe to read-only online calendars using an iCalendar (ICS) URL. Enabled calendars synchronize every 30 minutes. Private URLs are stored in your password keyring.", "prefs-muted"));
    let dependencies = label("", "prefs-muted");
    dependencies.set_visible(false);
    content.append(&dependencies);
    let status = label("", "prefs-muted");
    content.append(&status);
    let controls = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    controls.append(&list);
    controls.append(&label("Add Calendar", "prefs-group-title"));
    let form = gtk::Box::new(gtk::Orientation::Vertical, 8);
    form.add_css_class("prefs-group");
    let name = gtk::Entry::builder()
        .placeholder_text("Calendar name")
        .hexpand(true)
        .build();
    name.update_property(&[gtk::accessible::Property::Label("Calendar name")]);
    let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    name_row.add_css_class("prefs-row");
    name_row.append(&name);
    let color = color_button("#3584e4");
    name_row.append(&color);
    form.append(&name_row);
    let url = gtk::PasswordEntry::builder()
        .placeholder_text("Private ICS URL")
        .show_peek_icon(true)
        .hexpand(true)
        .build();
    url.update_property(&[gtk::accessible::Property::Label("Private ICS URL")]);
    let url_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    url_row.add_css_class("prefs-row");
    url_row.append(&url);
    form.append(&url_row);
    let add = gtk::Button::with_label("Add Calendar");
    add.set_halign(gtk::Align::End);
    add.add_css_class("suggested-action");
    let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    add_row.set_halign(gtk::Align::End);
    add_row.add_css_class("prefs-row");
    add_row.add_css_class("last");
    add_row.append(&add);
    form.append(&add_row);
    controls.append(&form);
    content.append(&controls);
    let page = Rc::new(Page {
        controls: controls.downgrade(),
        list: list.downgrade(),
        status: status.downgrade(),
        dependencies: dependencies.downgrade(),
        name: name.downgrade(),
        url: url.downgrade(),
        entries: RefCell::new(None),
        generation: Cell::new(0),
    });
    add.connect_clicked({
        let page = page.clone();
        move |_| {
            page.run(Action::Add(
                name.text().to_string(),
                url.text().to_string(),
                color_string(&color),
            ))
        }
    });
    let refresh_task = Rc::new(RefCell::new(None::<glib::JoinHandle<()>>));
    content.connect_map({
        let refresh_task = refresh_task.clone();
        move |_| {
            page.run(Action::Load);
            let page = Rc::downgrade(&page);
            refresh_task.replace(Some(glib::spawn_future_local(async move {
                loop {
                    glib::timeout_future(Duration::from_secs(5)).await;
                    let Some(page) = page.upgrade() else { break };
                    page.refresh().await;
                }
            })));
        }
    });
    content.connect_unmap(move |_| {
        if let Some(task) = refresh_task.borrow_mut().take() {
            task.abort();
        }
    });
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build()
}
