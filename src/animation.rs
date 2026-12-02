use gtk::glib;
use gtk::prelude::*;

pub(crate) fn slide_up(container: &gtk::Box, alignment: gtk::Align) -> gtk::Box {
    let (_, width, _, _) = container.measure(gtk::Orientation::Horizontal, -1);
    let (_, height, _, _) = container.measure(gtk::Orientation::Vertical, width);
    let reveal = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideUp)
        .transition_duration(300)
        .valign(alignment)
        .child(container)
        .build();
    // Reserve the content size throughout the reveal.
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.set_size_request(width, height);
    frame.set_valign(gtk::Align::Fill);
    reveal.set_vexpand(true);
    frame.append(&reveal);
    let weak_reveal = reveal.downgrade();
    frame.connect_map(move |frame| {
        // Start after mapping so GTK can animate between the two states.
        let reveal = weak_reveal.clone();
        frame.add_tick_callback(move |_, _| {
            if let Some(reveal) = reveal.upgrade() {
                reveal.set_reveal_child(true);
            }
            glib::ControlFlow::Break
        });
    });
    frame.connect_unmap(move |_| reveal.set_reveal_child(false));
    frame
}
