use super::events::{self, MonthEvents};
use chrono::{Datelike, Days, Local, Months, NaiveDate};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Month {
    grid: gtk::Grid,
    title: gtk::Label,
    agenda_title: gtk::Label,
    agenda: gtk::Box,
    shown: Cell<NaiveDate>,
    selected: Cell<NaiveDate>,
    events: RefCell<Option<Result<MonthEvents, String>>>,
    request: Cell<u64>,
}

impl Month {
    fn first_day(&self) -> NaiveDate {
        let month = self.shown.get();
        month
            .checked_sub_days(Days::new(month.weekday().num_days_from_sunday().into()))
            .unwrap_or(month)
    }

    fn draw(self: &Rc<Self>) {
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let month = self.shown.get();
        self.title.set_text(&month.format("%B %Y").to_string());
        for (column, day) in ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
            .iter()
            .enumerate()
        {
            let label = gtk::Label::new(Some(day));
            label.add_css_class("date-muted");
            self.grid.attach(&label, column as i32, 0, 1, 1);
        }
        let first = self.first_day();
        let today = Local::now().date_naive();
        let events = self.events.borrow();
        let mut first_button = None;
        for offset in 0..42 {
            let Some(day) = first.checked_add_days(Days::new(offset)) else {
                break;
            };
            let count = events
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .and_then(|events| events.days.get(&day))
                .map_or(0, Vec::len);
            let tooltip = if count == 0 {
                day.format("%A, %B %-d, %Y").to_string()
            } else {
                format!(
                    "{} · {count} {}",
                    day.format("%A, %B %-d, %Y"),
                    if count == 1 { "event" } else { "events" }
                )
            };
            let button = gtk::ToggleButton::builder().tooltip_text(&tooltip).build();
            button.update_property(&[gtk::accessible::Property::Label(&tooltip)]);
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            content.set_valign(gtk::Align::Center);
            content.append(&gtk::Label::new(Some(&day.day().to_string())));
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.set_halign(gtk::Align::Center);
            dot.add_css_class("date-event-dot");
            dot.set_opacity(if count > 0 { 1.0 } else { 0.0 });
            content.append(&dot);
            button.set_child(Some(&content));
            if let Some(leader) = &first_button {
                button.set_group(Some(leader));
            } else {
                first_button = Some(button.clone());
            }
            button.add_css_class("date-grid-day");
            if day.month() != month.month() {
                button.add_css_class("adjacent");
            }
            if day == today {
                button.add_css_class("today");
            }
            button.set_active(day == self.selected.get());
            let state = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                if button.is_active() {
                    if let Some(state) = state.upgrade() {
                        state.selected.set(day);
                        state.draw_agenda();
                    }
                }
            });
            self.grid
                .attach(&button, (offset % 7) as i32, (offset / 7 + 1) as i32, 1, 1);
        }
    }

    fn draw_agenda(&self) {
        let day = self.selected.get();
        self.agenda_title
            .set_text(&day.format("%A, %B %-d").to_string());
        super::clear(&self.agenda);
        let events = self.events.borrow();
        let events = match events.as_ref() {
            None => {
                self.agenda
                    .append(&super::label("Loading events…", "date-muted"));
                return;
            }
            Some(Err(_)) => {
                self.agenda
                    .append(&super::label("Could not load calendars", "date-muted"));
                return;
            }
            Some(Ok(events)) => events,
        };
        if let Some(items) = events.days.get(&day) {
            for event in items {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.add_css_class("date-event-row");
                let color = gdk::RGBA::parse(&event.color)
                    .unwrap_or_else(|_| gdk::RGBA::new(0.20, 0.50, 0.86, 1.0));
                let stripe = gtk::DrawingArea::builder().content_width(4).build();
                stripe.set_draw_func(move |_, cr, width, height| {
                    cr.set_source_rgba(
                        color.red().into(),
                        color.green().into(),
                        color.blue().into(),
                        1.0,
                    );
                    cr.rectangle(0.0, 0.0, f64::from(width), f64::from(height));
                    let _ = cr.fill();
                });
                row.append(&stripe);
                let detail = gtk::Box::new(gtk::Orientation::Vertical, 2);
                detail.set_hexpand(true);
                let title = super::label(&event.title, "date-event-title");
                title.set_tooltip_text(Some(&event.title));
                detail.append(&title);
                detail.append(&super::label(
                    &format!("{} · {}", event.time_label(day), event.calendar),
                    "date-muted",
                ));
                row.append(&detail);
                self.agenda.append(&row);
            }
        } else {
            self.agenda.append(&super::label("No events", "date-muted"));
        }
        if events.unsynchronized > 0 {
            self.agenda.append(&super::label(
                "Some calendars need to be synchronized.",
                "date-muted",
            ));
        }
        if events.unavailable > 0 {
            self.agenda.append(&super::label(
                "Some calendars could not be loaded.",
                "date-muted",
            ));
        }
    }

    fn refresh(self: &Rc<Self>, clear: bool) {
        let first = self.first_day();
        let Some(end) = first.checked_add_days(Days::new(42)) else {
            return;
        };
        let request = self.request.get().wrapping_add(1);
        self.request.set(request);
        if clear {
            self.events.replace(None);
            self.draw();
            self.draw_agenda();
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || events::load(first, end)).await;
            let Some(state) = weak.upgrade() else { return };
            if state.request.get() != request {
                return;
            }
            state.events.replace(Some(
                result.unwrap_or_else(|_| Err("Could not load calendars.".into())),
            ));
            state.draw();
            state.draw_agenda();
        });
    }
}

pub(super) fn widget() -> gtk::Box {
    let today = Local::now().date_naive();
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let navigation = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let previous = super::icon_button("pan-start-symbolic", "Previous Month");
    let next = super::icon_button("pan-end-symbolic", "Next Month");
    let title = gtk::Label::builder().hexpand(true).build();
    title.add_css_class("date-section-title");
    navigation.append(&previous);
    navigation.append(&title);
    navigation.append(&next);
    box_.append(&navigation);
    let grid = gtk::Grid::builder()
        .column_homogeneous(true)
        .column_spacing(2)
        .row_spacing(2)
        .build();
    box_.append(&grid);
    box_.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let agenda_title = super::label("", "date-section-title");
    box_.append(&agenda_title);
    let agenda = gtk::Box::new(gtk::Orientation::Vertical, 5);
    box_.append(&super::scroll(&agenda, 180));
    let state = Rc::new(Month {
        grid,
        title,
        agenda_title,
        agenda,
        shown: Cell::new(today.with_day(1).unwrap_or(today)),
        selected: Cell::new(today),
        events: RefCell::new(None),
        request: Cell::new(0),
    });
    state.refresh(true);
    let weak = Rc::downgrade(&state);
    glib::spawn_future_local(async move {
        if gio::spawn_blocking(crate::online_accounts::sync_due)
            .await
            .unwrap_or(false)
        {
            if let Some(state) = weak.upgrade() {
                state.refresh(false);
            }
        }
    });
    for (button, next) in [(previous, false), (next, true)] {
        let state = state.clone();
        button.connect_clicked(move |_| {
            let month = state.shown.get();
            let target = if next {
                month.checked_add_months(Months::new(1))
            } else {
                month.checked_sub_months(Months::new(1))
            };
            if let Some(target) = target {
                state.shown.set(target);
                let today = Local::now().date_naive();
                state.selected.set(if today.with_day(1) == Some(target) {
                    today
                } else {
                    target
                });
                state.refresh(true);
            }
        });
    }
    box_
}
