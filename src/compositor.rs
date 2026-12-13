mod hyprland;
mod niri;
mod sway;

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt;
use std::future::Future;
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct WindowId(u64);

#[cfg(test)]
impl WindowId {
    pub(crate) fn for_test(id: u64) -> Self {
        Self(id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WorkspaceId(u64);

impl fmt::Display for WorkspaceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::str::FromStr for WorkspaceId {
    type Err = std::num::ParseIntError;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub id: WorkspaceId,
    pub idx: u64,
    pub name: Option<String>,
    pub output: Option<String>,
    pub is_active: bool,
    pub is_focused: bool,
    pub is_urgent: bool,
    pub can_clear_name: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub id: WindowId,
    pub workspace_id: Option<WorkspaceId>,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub pid: Option<u32>,
    pub is_focused: bool,
    pub layout_position: Option<(u64, u64)>,
}

pub(crate) struct OutputMode {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
}

pub(crate) struct LogicalOutput {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

pub(crate) struct Output {
    pub name: String,
    pub model: Option<String>,
    pub modes: Vec<OutputMode>,
    pub current_mode: Option<usize>,
    pub is_custom_mode: bool,
    pub logical: Option<LogicalOutput>,
}

#[derive(Clone, Copy)]
pub(crate) enum OutputSetting {
    Mode,
    Scale,
}

pub(crate) struct KeyboardLayouts {
    pub names: Vec<String>,
    pub current_idx: usize,
}

pub(crate) struct Configuration {
    pub contents: String,
    pub path: Option<PathBuf>,
    pub syntax: Option<&'static str>,
    pub valid: Option<bool>,
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    FocusWorkspace(WorkspaceId),
    PreviousWorkspace,
    NextWorkspace,
    FocusColumnLeft,
    FocusColumnRight,
    CloseOverview,
    FocusWindow(WindowId),
    CloseWindow(WindowId),
    MoveWindowToWorkspace(WindowId, WorkspaceId),
    SetWorkspaceName(WorkspaceId, Option<String>),
    SwitchKeyboardLayout(usize),
    ShowShortcutOverlay,
    OpenScreenshot,
    ScreenshotWindow(WindowId),
    ScreenshotScreen,
    LogOut,
    SetOutputPower(bool),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Niri,
    Sway,
    Hyprland,
    Mango,
    Labwc,
    Dwl,
    Umbriel,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Niri => "Niri",
            Self::Sway => "Sway",
            Self::Hyprland => "Hyprland",
            Self::Mango => "Mango",
            Self::Labwc => "Labwc",
            Self::Dwl => "dwl",
            Self::Umbriel => "Umbriel",
        }
    }
}

/// Features provided by Palobar's native integrations. Wayland fallbacks are probed separately.
#[derive(Clone, Copy)]
pub(crate) enum Capability {
    Version,
    Configuration,
    Workspaces,
    RenameWorkspace,
    ResetWorkspaceName,
    Windows,
    Outputs,
    ConfigureOutputs,
    OutputPower,
    KeyboardLayouts,
    CursorTheme,
    ShortcutOverlay,
    ScreenshotRegion,
    ScreenshotWindow,
    ScreenshotScreen,
    Overview,
    LogOut,
}

impl Capability {
    pub(crate) const ALL: [Self; 17] = [
        Self::Version,
        Self::Configuration,
        Self::Workspaces,
        Self::RenameWorkspace,
        Self::ResetWorkspaceName,
        Self::Windows,
        Self::Outputs,
        Self::ConfigureOutputs,
        Self::OutputPower,
        Self::KeyboardLayouts,
        Self::CursorTheme,
        Self::ShortcutOverlay,
        Self::ScreenshotRegion,
        Self::ScreenshotWindow,
        Self::ScreenshotScreen,
        Self::Overview,
        Self::LogOut,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Version => "Version",
            Self::Configuration => "Read configuration",
            Self::Workspaces => "List and switch workspaces",
            Self::RenameWorkspace => "Rename workspaces",
            Self::ResetWorkspaceName => "Reset workspace names",
            Self::Windows => "List, focus, move and close windows",
            Self::Outputs => "List outputs",
            Self::ConfigureOutputs => "Live output configuration",
            Self::OutputPower => "Display power",
            Self::KeyboardLayouts => "List and switch keyboard layouts",
            Self::CursorTheme => "Live cursor theme",
            Self::ShortcutOverlay => "Keyboard shortcut overlay",
            Self::ScreenshotRegion => "Native region screenshot",
            Self::ScreenshotWindow => "Native window screenshot",
            Self::ScreenshotScreen => "Native screen screenshot",
            Self::Overview => "Overview integration",
            Self::LogOut => "Log out",
        }
    }
}

impl Kind {
    pub(crate) fn supports(self, feature: Capability) -> bool {
        use Capability::*;
        match self {
            Self::Niri => !matches!(feature, CursorTheme),
            Self::Sway => !matches!(
                feature,
                ResetWorkspaceName
                    | ShortcutOverlay
                    | ScreenshotRegion
                    | ScreenshotWindow
                    | ScreenshotScreen
                    | Overview
            ),
            Self::Hyprland => matches!(
                feature,
                Version
                    | Configuration
                    | Workspaces
                    | RenameWorkspace
                    | Windows
                    | Outputs
                    | ConfigureOutputs
                    | LogOut
            ),
            Self::Mango | Self::Labwc | Self::Dwl | Self::Umbriel => false,
        }
    }
}

fn detect_additional_signal() -> Option<Kind> {
    if socket("UMBRIEL_SOCKET").is_some() {
        return Some(Kind::Umbriel);
    }
    if std::env::var("LABWC_PID")
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| pid > 0)
    {
        return Some(Kind::Labwc);
    }
    if std::env::var_os("MANGO_INSTANCE_SIGNATURE").is_some_and(|value| !value.is_empty()) {
        return Some(Kind::Mango);
    }

    None
}

fn detect_additional_desktop() -> Option<Kind> {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok())
    .find_map(|value| {
        value
            .split(':')
            .find_map(|name| match name.trim().to_ascii_lowercase().as_str() {
                "mango" | "mangowm" => Some(Kind::Mango),
                "labwc" => Some(Kind::Labwc),
                "dwl" => Some(Kind::Dwl),
                "umbriel" => Some(Kind::Umbriel),
                _ => None,
            })
    })
}

pub(crate) fn sway_cursor_command(theme: &str, size: u32) -> Result<String> {
    sway::cursor_command(theme, size)
}

fn socket(variable: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(variable)?);
    std::fs::metadata(&path)
        .is_ok_and(|metadata| metadata.file_type().is_socket())
        .then_some(path)
}

fn detect() -> Option<(Kind, Option<PathBuf>)> {
    let niri = socket("NIRI_SOCKET");
    let sway = socket("SWAYSOCK");
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")
        .filter(|signature| {
            use std::path::{Component, Path};
            let mut components = Path::new(signature).components();
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
        })
        .and_then(|signature| {
            let path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?)
                .join("hypr")
                .join(signature)
                .join(".socket.sock");
            std::fs::metadata(&path)
                .ok()?
                .file_type()
                .is_socket()
                .then_some(path)
        });
    let candidates = [
        (Kind::Niri, niri),
        (Kind::Sway, sway),
        (Kind::Hyprland, hyprland),
    ];
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    desktop
        .split(':')
        .find_map(|name| {
            candidates.iter().find_map(|(kind, socket)| {
                if kind.name().eq_ignore_ascii_case(name) {
                    socket.clone().map(|socket| (*kind, Some(socket)))
                } else {
                    None
                }
            })
        })
        .or_else(|| {
            detect_additional_signal()
                .or_else(detect_additional_desktop)
                .map(|kind| (kind, None))
        })
        .or_else(|| {
            candidates
                .into_iter()
                .find_map(|(kind, socket)| socket.map(|socket| (kind, Some(socket))))
        })
}

pub(crate) fn detected_kind() -> Option<Kind> {
    detect().map(|(kind, _)| kind)
}

#[derive(Debug)]
pub(crate) enum Error {
    Unavailable,
    Unsupported(Kind, &'static str),
    Request(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => {
                formatter.write_str("No supported compositor connection is available.")
            }
            Self::Unsupported(kind, feature) => {
                write!(
                    formatter,
                    "The {} backend does not support {feature} yet.",
                    kind.name()
                )
            }
            Self::Request(message) => message.fmt(formatter),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) type Result<T> = std::result::Result<T, Error>;
type EventHandler = Rc<dyn Fn(Event)>;
type EventFuture = Pin<Box<dyn Future<Output = Result<()>>>>;

pub(crate) trait Compositor: Send + Sync {
    fn supports_overview(&self) -> bool {
        false
    }

    fn set_cursor_theme(&self, _theme: &str, _size: u32) -> Result<()> {
        Err(Error::Request(
            "Live cursor settings are unavailable for this compositor.".into(),
        ))
    }

    fn pick_window(&self) -> Result<Option<WindowId>> {
        Err(Error::Request(
            "Interactive window selection is unavailable.".into(),
        ))
    }

    fn workspaces(&self) -> Result<Vec<Workspace>>;
    fn windows(&self) -> Result<Vec<Window>>;
    fn outputs(&self) -> Result<BTreeMap<String, Output>>;
    fn set_output(&self, output: &OsStr, setting: OutputSetting, value: &OsStr) -> Result<()>;
    fn keyboard_layouts(&self) -> Result<KeyboardLayouts>;
    fn configuration(&self) -> Result<Configuration>;
    fn version(&self) -> Result<String>;
    fn execute(&self, action: Action) -> Result<()>;
    fn events(&self, handler: EventHandler) -> EventFuture;
}

pub(crate) fn active() -> Result<Box<dyn Compositor>> {
    match detect() {
        Some((Kind::Niri, Some(socket))) => Ok(Box::new(niri::Niri::new(socket))),
        Some((Kind::Sway, Some(socket))) => Ok(Box::new(sway::Sway::new(socket))),
        Some((Kind::Hyprland, Some(socket))) => Ok(Box::new(hyprland::Hyprland::new(socket))),
        None if std::path::Path::new("/.flatpak-info").is_file() => Err(Error::Request(
            "The compositor IPC socket is unavailable inside Flatpak. Run Palobar from a terminal outside Flatpak or from a compositor key binding.".into(),
        )),
        Some((kind, _)) => Err(Error::Unsupported(kind, "native IPC integration")),
        None => Err(Error::Unavailable),
    }
}

pub(crate) fn execute(action: Action) -> Result<()> {
    active()?.execute(action)
}

fn window_debug(message: fmt::Arguments<'_>) {
    if std::env::var_os("PALOBAR_DEBUG_WINDOWS").is_some() {
        eprintln!("[palobar windows] {message}");
    }
}

fn trace_window_environment() {
    if std::env::var_os("PALOBAR_DEBUG_WINDOWS").is_none() {
        return;
    }
    window_debug(format_args!("Executable: {:?}", std::env::current_exe()));
    for name in ["XDG_CURRENT_DESKTOP", "XDG_RUNTIME_DIR", "WAYLAND_DISPLAY"] {
        window_debug(format_args!("{name}={:?}", std::env::var_os(name)));
    }
    for name in ["SWAYSOCK", "I3SOCK", "NIRI_SOCKET"] {
        let Some(path) = std::env::var_os(name) else {
            window_debug(format_args!("{name} is unset"));
            continue;
        };
        let status = match std::fs::metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => "Unix socket".into(),
            Ok(_) => "Not a Unix socket".into(),
            Err(error) => error.to_string(),
        };
        window_debug(format_args!("{name}={path:?}: {status}"));
    }
}

pub(crate) fn cycle_windows(forward: bool) -> Result<()> {
    trace_window_environment();
    let backend = active()?;
    if std::env::var_os("PALOBAR_DEBUG_WINDOWS").is_some() {
        window_debug(format_args!("Selected compositor: {:?}", detected_kind()));
    }
    let mut windows = backend.windows()?;
    window_debug(format_args!("Received {} windows", windows.len()));
    windows.retain(|window| window.workspace_id.is_some());
    if windows.is_empty() {
        window_debug(format_args!("No windows assigned to a workspace"));
        return Ok(());
    }
    let workspaces: HashMap<_, _> = backend
        .workspaces()?
        .into_iter()
        .map(|workspace| (workspace.id, workspace.idx))
        .collect();
    // Keep the order independent of focus so repeated commands traverse the same cycle.
    windows.sort_unstable_by_key(|window| {
        let workspace = window.workspace_id.expect("window has a workspace");
        (
            workspaces.get(&workspace).copied().unwrap_or(u64::MAX),
            workspace.0,
            window.id.0,
        )
    });
    let last = windows.len() - 1;
    let target = match (windows.iter().position(|window| window.is_focused), forward) {
        (None, true) => 0,
        (None | Some(0), false) => last,
        (Some(index), true) => (index + 1) % windows.len(),
        (Some(index), false) => index - 1,
    };
    let window = &windows[target];
    window_debug(format_args!(
        "Target window {}, workspace {:?}, already focused: {}",
        window.id.0, window.workspace_id, window.is_focused,
    ));
    if window.is_focused && windows.len() == 1 {
        return Ok(());
    }
    backend.execute(Action::FocusWindow(window.id))?;
    window_debug(format_args!("Compositor accepted the focus request"));
    Ok(())
}

pub(crate) async fn query<T: Send + 'static>(
    operation: impl FnOnce(&dyn Compositor) -> Result<T> + Send + 'static,
) -> Result<T> {
    gio::spawn_blocking(move || operation(active()?.as_ref()))
        .await
        .map_err(|_| Error::Request("Compositor worker failed.".into()))?
}

pub(crate) fn version() -> Option<String> {
    active()
        .and_then(|backend| backend.version())
        .ok()
        .filter(|version| !version.is_empty())
        .or_else(|| match detected_kind() {
            Some(Kind::Niri) | None => niri::installed_version(),
            Some(_) => None,
        })
}

pub(crate) fn dispatch(action: Action) {
    glib::spawn_future_local(async move {
        match gio::spawn_blocking(move || execute(action)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("[compositor] {error}"),
            Err(_) => eprintln!("[compositor] Action worker failed"),
        }
    });
}

pub(crate) enum Event {
    Workspaces(Vec<Workspace>),
    WorkspaceActivated { id: WorkspaceId, focused: bool },
    Windows(Vec<Window>),
    WindowChanged(Window),
    WindowClosed(WindowId),
    WindowFocused(Option<WindowId>),
    Overview(bool),
}

#[derive(Default)]
pub(crate) struct State {
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
    pub overview_open: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Change {
    Initial,
    Workspaces,
    Windows,
    WindowClosed(WindowId),
    Overview,
    Disconnected,
}

impl State {
    fn apply(&mut self, event: Event) -> Change {
        match event {
            Event::Workspaces(mut workspaces) => {
                workspaces.sort_by_key(|workspace| workspace.idx);
                self.workspaces = workspaces;
                Change::Workspaces
            }
            Event::WorkspaceActivated { id, focused } => {
                if let Some(target) = self.workspaces.iter().find(|workspace| workspace.id == id) {
                    let output = target.output.clone();
                    for workspace in &mut self.workspaces {
                        if workspace.output == output {
                            workspace.is_active = workspace.id == id;
                        }
                        if focused {
                            workspace.is_focused = workspace.id == id;
                        }
                    }
                }
                Change::Workspaces
            }
            Event::Windows(windows) => {
                self.windows = windows;
                Change::Windows
            }
            Event::WindowChanged(window) => {
                if let Some(existing) = self.windows.iter_mut().find(|item| item.id == window.id) {
                    *existing = window;
                } else {
                    self.windows.push(window);
                }
                Change::Windows
            }
            Event::WindowClosed(id) => {
                self.windows.retain(|window| window.id != id);
                Change::WindowClosed(id)
            }
            Event::WindowFocused(id) => {
                for window in &mut self.windows {
                    window.is_focused = Some(window.id) == id;
                }
                Change::Windows
            }
            Event::Overview(open) => {
                self.overview_open = open;
                Change::Overview
            }
        }
    }
}

type Observer = dyn Fn(&State, Change);

pub(crate) struct Live {
    state: RefCell<State>,
    observers: RefCell<Vec<Weak<Observer>>>,
    reader: RefCell<Option<glib::JoinHandle<()>>>,
}

impl Live {
    pub(crate) fn with_state(&self, callback: impl FnOnce(&State)) {
        callback(&self.state.borrow());
    }

    pub fn overview_open(&self) -> bool {
        self.state.borrow().overview_open
    }

    pub(crate) fn focused_workspace(&self, id: WorkspaceId) -> Option<(Option<String>, bool)> {
        let state = self.state.borrow();
        if state.overview_open {
            return None;
        }
        let workspace = state
            .workspaces
            .iter()
            .find(|workspace| workspace.id == id && workspace.is_focused)?;
        let empty = !state
            .windows
            .iter()
            .any(|window| window.workspace_id == Some(id));
        Some((workspace.output.clone(), empty))
    }

    fn notify(&self, change: Change) {
        let callbacks: Vec<_> = {
            let mut observers = self.observers.borrow_mut();
            observers.retain(|callback| callback.strong_count() != 0);
            observers.iter().filter_map(Weak::upgrade).collect()
        };
        let state = self.state.borrow();
        for callback in callbacks {
            callback(&state, change);
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.get_mut().take() {
            reader.abort();
        }
    }
}

thread_local! {
    static LIVE: RefCell<Weak<Live>> = RefCell::new(Weak::new());
}

pub(crate) fn live() -> Rc<Live> {
    LIVE.with(|slot| {
        if let Some(existing) = slot.borrow().upgrade() {
            return existing;
        }
        let live = Rc::new(Live {
            state: RefCell::default(),
            observers: RefCell::default(),
            reader: RefCell::default(),
        });
        slot.replace(Rc::downgrade(&live));
        let weak = Rc::downgrade(&live);
        let reader = glib::spawn_future_local(async move {
            loop {
                let Ok(backend) = active() else { break };
                let weak_events = weak.clone();
                let _ = backend
                    .events(Rc::new(move |event| {
                        if let Some(live) = weak_events.upgrade() {
                            let change = live.state.borrow_mut().apply(event);
                            live.notify(change);
                        }
                    }))
                    .await;
                if let Some(live) = weak.upgrade() {
                    live.state.replace(State::default());
                    live.notify(Change::Disconnected);
                } else {
                    break;
                }
                glib::timeout_future(Duration::from_secs(1)).await;
            }
        });
        live.reader.replace(Some(reader));
        live
    })
}

pub(crate) fn observe(
    window: &gtk::ApplicationWindow,
    callback: impl Fn(&State, Change) + 'static,
) {
    let observation = RefCell::new(Some(observe_session(callback)));
    window.connect_unrealize(move |_| {
        observation.take();
    });
}

pub(crate) fn observe_session(
    callback: impl Fn(&State, Change) + 'static,
) -> (Rc<Live>, Rc<Observer>) {
    let live = live();
    let callback: Rc<Observer> = Rc::new(callback);
    callback(&live.state.borrow(), Change::Initial);
    let mut observers = live.observers.borrow_mut();
    observers.retain(|observer| observer.strong_count() != 0);
    observers.push(Rc::downgrade(&callback));
    drop(observers);
    (live, callback)
}
