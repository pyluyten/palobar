use crate::compositor::{self, Action};
use crate::{calendar, clipboard, dock, launcher, quick_settings};
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub(crate) const SEARCH_KEY: &str = "overviewSearchVisible";
const CAPTURE_CLASS: &str = "overview-capture-window";

fn typing_key(key: gdk::Key, modifiers: gdk::ModifierType) -> Option<char> {
    use gdk::ModifierType as Mod;
    if modifiers.intersects(
        Mod::CONTROL_MASK | Mod::ALT_MASK | Mod::SUPER_MASK | Mod::META_MASK | Mod::HYPER_MASK,
    ) {
        return None;
    }
    key.to_unicode().filter(|key| key.is_alphabetic())
}

fn open_launcher(app: &gtk::Application, monitor: &gdk::Monitor, query: &str) {
    if launcher::window(app).is_none() {
        for window in app.windows() {
            if window.has_css_class(CAPTURE_CLASS) {
                window.close();
            }
        }
        launcher::build(app, monitor, query, true);
    }
}

fn capture(
    app: &gtk::Application,
    monitor: &gdk::Monitor,
    index: u32,
    probe_corner: bool,
    show_search: bool,
) -> gtk::ApplicationWindow {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Overview")
        .build();
    window.add_css_class(CAPTURE_CLASS);
    window.init_layer_shell();
    window.set_namespace(Some(&format!("overview-capture-{index}")));
    window.set_monitor(Some(monitor));
    window.set_layer(Layer::Overlay);
    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(KeyboardMode::Exclusive);
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }

    let search = gtk::Entry::builder()
        .placeholder_text("Type to search")
        .visible(show_search)
        .primary_icon_name("system-search-symbolic")
        .halign(gtk::Align::Center)
        .width_request(400.min((monitor.geometry().width() - 32).max(1)))
        .build();
    search.add_css_class("launcher-search");
    search.connect_changed({
        let app = app.downgrade();
        let monitor = monitor.clone();
        move |entry| {
            if entry.text().trim().is_empty() {
                return;
            }
            let (entry, app, monitor) = (entry.downgrade(), app.clone(), monitor.clone());
            // Let GTK finish committing the text before replacing the overview surface.
            glib::idle_add_local_once(move || {
                if let (Some(entry), Some(app)) = (entry.upgrade(), app.upgrade()) {
                    let query = entry.text();
                    if entry.is_mapped() && !query.trim().is_empty() {
                        open_launcher(&app, &monitor, &query);
                    }
                }
            });
        }
    });

    let weak_app = app.downgrade();
    let target = monitor.clone();
    let dock = dock::widget(
        &window,
        dock::ApplicationsButton::OpenOverview(Rc::new(move || {
            if let Some(app) = weak_app.upgrade() {
                open_launcher(&app, &target, "");
            }
        })),
        dock::Mode::Overview,
    );
    dock.set_halign(gtk::Align::Center);
    // The spacer above the dock owns the extra height, outside the input region.
    dock.set_vexpand(false);
    dock.set_valign(gtk::Align::End);
    let contents = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .halign(gtk::Align::Center)
        .margin_top(42)
        .margin_bottom(24)
        .build();
    contents.append(&search);
    contents.append(&gtk::Box::builder().vexpand(true).build());
    contents.append(&dock);
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&contents));
    window.set_child(Some(&overlay));
    let mut input = vec![dock.upcast_ref()];
    let probes = if probe_corner {
        corner_probes(&overlay)
    } else {
        Vec::new()
    };
    input.extend(probes.iter().map(|probe| probe.upcast_ref::<gtk::Widget>()));
    crate::input_region::track(&window, &input);

    if std::env::var_os("PALOBAR_DEBUG_INPUT").is_some() {
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        events.connect_event(|_, event| {
            if event.event_type() == gdk::EventType::Scroll {
                eprintln!(
                    "[palobar input] Overview received scroll at {:?}",
                    event.position()
                );
            }
            glib::Propagation::Proceed
        });
        window.add_controller(events);
    }

    let weak_app = app.downgrade();
    let target = monitor.clone();
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let action = match key {
            // The overview surface owns keyboard focus, so dispatch navigation to Niri.
            gdk::Key::Left | gdk::Key::KP_Left => Action::FocusColumnLeft,
            gdk::Key::Right | gdk::Key::KP_Right => Action::FocusColumnRight,
            gdk::Key::Up | gdk::Key::KP_Up | gdk::Key::Page_Up | gdk::Key::KP_Page_Up => {
                Action::PreviousWorkspace
            }
            gdk::Key::Down | gdk::Key::KP_Down | gdk::Key::Page_Down | gdk::Key::KP_Page_Down => {
                Action::NextWorkspace
            }
            gdk::Key::Escape | gdk::Key::Return | gdk::Key::KP_Enter => Action::CloseOverview,
            _ => {
                if show_search {
                    if let (Some(ch), Some(app)) = (typing_key(key, modifiers), weak_app.upgrade())
                    {
                        open_launcher(&app, &target, ch.encode_utf8(&mut [0; 4]));
                        return glib::Propagation::Stop;
                    }
                }
                return glib::Propagation::Proceed;
            }
        };
        compositor::dispatch(action);
        glib::Propagation::Stop
    });
    window.add_controller(keys);
    window.present();
    if show_search {
        search.grab_focus();
    }
    window
}

fn corner_probes(overlay: &gtk::Overlay) -> Vec<gtk::Box> {
    const PROBE_SIZE: i32 = 24;
    const PROBE_DURATION: Duration = Duration::from_millis(450);
    // Wayland reports pointer coordinates only inside surfaces receiving input.
    let probes: Vec<_> = [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .map(|(right, bottom)| {
            let probe = gtk::Box::builder()
                .width_request(PROBE_SIZE)
                .height_request(PROBE_SIZE)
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
                .build();
            overlay.add_overlay(&probe);
            (probe, right, bottom)
        })
        .collect();
    let weak_probes: Vec<_> = probes
        .iter()
        .map(|(probe, _, _)| probe.downgrade())
        .collect();
    for (probe, right, bottom) in &probes {
        let motion = gtk::EventControllerMotion::new();
        let overlay = overlay.downgrade();
        let weak_probes = weak_probes.clone();
        let (right, bottom) = (*right, *bottom);
        let trigger = move |_: &gtk::EventControllerMotion, _: f64, _: f64| {
            if !weak_probes
                .iter()
                .filter_map(glib::WeakRef::upgrade)
                .any(|probe| probe.is_visible())
            {
                return;
            }
            let Some(overlay) = overlay.upgrade() else {
                return;
            };
            for probe in weak_probes.iter().filter_map(glib::WeakRef::upgrade) {
                probe.set_visible(false);
            }
            overlay.queue_allocate();
            overlay.add_overlay(&launcher::corner_ripple("overview", right, bottom));
        };
        motion.connect_enter(trigger.clone());
        motion.connect_motion(trigger);
        probe.add_controller(motion);
    }
    overlay.connect_map(move |overlay| {
        let overlay = overlay.downgrade();
        let weak_probes = weak_probes.clone();
        glib::timeout_add_local_once(PROBE_DURATION, move || {
            for probe in weak_probes.iter().filter_map(glib::WeakRef::upgrade) {
                probe.set_visible(false);
            }
            if let Some(overlay) = overlay.upgrade() {
                overlay.queue_allocate();
            }
        });
    });
    probes.into_iter().map(|(probe, _, _)| probe).collect()
}

pub fn install(
    app: &gtk::Application,
    display: &gdk::Display,
    enabled: std::rc::Rc<std::cell::Cell<bool>>,
    search_enabled: std::rc::Rc<std::cell::Cell<bool>>,
) {
    let weak_app = app.downgrade();
    let monitors = display.monitors();
    let mut captures: Vec<(gdk::Monitor, glib::WeakRef<gtk::ApplicationWindow>)> = Vec::new();
    let live = compositor::live();
    let mut was_open = false;
    let mut previous_search = search_enabled.get();
    let timer = glib::timeout_add_local(Duration::from_millis(16), move || {
        let Some(app) = weak_app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let overview_open = enabled.get() && live.overview_open();
        if was_open && !overview_open {
            launcher::close_overview_launcher(&app);
        }
        let just_opened = overview_open && !was_open;
        was_open = overview_open;
        let show = overview_open
            && launcher::window(&app).is_none()
            && !calendar::is_open(&app)
            && !clipboard::is_open(&app)
            && !quick_settings::is_open(&app);
        let show_search = search_enabled.get();
        let search_changed = std::mem::replace(&mut previous_search, show_search) != show_search;
        captures.retain(|(monitor, window)| {
            let Some(window) = window.upgrade() else {
                return false;
            };
            if !show || search_changed || !monitor.is_valid() {
                window.close();
                return false;
            }
            true
        });
        if show {
            for index in 0..monitors.n_items() {
                if let Some(monitor) = monitors.item(index).and_downcast::<gdk::Monitor>() {
                    if !captures.iter().any(|(existing, _)| existing == &monitor) {
                        captures.push((
                            monitor.clone(),
                            capture(&app, &monitor, index, just_opened, show_search).downgrade(),
                        ));
                    }
                }
            }
        }
        glib::ControlFlow::Continue
    });
    let timer = RefCell::new(Some(timer));
    app.connect_shutdown(move |_| {
        if let Some(timer) = timer.take() {
            timer.remove();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{gdk, typing_key};

    #[test]
    fn overview_search_accepts_letters_and_ignores_shortcuts() {
        assert_eq!(
            typing_key(gdk::Key::a, gdk::ModifierType::empty()),
            Some('a')
        );
        assert_eq!(
            typing_key(gdk::Key::A, gdk::ModifierType::SHIFT_MASK),
            Some('A')
        );
        assert_eq!(typing_key(gdk::Key::Left, gdk::ModifierType::empty()), None);
        assert_eq!(
            typing_key(gdk::Key::a, gdk::ModifierType::CONTROL_MASK),
            None
        );
        assert_eq!(typing_key(gdk::Key::a, gdk::ModifierType::ALT_MASK), None);
        assert_eq!(typing_key(gdk::Key::a, gdk::ModifierType::SUPER_MASK), None);
    }
}
