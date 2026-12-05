use crate::{compositor, quick_settings};
use gtk::prelude::*;
use gtk::{gio, glib, ApplicationWindow, Label};
use std::time::Duration;

#[derive(Clone, Copy)]
enum Provider {
    IBus,
    Fcitx5,
    Fcitx4,
    Compositor,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::IBus => "IBus",
            Self::Fcitx5 | Self::Fcitx4 => "Fcitx",
            Self::Compositor => "Compositor",
        }
    }

    fn endpoint(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::IBus => (
                "org.freedesktop.IBus",
                "/org/freedesktop/IBus",
                "org.freedesktop.IBus",
            ),
            Self::Fcitx5 => (
                "org.fcitx.Fcitx5",
                "/controller",
                "org.fcitx.Fcitx.Controller1",
            ),
            Self::Fcitx4 => (
                "org.fcitx.Fcitx",
                "/inputmethod",
                "org.fcitx.Fcitx.InputMethod",
            ),
            Self::Compositor => unreachable!("The compositor uses its own IPC"),
        }
    }

    async fn bus(self) -> Option<gio::DBusConnection> {
        if matches!(self, Self::IBus) {
            let address = input_command(&["ibus", "address"]).await?;
            glib::future_with_timeout(
                Duration::from_secs(2),
                gio::DBusConnection::for_address_future(
                    address.trim(),
                    gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                        | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                    None,
                ),
            )
            .await
            .ok()?
            .ok()
        } else {
            gio::bus_get_future(gio::BusType::Session).await.ok()
        }
    }

    async fn call(
        self,
        bus: &gio::DBusConnection,
        method: &str,
        args: Option<&glib::Variant>,
    ) -> Result<glib::Variant, glib::Error> {
        let (name, path, interface) = self.endpoint();
        bus.call_future(
            Some(name),
            path,
            interface,
            method,
            args,
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
        )
        .await
    }

    async fn property(self, bus: &gio::DBusConnection, property: &str) -> Option<glib::Variant> {
        let (name, path, interface) = self.endpoint();
        bus.call_future(
            Some(name),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(interface, property).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
        )
        .await
        .ok()?
        .get::<(glib::Variant,)>()
        .map(|(value,)| value)
    }

    async fn choices(self) -> Option<Vec<(String, String)>> {
        if matches!(self, Self::Compositor) {
            let layouts = compositor::query(|backend| backend.keyboard_layouts())
                .await
                .ok()?;
            return Some(
                layouts
                    .names
                    .into_iter()
                    .enumerate()
                    .map(|(index, name)| (index.to_string(), name))
                    .collect(),
            );
        }
        let bus = self.bus().await?;
        let choices = match self {
            Self::IBus => {
                let configured =
                    input_command(&["dconf", "read", "/desktop/ibus/general/preload-engines"])
                        .await
                        .and_then(|text| {
                            glib::Variant::parse(Some(glib::VariantTy::STRING_ARRAY), text.trim())
                                .ok()
                        })
                        .and_then(|value| value.get::<Vec<String>>())
                        .filter(|ids| !ids.is_empty());
                let engines = if let Some(ids) = &configured {
                    self.call(&bus, "GetEnginesByNames", Some(&(ids,).to_variant()))
                        .await
                        .ok()
                        .and_then(|reply| reply.get::<(Vec<glib::Variant>,)>())
                        .map(|(engines,)| engines)
                } else {
                    self.property(&bus, "ActiveEngines")
                        .await
                        .and_then(|value| value.get::<Vec<glib::Variant>>())
                };
                let _ = bus.close_future().await;
                let mut names: std::collections::HashMap<_, _> = engines
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|engine| {
                        let id = engine.try_child_get::<String>(2).ok()??;
                        let name = engine.try_child_get::<String>(3).ok()??;
                        Some((id, name))
                    })
                    .collect();
                match configured {
                    Some(ids) => ids
                        .into_iter()
                        .map(|id| {
                            let name = names.remove(&id).unwrap_or_else(|| id.clone());
                            (id, name)
                        })
                        .collect(),
                    None => {
                        let mut choices: Vec<_> = names.into_iter().collect();
                        choices.sort_by(|left, right| left.1.cmp(&right.1));
                        choices
                    }
                }
            }
            Self::Fcitx5 => {
                let (group,) = self
                    .call(&bus, "CurrentInputMethodGroup", None)
                    .await
                    .ok()?
                    .get::<(String,)>()?;
                let args = (group,).to_variant();
                if let Some(methods) = self
                    .call(&bus, "FullInputMethodGroupInfo", Some(&args))
                    .await
                    .ok()
                    .and_then(|reply| fcitx_group_choices(&reply))
                    .filter(|methods| !methods.is_empty())
                {
                    return Some(methods);
                }
                let (_, methods) = self
                    .call(&bus, "InputMethodGroupInfo", Some(&args))
                    .await
                    .ok()?
                    .get::<(String, Vec<(String, String)>)>()?;
                methods
                    .into_iter()
                    .map(|(id, _)| (id.clone(), id))
                    .collect()
            }
            Self::Fcitx4 => self
                .property(&bus, "IMList")
                .await?
                .get::<Vec<(String, String, String, bool)>>()?
                .into_iter()
                .filter(|(_, _, _, enabled)| *enabled)
                .map(|(name, id, _, _)| (id, name))
                .collect(),
            Self::Compositor => unreachable!(),
        };
        Some(choices)
    }

    async fn select(self, id: String) -> Result<(), String> {
        if matches!(self, Self::Compositor) {
            let index = id.parse().map_err(|_| "Invalid compositor layout")?;
            return compositor::query(move |backend| {
                backend.execute(compositor::Action::SwitchKeyboardLayout(index))
            })
            .await
            .map_err(|error| error.to_string());
        }
        if matches!(self, Self::IBus) {
            return input_command(&["ibus", "engine", &id])
                .await
                .map(drop)
                .ok_or_else(|| "IBus did not switch input methods.".into());
        }
        let bus = self.bus().await.ok_or("Session bus unavailable")?;
        self.call(&bus, "SetCurrentIM", Some(&(id,).to_variant()))
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

fn fcitx_group_choices(reply: &glib::Variant) -> Option<Vec<(String, String)>> {
    let methods = reply.try_child_value(4)?;
    if methods.type_().as_str() != "a(sssssssbsa{sv})" {
        return None;
    }
    methods
        .iter()
        .map(|method| {
            let id = method.try_child_get::<String>(0).ok()??;
            let name = method.try_child_get::<String>(1).ok()??;
            let name = if name.is_empty() { id.clone() } else { name };
            Some((id, name))
        })
        .collect()
}

async fn input_command(args: &[&str]) -> Option<String> {
    glib::future_with_timeout(Duration::from_secs(2), quick_settings::command(args))
        .await
        .ok()?
        .ok()
}

async fn populate(content: gtk::Box, popover: glib::WeakRef<gtk::Popover>) {
    while let Some(child) = content.first_child() {
        content.remove(&child);
    }
    let status = Label::new(Some("Checking keyboard layouts…"));
    status.set_wrap(true);
    content.append(&status);
    let Some((provider, current)) = active_keyboard_layout().await else {
        status.set_text("Keyboard layouts unavailable");
        return;
    };
    let choices = provider.choices().await.unwrap_or_default();
    if choices.is_empty() {
        status.set_text(&format!(
            "No keyboard layouts available from {}",
            provider.name()
        ));
    } else {
        status.set_text(provider.name());
    }
    let error = Label::new(None);
    error.set_wrap(true);
    error.set_visible(false);
    for (id, name) in choices {
        let selected = if matches!(provider, Provider::Compositor) {
            name == current
        } else {
            id == current
        };
        let title = Label::new(Some(&name));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let button = gtk::Button::builder().child(&title).build();
        button.add_css_class("flat");
        button.set_sensitive(!selected);
        if selected {
            button.add_css_class("suggested-action");
        }
        let (weak_content, error, popover) =
            (content.downgrade(), error.downgrade(), popover.clone());
        button.connect_clicked(move |_| {
            let (Some(content), Some(error)) = (weak_content.upgrade(), error.upgrade()) else {
                return;
            };
            content.set_sensitive(false);
            let (id, popover) = (id.clone(), popover.clone());
            glib::spawn_future_local(async move {
                match provider.select(id).await {
                    Ok(()) => {
                        if let Some(popover) = popover.upgrade() {
                            popover.popdown();
                        }
                    }
                    Err(message) => {
                        error.set_text(&format!("Could not switch keyboard layout. {message}"));
                        error.set_visible(true);
                    }
                }
                content.set_sensitive(true);
            });
        });
        content.append(&button);
    }
    if matches!(provider, Provider::IBus) {
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let settings = gtk::Button::with_label("Open IBus Settings");
        settings.add_css_class("flat");
        let error = error.downgrade();
        settings.connect_clicked(move |button| {
            button.set_sensitive(false);
            let (button, error, popover) = (button.downgrade(), error.clone(), popover.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(|| {
                    gio::Subprocess::newv(
                        &[std::ffi::OsStr::new("ibus-setup")],
                        gio::SubprocessFlags::NONE,
                    )
                    .map(drop)
                })
                .await;
                if let Some(button) = button.upgrade() {
                    button.set_sensitive(true);
                }
                if matches!(result, Ok(Ok(()))) {
                    if let Some(popover) = popover.upgrade() {
                        popover.popdown();
                    }
                } else if let Some(error) = error.upgrade() {
                    error.set_text(
                        "Could not open IBus Settings. Check that ibus-setup is available in PATH.",
                    );
                    error.set_visible(true);
                }
            });
        });
        content.append(&settings);
    }
    content.append(&error);
}

async fn active_keyboard_layout() -> Option<(Provider, String)> {
    if let Some(engine) = input_command(&["ibus", "engine"]).await {
        let engine = engine.trim();
        if !engine.is_empty() && engine != "(null)" {
            return Some((Provider::IBus, engine.to_owned()));
        }
    }

    if let Ok(Ok(bus)) = glib::future_with_timeout(
        Duration::from_secs(2),
        gtk::gio::bus_get_future(gtk::gio::BusType::Session),
    )
    .await
    {
        for (provider, method) in [
            (Provider::Fcitx5, "CurrentInputMethod"),
            (Provider::Fcitx4, "GetCurrentIM"),
        ] {
            let reply = provider.call(&bus, method, None).await;
            if let Some((engine,)) = reply.ok().and_then(|reply| reply.get::<(String,)>()) {
                if !engine.trim().is_empty() {
                    return Some((provider, engine));
                }
            }
        }
    }

    let layouts = compositor::query(|backend| backend.keyboard_layouts())
        .await
        .ok()?;
    layouts
        .names
        .get(layouts.current_idx)
        .cloned()
        .map(|name| (Provider::Compositor, name))
}

pub(crate) fn applet(window: &ApplicationWindow) -> gtk::MenuButton {
    let label = Label::new(Some("—"));

    label.add_css_class("keyboard-layout");
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(12);
    label.set_tooltip_text(Some("Checking keyboard layout…"));
    let weak = label.downgrade();
    let task = glib::spawn_future_local(async move {
        loop {
            let layout = active_keyboard_layout().await;
            let Some(label) = weak.upgrade() else { break };
            if let Some((provider, name)) = layout {
                let short = name
                    .strip_prefix("keyboard-")
                    .or_else(|| name.strip_prefix("fcitx-keyboard-"))
                    .or_else(|| {
                        name.strip_prefix("xkb:")
                            .and_then(|rest| rest.split(':').next())
                    })
                    .unwrap_or(&name);
                label.set_text(short);
                label.set_tooltip_text(Some(&format!(
                    "Keyboard layout · {} · {name}",
                    provider.name()
                )));
            } else {
                label.set_text("—");
                label.set_tooltip_text(Some("Keyboard layout unavailable"));
            }
            drop(label);
            glib::timeout_future(Duration::from_secs(2)).await;
        }
    });
    window.connect_unrealize(move |_| task.abort());
    let menu = gtk::MenuButton::builder().child(&label).build();
    menu.add_css_class("panel-button");
    menu.add_css_class("keyboard-layout-button");
    let popover = gtk::Popover::new();
    popover.add_css_class("keyboard-layout-menu");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_width_request(240);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(240)
        .propagate_natural_width(true)
        .max_content_height(300)
        .propagate_natural_height(true)
        .child(&content)
        .build();
    content.append(&Label::new(Some("Checking keyboard layouts…")));
    popover.set_child(Some(&scroll));
    menu.set_popover(Some(&popover));
    let task = std::rc::Rc::new(std::cell::Cell::new(None::<glib::JoinHandle<()>>));
    popover.connect_map({
        let task = task.clone();
        move |popover| {
            task.set(Some(glib::spawn_future_local(populate(
                content.clone(),
                popover.downgrade(),
            ))))
        }
    });
    popover.connect_unmap(move |_| {
        if let Some(task) = task.take() {
            task.abort();
        }
    });
    menu
}
