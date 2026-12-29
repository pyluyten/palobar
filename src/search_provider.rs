use gtk::prelude::*;
use gtk::{gio, glib};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const INTERFACE: &str = "org.gnome.Shell.SearchProvider2";
const GROUP: &str = "Shell Search Provider";
const TIMEOUT_MS: i32 = 5_000;
const MAX_RESULTS: usize = 20;
const USAGE: &str = "Usage: palobar search [--provider DESKTOP_ID] QUERY...\n       palobar search [--provider DESKTOP_ID] --subsearch QUERY1 QUERY2...\n       palobar search --list\n       palobar search --activate DESKTOP_ID RESULT_ID QUERY...\nEach argument after --subsearch is one complete query. Use an empty argument to clear the search.";

type Metadata = HashMap<String, glib::Variant>;

#[derive(Clone, Debug)]
pub(crate) struct Provider {
    pub(crate) desktop_id: String,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    bus_name: String,
    object_path: String,
    default_disabled: bool,
    auto_start: bool,
    descriptor: PathBuf,
}

impl Provider {
    fn read(path: &Path) -> Result<Self, String> {
        let file = glib::KeyFile::new();
        file.load_from_file(path, glib::KeyFileFlags::NONE)
            .map_err(|error| error.to_string())?;
        let version = file.integer(GROUP, "Version").unwrap_or(1);
        if version != 2 {
            return Err(format!(
                "Unsupported search provider version {version}; expected 2."
            ));
        }
        let field = |key| {
            file.string(GROUP, key)
                .map(|value| value.to_string())
                .map_err(|error| format!("Missing or invalid {key}: {error}"))
        };
        let desktop_id = field("DesktopId")?;
        let bus_name = field("BusName")?;
        let object_path = field("ObjectPath")?;
        if desktop_id.is_empty()
            || !gio::dbus_is_name(&bus_name)
            || !glib::Variant::is_object_path(&object_path)
        {
            return Err("Invalid desktop ID, D-Bus name or object path.".into());
        }
        let app = gio::DesktopAppInfo::new(&desktop_id);
        let name = app
            .as_ref()
            .map(|app| app.display_name().to_string())
            .unwrap_or_else(|| desktop_id.clone());
        let icon = app
            .and_then(|app| app.icon())
            .and_then(|icon| icon.to_string())
            .map(|icon| icon.to_string());
        Ok(Self {
            desktop_id,
            name,
            icon,
            bus_name,
            object_path,
            default_disabled: file.boolean(GROUP, "DefaultDisabled").unwrap_or(false),
            auto_start: file.boolean(GROUP, "AutoStart").unwrap_or(true),
            descriptor: path.to_owned(),
        })
    }

    async fn call(
        &self,
        bus: &gio::DBusConnection,
        method: &str,
        parameters: &glib::Variant,
        reply_type: &str,
    ) -> Result<glib::Variant, String> {
        let flags = if self.auto_start {
            gio::DBusCallFlags::NONE
        } else {
            gio::DBusCallFlags::NO_AUTO_START
        };
        bus.call_future(
            Some(&self.bus_name),
            &self.object_path,
            INTERFACE,
            method,
            Some(parameters),
            Some(glib::VariantTy::new(reply_type).expect("SearchProvider2 reply signature")),
            flags,
            TIMEOUT_MS,
        )
        .await
        .map_err(|error| format!("{method}: {error}"))
    }

    async fn initial_results(
        &self,
        bus: &gio::DBusConnection,
        terms: &[String],
    ) -> Result<Vec<String>, String> {
        self.call(bus, "GetInitialResultSet", &(terms,).to_variant(), "(as)")
            .await?
            .get::<(Vec<String>,)>()
            .map(|(ids,)| ids)
            .ok_or_else(|| "GetInitialResultSet: invalid result IDs.".into())
    }

    async fn subsearch_results(
        &self,
        bus: &gio::DBusConnection,
        previous: &[String],
        terms: &[String],
    ) -> Result<Vec<String>, String> {
        self.call(
            bus,
            "GetSubsearchResultSet",
            &(previous, terms).to_variant(),
            "(as)",
        )
        .await?
        .get::<(Vec<String>,)>()
        .map(|(ids,)| ids)
        .ok_or_else(|| "GetSubsearchResultSet: invalid result IDs.".into())
    }

    async fn result_metadata(
        &self,
        bus: &gio::DBusConnection,
        ids: &[String],
    ) -> Result<Vec<Metadata>, String> {
        self.call(bus, "GetResultMetas", &(ids,).to_variant(), "(aa{sv})")
            .await?
            .get::<(Vec<Metadata>,)>()
            .map(|(metadata,)| metadata)
            .ok_or_else(|| "GetResultMetas: invalid metadata.".into())
    }

    async fn activate(
        &self,
        bus: &gio::DBusConnection,
        id: &str,
        terms: &[String],
    ) -> Result<(), String> {
        // Refresh the provider's result set so it may resolve IDs after being activated on demand.
        let ids = self.initial_results(bus, terms).await?;
        if !ids.iter().any(|result| result == id) {
            return Err("The result ID is no longer present for this query.".into());
        }
        self.activate_result(bus, id, terms, 0).await
    }

    pub(crate) async fn activate_result(
        &self,
        bus: &gio::DBusConnection,
        id: &str,
        terms: &[String],
        timestamp: u32,
    ) -> Result<(), String> {
        self.call(
            bus,
            "ActivateResult",
            &(id, terms, timestamp).to_variant(),
            "()",
        )
        .await?;
        Ok(())
    }
}

#[derive(Default)]
struct Discovery {
    providers: Vec<Provider>,
    warnings: Vec<String>,
}

fn discover_from(roots: impl IntoIterator<Item = PathBuf>) -> Discovery {
    let mut discovery = Discovery::default();
    let mut desktops = HashSet::new();
    let mut endpoints = HashSet::new();
    for root in roots {
        let directory = root.join("gnome-shell/search-providers");
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                discovery
                    .warnings
                    .push(format!("{}: {error}", directory.display()));
                continue;
            }
        };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "ini"))
            .collect();
        files.sort();
        for path in files {
            match Provider::read(&path) {
                Ok(provider) => {
                    let endpoint = (provider.bus_name.clone(), provider.object_path.clone());
                    if desktops.contains(&provider.desktop_id) || endpoints.contains(&endpoint) {
                        continue;
                    }
                    desktops.insert(provider.desktop_id.clone());
                    endpoints.insert(endpoint);
                    discovery.providers.push(provider);
                }
                Err(error) => discovery
                    .warnings
                    .push(format!("{}: {error}", path.display())),
            }
        }
    }
    discovery.providers.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.desktop_id.cmp(&b.desktop_id))
    });
    discovery
}

fn discover() -> Discovery {
    discover_from(std::iter::once(glib::user_data_dir()).chain(glib::system_data_dirs()))
}

#[derive(Clone)]
pub(crate) struct ConfiguredProvider {
    pub(crate) provider: Provider,
    pub(crate) enabled: bool,
}

fn config_file() -> gio::File {
    gio::File::for_path(glib::user_config_dir().join("palobar/config.json"))
}

fn enabled(config: &serde_json::Value, id: &str) -> bool {
    config["research"]["searchProviders"][id]
        .as_bool()
        .unwrap_or(true)
}

pub(crate) fn configured_providers() -> Result<Vec<ConfiguredProvider>, String> {
    let (config, _) =
        crate::config::read_config(&config_file()).map_err(|error| error.to_string())?;
    Ok(discover()
        .providers
        .into_iter()
        .map(|provider| {
            let enabled = enabled(&config, &provider.desktop_id);
            ConfiguredProvider { provider, enabled }
        })
        .collect())
}

pub(crate) fn set_enabled(id: &str, value: bool) -> Result<(), String> {
    std::fs::create_dir_all(glib::user_config_dir().join("palobar"))
        .map_err(|error| error.to_string())?;
    crate::config::update_config(&config_file(), |config| {
        let research = &mut config["research"];
        if research.is_null() {
            *research = serde_json::json!({});
        }
        let research = research
            .as_object_mut()
            .ok_or("Research settings must be an object.")?;
        let providers = research
            .entry("searchProviders")
            .or_insert_with(|| serde_json::json!({}));
        let providers = providers
            .as_object_mut()
            .ok_or("Search provider settings must be an object.")?;
        providers.insert(id.to_owned(), value.into());
        Ok(true)
    })
    .map_err(|error| error.to_string())
}

fn field(metadata: &Metadata, key: &str) -> Option<String> {
    metadata.get(key)?.get::<String>()
}

#[derive(Clone)]
pub(crate) enum ResultIcon {
    GIcon(gio::Icon),
    ImageData(glib::Variant),
}

impl ResultIcon {
    fn description(&self) -> String {
        match self {
            Self::GIcon(icon) => icon
                .to_string()
                .filter(|name| name.len() <= 256)
                .map(|name| name.to_string())
                .unwrap_or_else(|| "Serialized GIcon".into()),
            Self::ImageData(_) => "Embedded bitmap".into(),
        }
    }

    pub(crate) fn set_image(&self, image: &gtk::Image) -> bool {
        match self {
            Self::GIcon(icon) => {
                image.set_from_gicon(icon);
                true
            }
            Self::ImageData(data) => {
                let Some((width, height, stride, alpha, bits, channels, bytes)) =
                    data.get::<(i32, i32, i32, bool, i32, i32, Vec<u8>)>()
                else {
                    return false;
                };
                if !(1..=512).contains(&width)
                    || !(1..=512).contains(&height)
                    || bits != 8
                    || channels != if alpha { 4 } else { 3 }
                    || stride < width * channels
                    || stride > 4096
                    || bytes.len() < stride as usize * height as usize
                {
                    return false;
                }
                let format = if alpha {
                    gtk::gdk::MemoryFormat::R8g8b8a8
                } else {
                    gtk::gdk::MemoryFormat::R8g8b8
                };
                let texture = gtk::gdk::MemoryTexture::new(
                    width,
                    height,
                    format,
                    &glib::Bytes::from_owned(bytes),
                    stride as usize,
                );
                image.set_paintable(Some(&texture));
                true
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) icon: Option<ResultIcon>,
    pub(crate) clipboard_text: Option<String>,
    has_metadata: bool,
}

impl Hit {
    fn from_metadata(id: String, metadata: Option<&Metadata>) -> Self {
        let name = metadata
            .and_then(|meta| field(meta, "name"))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| id.clone());
        let icon = metadata.and_then(|meta| {
            meta.get("icon")
                .and_then(gio::Icon::deserialize)
                .map(ResultIcon::GIcon)
                .or_else(|| {
                    field(meta, "gicon")
                        .and_then(|name| gio::Icon::for_string(&name).ok())
                        .map(ResultIcon::GIcon)
                })
                .or_else(|| meta.get("icon-data").cloned().map(ResultIcon::ImageData))
        });
        Self {
            id,
            name,
            description: metadata.and_then(|meta| field(meta, "description")),
            icon,
            clipboard_text: metadata
                .and_then(|meta| field(meta, "clipboardText"))
                .filter(|text| !text.is_empty()),
            has_metadata: metadata.is_some_and(|meta| field(meta, "name").is_some()),
        }
    }
}

pub(crate) struct Report {
    pub(crate) provider: Provider,
    pub(crate) returned_ids: Option<Vec<String>>,
    previous_count: Option<usize>,
    subsearch_error: Option<String>,
    pub(crate) hits: Vec<Hit>,
    pub(crate) error: Option<String>,
    elapsed: Duration,
}

impl Report {
    fn total(&self) -> usize {
        self.returned_ids.as_ref().map_or(0, Vec::len)
    }
}

pub(crate) async fn search_provider(
    provider: Provider,
    bus: gio::DBusConnection,
    terms: Vec<String>,
    previous: Option<Vec<String>>,
    limit: usize,
) -> Report {
    let start = Instant::now();
    let mut report = Report {
        provider,
        returned_ids: None,
        previous_count: previous.as_ref().map(Vec::len),
        subsearch_error: None,
        hits: Vec::new(),
        error: None,
        elapsed: Duration::ZERO,
    };
    let ids = if let Some(previous) = previous {
        match report
            .provider
            .subsearch_results(&bus, &previous, &terms)
            .await
        {
            Ok(ids) => Ok(ids),
            Err(error) => {
                report.subsearch_error = Some(error);
                report.provider.initial_results(&bus, &terms).await
            }
        }
    } else {
        report.provider.initial_results(&bus, &terms).await
    };
    match ids {
        Ok(ids) => {
            // Keep the entire ID set for the next subsearch, even when only a few results are displayed.
            let visible = &ids[..ids.len().min(limit)];
            if !visible.is_empty() {
                let mut metadata = HashMap::new();
                match report.provider.result_metadata(&bus, visible).await {
                    Ok(entries) => {
                        for entry in entries {
                            if let Some(id) = field(&entry, "id") {
                                metadata.insert(id, entry);
                            }
                        }
                    }
                    Err(error) => report.error = Some(error),
                }
                report.hits = visible
                    .iter()
                    .map(|id| Hit::from_metadata(id.clone(), metadata.get(id)))
                    .collect();
            }
            report.returned_ids = Some(ids);
        }
        Err(error) => report.error = Some(error),
    }
    report.elapsed = start.elapsed();
    report
}

pub(crate) fn is_refinement(previous: &[String], current: &[String]) -> bool {
    let previous = previous.join(" ");
    let current = current.join(" ");
    !previous.is_empty() && current.len() > previous.len() && current.starts_with(&previous)
}

fn printable(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        if character.is_control() {
            result.extend(character.escape_default());
        } else {
            result.push(character);
        }
    }
    result
}

fn print_provider(provider: &Provider) {
    println!(
        "{} ({})",
        printable(&provider.name),
        printable(&provider.desktop_id)
    );
    println!(
        "  D-Bus: {} {}",
        printable(&provider.bus_name),
        printable(&provider.object_path)
    );
    println!(
        "  Descriptor: {}",
        printable(&provider.descriptor.to_string_lossy())
    );
    println!(
        "  DefaultDisabled: {} · AutoStart: {}",
        provider.default_disabled, provider.auto_start
    );
}

fn print_report(report: &Report) {
    println!();
    println!(
        "{} ({}) · {} ms",
        printable(&report.provider.name),
        printable(&report.provider.desktop_id),
        report.elapsed.as_millis()
    );
    if let Some(count) = report.previous_count {
        println!("  Method: GetSubsearchResultSet ({count} previous IDs)");
        if let Some(error) = &report.subsearch_error {
            println!(
                "  Subsearch error: {}. Retrying with GetInitialResultSet.",
                printable(error)
            );
        }
    } else {
        println!("  Method: GetInitialResultSet");
    }
    if report.provider.default_disabled {
        println!("  DefaultDisabled: true (included in this explicit test)");
    }
    if let Some(error) = &report.error {
        println!("  Error: {}", printable(error));
    }
    println!(
        "  {} result(s){}",
        report.total(),
        if report.total() > MAX_RESULTS {
            format!(" (showing the first {MAX_RESULTS})")
        } else {
            String::new()
        }
    );
    for hit in &report.hits {
        println!("  - {}", printable(&hit.name));
        println!("    ID: {:?}", hit.id);
        if !hit.has_metadata {
            println!("    Metadata unavailable");
        }
        if let Some(description) = &hit.description {
            println!("    Description: {}", printable(description));
        }
        if let Some(icon) = &hit.icon {
            println!("    Icon: {}", printable(&icon.description()));
        }
        if hit.clipboard_text.is_some() {
            println!("    Clipboard text available");
        }
    }
}

enum Mode {
    List,
    Query {
        provider: Option<String>,
        queries: Vec<Vec<String>>,
    },
    Activate {
        provider: String,
        id: String,
        terms: Vec<String>,
    },
}

fn terms(args: &[String]) -> Result<Vec<String>, String> {
    let words: Vec<_> = args
        .iter()
        .flat_map(|arg| arg.split_whitespace().map(str::to_owned))
        .collect();
    if words.is_empty() {
        Err("Enter a search query.".into())
    } else {
        Ok(words)
    }
}

fn progressive_queries(args: &[String]) -> Result<Vec<Vec<String>>, String> {
    if args.is_empty() {
        return Err("Enter at least one query after --subsearch.".into());
    }
    Ok(args
        .iter()
        .map(|query| query.split_whitespace().map(str::to_owned).collect())
        .collect())
}

fn parse_args(args: &[String]) -> Result<Mode, String> {
    match args {
        [flag] if flag == "--list" => Ok(Mode::List),
        [flag, provider, id, query @ ..] if flag == "--activate" => Ok(Mode::Activate {
            provider: provider.clone(),
            id: id.clone(),
            terms: terms(query)?,
        }),
        [flag, provider, subsearch, queries @ ..]
            if flag == "--provider" && subsearch == "--subsearch" =>
        {
            Ok(Mode::Query {
                provider: Some(provider.clone()),
                queries: progressive_queries(queries)?,
            })
        }
        [subsearch, flag, provider, queries @ ..]
            if subsearch == "--subsearch" && flag == "--provider" =>
        {
            Ok(Mode::Query {
                provider: Some(provider.clone()),
                queries: progressive_queries(queries)?,
            })
        }
        [flag, queries @ ..] if flag == "--subsearch" => Ok(Mode::Query {
            provider: None,
            queries: progressive_queries(queries)?,
        }),
        [flag, provider, query @ ..] if flag == "--provider" => Ok(Mode::Query {
            provider: Some(provider.clone()),
            queries: vec![terms(query)?],
        }),
        [flag, query @ ..] if flag == "--" => Ok(Mode::Query {
            provider: None,
            queries: vec![terms(query)?],
        }),
        [flag, ..] if flag.starts_with("--") => {
            Err(format!("Unknown or incomplete option: {flag}"))
        }
        _ => Ok(Mode::Query {
            provider: None,
            queries: vec![terms(args)?],
        }),
    }
}

async fn search_queries(
    providers: &[Provider],
    bus: &gio::DBusConnection,
    queries: Vec<Vec<String>>,
) -> Result<(), String> {
    let mut previous_terms = Vec::new();
    let mut previous_results = HashMap::<String, Vec<String>>::new();
    let mut attempted = false;
    let mut success = false;
    for (index, terms) in queries.into_iter().enumerate() {
        if terms.is_empty() {
            println!("\nStep {}: search cleared.", index + 1);
            previous_terms.clear();
            previous_results.clear();
            continue;
        }
        attempted = true;
        let refine = is_refinement(&previous_terms, &terms);
        if !refine {
            previous_results.clear();
        }
        println!(
            "\nStep {}: searching {} provider(s) for {:?}",
            index + 1,
            providers.len(),
            terms.join(" ")
        );
        let tasks: Vec<_> = providers
            .iter()
            .cloned()
            .map(|provider| {
                let previous = previous_results.remove(&provider.desktop_id);
                glib::spawn_future_local(search_provider(
                    provider,
                    bus.clone(),
                    terms.clone(),
                    previous,
                    MAX_RESULTS,
                ))
            })
            .collect();
        previous_results.clear();
        for task in tasks {
            let report = task.await.map_err(|_| "Search worker failed.")?;
            print_report(&report);
            if let Some(ids) = report.returned_ids {
                success = true;
                previous_results.insert(report.provider.desktop_id, ids);
            }
        }
        previous_terms = terms;
    }
    if attempted && !success {
        Err("All search provider requests failed.".into())
    } else {
        Ok(())
    }
}

async fn execute(mode: Mode) -> Result<(), String> {
    let discovery = gio::spawn_blocking(discover)
        .await
        .map_err(|_| "Search provider discovery failed.")?;
    for warning in discovery.warnings {
        eprintln!("[search] {}", printable(&warning));
    }
    let mut providers = discovery.providers;
    if matches!(mode, Mode::List) {
        println!("{} SearchProvider2 provider(s) detected.", providers.len());
        for provider in providers {
            println!();
            print_provider(&provider);
        }
        return Ok(());
    }
    let selected = match &mode {
        Mode::Query { provider, .. } => provider.as_deref(),
        Mode::Activate { provider, .. } => Some(provider.as_str()),
        Mode::List => None,
    };
    if let Some(id) = selected {
        providers.retain(|provider| provider.desktop_id == id || provider.bus_name == id);
    }
    if providers.is_empty() {
        return Err(if selected.is_some() {
            "No matching SearchProvider2 provider detected. Use palobar search --list."
        } else {
            "No SearchProvider2 providers detected in the XDG data directories."
        }
        .into());
    }
    let bus = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| format!("Could not connect to the session bus: {error}"))?;
    match mode {
        Mode::Query { queries, .. } => search_queries(&providers, &bus, queries).await?,
        Mode::Activate { id, terms, .. } => {
            if providers.len() != 1 {
                return Err("The provider identifier is ambiguous. Use its desktop ID.".into());
            }
            providers[0].activate(&bus, &id, &terms).await?;
            println!(
                "Activated {:?} via {}.",
                id,
                printable(&providers[0].desktop_id)
            );
        }
        Mode::List => unreachable!(),
    }
    Ok(())
}

pub(crate) fn run(args: &[OsString]) -> glib::ExitCode {
    let args: Result<Vec<_>, _> = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or("Search arguments must be valid UTF-8.")
        })
        .collect();
    let mode = match args {
        Ok(args) if args.as_slice() == ["--help"] || args.as_slice() == ["-h"] => {
            println!("{USAGE}");
            return glib::ExitCode::SUCCESS;
        }
        Ok(args) => parse_args(&args),
        Err(error) => Err(error.into()),
    };
    let mode = match mode {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("[search] {}\n{USAGE}", printable(&error));
            return glib::ExitCode::FAILURE;
        }
    };
    match glib::MainContext::default().block_on(execute(mode)) {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[search] {}", printable(&error));
            glib::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_version_two_and_respects_data_directory_precedence() {
        let root = std::env::temp_dir().join(format!(
            "palobar-search-test-{}",
            glib::uuid_string_random()
        ));
        let user = root.join("user");
        let system = root.join("system");
        let write = |root: &Path, filename: &str, content: &str| {
            let directory = root.join("gnome-shell/search-providers");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join(filename), content).unwrap();
        };
        let valid = "[Shell Search Provider]\nDesktopId=org.example.PalobarSearch.desktop\nBusName=org.example.PalobarSearch\nObjectPath=/org/example/Search\nVersion=2\nDefaultDisabled=true\nAutoStart=false\n";
        write(&user, "example.ini", valid);
        write(
            &system,
            "duplicate.ini",
            &valid.replace("AutoStart=false", "AutoStart=true"),
        );
        write(&system, "old.ini", &valid.replace("Version=2", "Version=1"));
        write(
            &system,
            "invalid.ini",
            &valid.replace("ObjectPath=/org/example/Search", "ObjectPath=invalid"),
        );
        let discovery = discover_from([user, system]);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(discovery.providers.len(), 1);
        assert_eq!(
            discovery.providers[0].desktop_id,
            "org.example.PalobarSearch.desktop"
        );
        assert!(discovery.providers[0].default_disabled);
        assert!(!discovery.providers[0].auto_start);
        assert_eq!(discovery.warnings.len(), 2);
    }

    #[test]
    fn metadata_preserves_ids_and_missing_metadata() {
        let metadata = Metadata::from([
            ("id".into(), "result-1".to_variant()),
            ("name".into(), "Example result".to_variant()),
            ("description".into(), "Description".to_variant()),
            ("gicon".into(), "folder-symbolic".to_variant()),
            ("clipboardText".into(), "copy me".to_variant()),
        ]);
        let hit = Hit::from_metadata("result-1".into(), Some(&metadata));
        assert_eq!(hit.id, "result-1");
        assert_eq!(hit.name, "Example result");
        assert_eq!(
            hit.icon.as_ref().map(ResultIcon::description).as_deref(),
            Some("folder-symbolic")
        );
        assert_eq!(hit.clipboard_text.as_deref(), Some("copy me"));
        let missing = Hit::from_metadata("result-2".into(), None);
        assert_eq!(missing.name, "result-2");
        assert!(!missing.has_metadata);
    }

    #[test]
    fn search_providers_are_enabled_by_default_and_individually_configurable() {
        let config = serde_json::json!({"research": {"searchProviders": {"org.example.Disabled.desktop": false, "org.example.Enabled.desktop": true}}});
        assert!(enabled(&serde_json::json!({}), "org.example.New.desktop"));
        assert!(!enabled(&config, "org.example.Disabled.desktop"));
        assert!(enabled(&config, "org.example.Enabled.desktop"));
        assert!(enabled(&config, "org.example.New.desktop"));
    }

    #[test]
    fn detects_only_extended_queries_as_subsearches() {
        let words = |query: &str| {
            query
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert!(is_refinement(&words("cal"), &words("calculator")));
        assert!(is_refinement(&words("file"), &words("file manager")));
        assert!(!is_refinement(&words("calculator"), &words("cal")));
        assert!(!is_refinement(&words("calc"), &words("calendar")));
        assert!(!is_refinement(&words("calc"), &words("calc")));
        assert!(!is_refinement(&words(""), &words("calc")));
    }

    #[test]
    fn parses_progressive_queries_and_clear_steps() {
        let args = [
            "--provider",
            "org.example.desktop",
            "--subsearch",
            "file",
            "file manager",
            "",
            "calc",
        ]
        .map(str::to_owned);
        let Mode::Query { provider, queries } = parse_args(&args).unwrap() else {
            panic!("expected query mode")
        };
        assert_eq!(provider.as_deref(), Some("org.example.desktop"));
        assert_eq!(
            queries,
            [vec!["file"], vec!["file", "manager"], vec![], vec!["calc"]]
        );
    }

    #[test]
    #[ignore = "requires an isolated session bus"]
    fn talks_to_a_search_provider_over_dbus() {
        use std::{cell::Cell, rc::Rc};
        glib::MainContext::default().block_on(async {
            let bus = gio::bus_get_future(gio::BusType::Session).await.unwrap();
            let name = bus.unique_name().unwrap().to_string();
            let path = "/io/Palobar/TestSearch";
            let interface = gio::DBusNodeInfo::for_xml(&format!(r#"<node><interface name="{INTERFACE}">
                <method name="GetInitialResultSet"><arg type="as" direction="in"/><arg type="as" direction="out"/></method>
                <method name="GetSubsearchResultSet"><arg type="as" direction="in"/><arg type="as" direction="in"/><arg type="as" direction="out"/></method>
                <method name="GetResultMetas"><arg type="as" direction="in"/><arg type="aa{{sv}}" direction="out"/></method>
                <method name="ActivateResult"><arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="in"/></method>
                </interface></node>"#)).unwrap().lookup_interface(INTERFACE).unwrap();
            let activated = Rc::new(Cell::new(false));
            let registration = bus.register_object(path, &interface).method_call({
                let activated = activated.clone();
                move |_, _, _, _, method, parameters, invocation| {
                    match method {
                        "GetInitialResultSet" => {
                            let (terms,) = parameters.get::<(Vec<String>,)>().unwrap();
                            assert_eq!(terms, ["test", "query"]);
                            let ids: Vec<_> = (1..=25).map(|id| format!("result-{id}")).collect();
                            invocation.return_value(Some(&(ids,).to_variant()));
                        }
                        "GetSubsearchResultSet" => {
                            let (previous, terms) = parameters.get::<(Vec<String>, Vec<String>)>().unwrap();
                            assert_eq!(previous.len(), 25);
                            assert_eq!(previous[24], "result-25");
                            assert_eq!(terms, ["test", "querying"]);
                            invocation.return_value(Some(&(vec!["result-25", "result-1"],).to_variant()));
                        }
                        "GetResultMetas" => {
                            let (ids,) = parameters.get::<(Vec<String>,)>().unwrap();
                            assert!(ids.len() <= MAX_RESULTS);
                            // Return results out of order to verify metadata is associated by ID.
                            let entries: Vec<_> = ids.iter().rev().map(|id| Metadata::from([
                                ("id".into(), id.to_variant()),
                                ("name".into(), format!("Name {id}").to_variant()),
                            ])).collect();
                            invocation.return_value(Some(&(entries,).to_variant()));
                        }
                        "ActivateResult" => {
                            let (id, terms, timestamp) = parameters.get::<(String, Vec<String>, u32)>().unwrap();
                            assert_eq!(id, "result-1");
                            assert_eq!(terms, ["test", "query"]);
                            assert_eq!(timestamp, 0);
                            activated.set(true);
                            invocation.return_value(Some(&().to_variant()));
                        }
                        _ => invocation.return_dbus_error("io.Palobar.TestError", "Unexpected method"),
                    }
                }
            }).build().unwrap();
            let provider = Provider { desktop_id: "io.Palobar.Test.desktop".into(), name: "Test".into(), icon: None, bus_name: name, object_path: path.into(), default_disabled: false, auto_start: false, descriptor: PathBuf::new() };
            let terms = vec!["test".into(), "query".into()];
            let report = search_provider(provider.clone(), bus.clone(), terms.clone(), None, MAX_RESULTS).await;
            assert!(report.error.is_none(), "{:?}", report.error);
            assert_eq!(report.total(), 25);
            assert_eq!(report.hits.len(), MAX_RESULTS);
            assert_eq!(report.hits[0].name, "Name result-1");
            assert_eq!(report.hits[1].name, "Name result-2");
            let refined = search_provider(provider.clone(), bus.clone(), vec!["test".into(), "querying".into()], report.returned_ids, MAX_RESULTS).await;
            assert!(refined.error.is_none());
            assert!(refined.subsearch_error.is_none());
            assert_eq!(refined.previous_count, Some(25));
            assert_eq!(refined.total(), 2);
            assert_eq!(refined.hits[0].name, "Name result-25");
            provider.activate(&bus, "result-1", &terms).await.unwrap();
            assert!(activated.get());
            bus.unregister_object(registration).unwrap();
        });
    }
}
