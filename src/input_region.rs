use gtk::prelude::*;
use gtk::{cairo, glib};
use std::cell::RefCell;

pub(crate) fn track(window: &gtk::ApplicationWindow, widgets: &[&gtk::Widget]) {
    let widgets: Vec<_> = widgets.iter().map(|widget| widget.downgrade()).collect();
    let debug = std::env::var_os("PALOBAR_DEBUG_INPUT").is_some();
    window.connect_realize(move |window| {
        let (Some(surface), Some(clock)) = (window.surface(), window.frame_clock()) else {
            return;
        };
        surface.set_input_region(&cairo::Region::create());
        let window_weak = window.downgrade();
        let widgets = widgets.clone();
        let previous = RefCell::new(Vec::new());
        if debug {
            eprintln!("[palobar input] {:?}: initial empty region", window.title());
        }
        let handler = clock.connect_local("layout", true, move |_| {
            if let Some(window) = window_weak.upgrade() {
                let bounds: Vec<_> = widgets
                    .iter()
                    .filter_map(glib::WeakRef::upgrade)
                    .filter(|widget| widget.is_mapped())
                    .filter_map(|widget| widget.compute_bounds(&window))
                    .filter(|rect| rect.width() > 0.0 && rect.height() > 0.0)
                    .map(|rect| {
                        let x = rect.x().floor();
                        let y = rect.y().floor();
                        cairo::RectangleInt::new(
                            x as i32,
                            y as i32,
                            ((rect.x() + rect.width()).ceil() - x) as i32,
                            ((rect.y() + rect.height()).ceil() - y) as i32,
                        )
                    })
                    .collect();
                if *previous.borrow() != bounds {
                    if debug {
                        eprintln!(
                            "[palobar input] {:?}: surface {}x{}, region {bounds:?}",
                            window.title(),
                            surface.width(),
                            surface.height(),
                        );
                    }
                    surface.set_input_region(&cairo::Region::create_rectangles(&bounds));
                    previous.replace(bounds);
                }
            }
            None
        });
        let handler = RefCell::new(Some(handler));
        window.connect_unrealize(move |_| {
            if let Some(handler) = handler.take() {
                clock.disconnect(handler);
            }
        });
    });
}
