use crate::config::{read_config, update_config};
use glib::variant::ToVariant;
use gtk::prelude::*;
use gtk::{gio, glib};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

const MAX_FEED_BYTES: usize = 16 * 1024 * 1024;
const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
static AUTOMATIC_SYNC: Mutex<()> = Mutex::new(());
static AUTOMATIC_ATTEMPTS: LazyLock<Mutex<HashMap<String, SystemTime>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Calendar {
    pub id: String,
    pub name: String,
    pub color: String,
    pub enabled: bool,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct CalendarStatus {
    pub calendar: Calendar,
    pub last_sync: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct SyncMetadata {
    last_sync: SystemTime,
    cache_modified: SystemTime,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl SyncMetadata {
    fn load(path: &Path) -> Option<Self> {
        let cache_modified = fs::metadata(path).ok()?.modified().ok()?;
        let mut metadata = fs::read(path.with_extension("json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|metadata| metadata.cache_modified == cache_modified)
            .unwrap_or(Self {
                last_sync: cache_modified,
                cache_modified,
                etag: None,
                last_modified: None,
            });
        metadata.etag = metadata.etag.filter(|value| valid_header_value(value));
        metadata.last_modified = metadata
            .last_modified
            .filter(|value| valid_header_value(value));
        Some(metadata)
    }

    fn is_due(&self, now: SystemTime) -> bool {
        now.duration_since(self.last_sync)
            .map_or(true, |elapsed| elapsed >= SYNC_INTERVAL)
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self)
            .map_err(|_| "Could not encode calendar synchronization metadata.")?;
        save_cache(path.with_extension("json"), &bytes)
    }
}

pub(crate) enum SyncResult {
    Updated(usize),
    NotModified,
}

fn config_file() -> gio::File {
    gio::File::for_path(glib::user_config_dir().join("palobar/config.json"))
}

fn calendars(config: &serde_json::Value) -> Result<Vec<Calendar>, serde_json::Error> {
    if config["calendars"].is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(config["calendars"].clone())
}

fn cache_path(id: &str) -> Result<PathBuf, String> {
    if !glib::uuid_string_is_valid(id) {
        return Err("Invalid calendar identifier.".into());
    }
    Ok(glib::user_cache_dir()
        .join("palobar/calendars")
        .join(format!("{id}.ics")))
}

pub(crate) fn cached_feed(id: &str) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(cache_path(id)?) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read the calendar cache.".into()),
    };
    let mut bytes = Vec::new();
    file.take((MAX_FEED_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read the calendar cache.")?;
    if bytes.len() > MAX_FEED_BYTES {
        return Err("The calendar cache exceeds the size limit.".into());
    }
    Ok(Some(bytes))
}

pub(crate) fn load() -> Result<Vec<CalendarStatus>, String> {
    let (config, _) = read_config(&config_file()).map_err(|error| error.to_string())?;
    calendars(&config)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|calendar| {
            let metadata = SyncMetadata::load(&cache_path(&calendar.id)?);
            let last_sync = metadata.as_ref().map(|metadata| {
                chrono::DateTime::<chrono::Local>::from(metadata.last_sync)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            });
            Ok(CalendarStatus {
                calendar,
                last_sync,
                etag: metadata.as_ref().and_then(|metadata| metadata.etag.clone()),
                last_modified: metadata.and_then(|metadata| metadata.last_modified),
            })
        })
        .collect()
}

fn change_calendars(change: impl Fn(&mut Vec<Calendar>)) -> Result<(), String> {
    fs::create_dir_all(glib::user_config_dir().join("palobar"))
        .map_err(|error| error.to_string())?;
    update_config(&config_file(), |config| {
        let mut entries = calendars(config)?;
        change(&mut entries);
        config["calendars"] = serde_json::to_value(entries)?;
        Ok(true)
    })
    .map_err(|error| error.to_string())
}

fn secret_command(action: &str, id: &str) -> Result<Command, String> {
    let program = glib::find_program_in_path("secret-tool").ok_or(
        "Install secret-tool (libsecret) and configure a Secret Service provider to store calendar URLs.",
    )?;
    let mut command = Command::new(program);
    command.arg(action);
    if action == "store" {
        command.arg("--label=Palobar calendar URL");
    }
    command.args(["application", "io.Palobar", "calendar", id]);
    command.stderr(Stdio::null());
    Ok(command)
}

fn store_secret(id: &str, url: &str) -> Result<(), String> {
    let mut child = secret_command("store", id)?
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start Secret Service storage.")?;
    let write = child.stdin.take().unwrap().write_all(url.as_bytes());
    let status = child
        .wait()
        .map_err(|_| "Could not store the calendar URL.")?;
    if write.is_err() || !status.success() {
        return Err("Could not store the calendar URL. Check that the Secret Service keyring is available and unlocked.".into());
    }
    Ok(())
}

fn lookup_secret(id: &str) -> Result<String, String> {
    let output = secret_command("lookup", id)?
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "Could not retrieve the calendar URL.")?;
    if !output.status.success() {
        return Err(
            "Could not retrieve the calendar URL. Check the Secret Service keyring.".into(),
        );
    }
    let url = String::from_utf8(output.stdout).map_err(|_| "Invalid stored calendar URL.")?;
    normalized_url(&url)
}

fn clear_secret(id: &str) -> Result<(), String> {
    let status = secret_command("clear", id)?
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|_| "Could not remove the stored calendar URL.")?;
    if !status.success() && !secret_absent(id) {
        return Err("Could not remove the calendar URL. Check the Secret Service keyring.".into());
    }
    Ok(())
}

// SearchItems reports unlocked and locked matches without requesting an unlock.
fn secret_items(id: &str) -> Option<(usize, usize)> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let attributes = BTreeMap::from([("application", "io.Palobar"), ("calendar", id)]);
    let reply = bus
        .call_sync(
            Some("org.freedesktop.secrets"),
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "SearchItems",
            Some(&(attributes,).to_variant()),
            Some(glib::VariantTy::new("(aoao)").unwrap()),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    Some((
        reply.child_value(0).n_children(),
        reply.child_value(1).n_children(),
    ))
}

fn secret_absent(id: &str) -> bool {
    secret_items(id) == Some((0, 0))
}

fn normalized_url(input: &str) -> Result<String, String> {
    let input = input.trim();
    let url = input
        .strip_prefix("webcal://")
        .map_or_else(|| input.to_owned(), |address| format!("https://{address}"));
    if !url.starts_with("https://")
        || url.len() <= 8
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("Enter a valid HTTPS or webcal calendar URL.".into());
    }
    Ok(url)
}

pub(crate) fn add(name: String, url: String, color: String) -> Result<(), String> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err("Enter a calendar name.".into());
    }
    let url = normalized_url(&url)?;
    let id = glib::uuid_string_random().to_string();
    store_secret(&id, &url)?;
    let calendar = Calendar {
        id: id.clone(),
        name,
        color,
        enabled: true,
    };
    if let Err(error) = change_calendars(|entries| entries.push(calendar.clone())) {
        let _ = clear_secret(&id);
        return Err(error);
    }
    Ok(())
}

pub(crate) fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    change_calendars(|entries| {
        if let Some(calendar) = entries.iter_mut().find(|calendar| calendar.id == id) {
            calendar.enabled = enabled;
        }
    })
}

pub(crate) fn set_color(id: &str, color: String) -> Result<(), String> {
    change_calendars(|entries| {
        if let Some(calendar) = entries.iter_mut().find(|calendar| calendar.id == id) {
            calendar.color = color.clone();
        }
    })
}

pub(crate) fn remove(id: &str) -> Result<(), String> {
    let path = cache_path(id)?;
    let _lock = account_lock(&path)?;
    // Keep the configuration until the secret and its cache have been removed.
    clear_secret(id)?;
    for file in [&path, &path.with_extension("json")] {
        match fs::remove_file(file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(
                    "Could not delete the calendar cache. Try removing the calendar again.".into(),
                )
            }
        }
    }
    change_calendars(|entries| entries.retain(|entry| entry.id != id))
}

fn event_count(bytes: &[u8]) -> Result<usize, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| "The response is not a UTF-8 iCalendar feed.")?;
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty());
    if !lines
        .next()
        .is_some_and(|line| line.eq_ignore_ascii_case("BEGIN:VCALENDAR"))
    {
        return Err("The response is not an iCalendar feed.".into());
    }
    let mut components = vec!["VCALENDAR"];
    let mut events = 0;
    for line in lines {
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.eq_ignore_ascii_case("BEGIN") {
            if components.is_empty() {
                return Err("The iCalendar feed contains unexpected components.".into());
            }
            if value.eq_ignore_ascii_case("VEVENT") && components.len() == 1 {
                events += 1;
            }
            components.push(value);
        } else if key.eq_ignore_ascii_case("END") {
            if !components
                .pop()
                .is_some_and(|component| component.eq_ignore_ascii_case(value))
            {
                return Err("The iCalendar feed has mismatched components.".into());
            }
        }
    }
    if !components.is_empty() {
        return Err("The iCalendar feed is incomplete.".into());
    }
    Ok(events)
}

#[derive(Default)]
struct ResponseHeaders {
    status: u16,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn valid_header_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

fn response_headers(bytes: &[u8]) -> ResponseHeaders {
    let mut headers = ResponseHeaders::default();
    for line in String::from_utf8_lossy(bytes).lines() {
        if line.starts_with("HTTP/") {
            // Redirects, proxy CONNECT and informational responses can precede the final response.
            headers = ResponseHeaders {
                status: line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_default(),
                ..Default::default()
            };
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if !valid_header_value(value) {
            continue;
        }
        if name.eq_ignore_ascii_case("ETag") {
            headers.etag = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("Last-Modified") {
            headers.last_modified = Some(value.to_owned());
        }
    }
    headers
}

fn cache_directory(path: &Path) -> Result<&Path, String> {
    let parent = path.parent().ok_or("Invalid calendar cache path.")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| "Could not create the calendar cache directory.")?;
    Ok(parent)
}

fn account_lock(path: &Path) -> Result<fs::File, String> {
    cache_directory(path)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))
        .map_err(|_| "Could not lock the calendar cache.")?;
    // The panel and Preferences may be separate processes. Do not remove the lock file.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("A calendar synchronization is already in progress. Try again shortly.".into());
    }
    Ok(lock)
}

fn curl_config_value(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn download(
    url: &str,
    metadata: Option<&SyncMetadata>,
) -> Result<(ResponseHeaders, Vec<u8>), String> {
    let program =
        glib::find_program_in_path("curl").ok_or("Install curl to synchronize calendars.")?;
    let mut child = Command::new(program)
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "45",
            "--max-filesize",
            "16777216",
            "--globoff",
            "--config",
            "-",
            "--dump-header",
            "/dev/stderr",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start the calendar download.")?;
    // Drain response headers concurrently so even a large header cannot block the body pipe.
    let headers = child.stderr.take().unwrap();
    let header_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        headers
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    // Keep the private URL and validators out of process arguments and logs.
    let mut config = format!("url = {}\n", curl_config_value(url));
    if let Some(metadata) = metadata {
        for (name, value) in [
            ("If-None-Match", &metadata.etag),
            ("If-Modified-Since", &metadata.last_modified),
        ] {
            if let Some(value) = value.as_deref().filter(|value| valid_header_value(value)) {
                config.push_str(&format!(
                    "header = {}\n",
                    curl_config_value(&format!("{name}: {value}"))
                ));
            }
        }
    }
    let write = child.stdin.take().unwrap().write_all(config.as_bytes());
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take((MAX_FEED_BYTES + 1) as u64)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > MAX_FEED_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        let _ = header_reader.join();
        return Err("The calendar download failed or exceeded the 16 MiB size limit.".into());
    }
    let status = child.wait();
    let raw_headers = header_reader
        .join()
        .ok()
        .and_then(Result::ok)
        .filter(|bytes| bytes.len() <= 1024 * 1024)
        .ok_or("Could not read the calendar response headers.")?;
    let status = status.map_err(|_| "Could not download the calendar.")?;
    if write.is_err() || !status.success() {
        return Err(
            "Could not download the calendar. Check the URL and network connection.".into(),
        );
    }
    Ok((response_headers(&raw_headers), bytes))
}

fn save_cache(path: PathBuf, bytes: &[u8]) -> Result<(), String> {
    let parent = cache_directory(&path)?;
    let temporary = parent.join(format!("{}.tmp", glib::uuid_string_random()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
        return Err("Could not save the calendar cache.".into());
    }
    Ok(())
}

fn apply_response(
    path: &Path,
    previous: Option<SyncMetadata>,
    headers: ResponseHeaders,
    bytes: &[u8],
) -> Result<SyncResult, String> {
    let (metadata, result) = match headers.status {
        200 => {
            let count = event_count(bytes)?;
            save_cache(path.to_owned(), bytes)?;
            let cache_modified = fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .map_err(|_| "Could not inspect the calendar cache.")?;
            (
                SyncMetadata {
                    last_sync: SystemTime::now(),
                    cache_modified,
                    etag: headers.etag,
                    last_modified: headers.last_modified,
                },
                SyncResult::Updated(count),
            )
        }
        304 => {
            let mut metadata = previous
                .filter(|metadata| metadata.etag.is_some() || metadata.last_modified.is_some())
                .ok_or("The server returned Not Modified without a valid local calendar.")?;
            metadata.last_sync = SystemTime::now();
            if headers.etag.is_some() {
                metadata.etag = headers.etag;
            }
            if headers.last_modified.is_some() {
                metadata.last_modified = headers.last_modified;
            }
            (metadata, SyncResult::NotModified)
        }
        _ => {
            return Err(format!(
                "Unexpected calendar HTTP status: {}.",
                headers.status
            ))
        }
    };
    metadata.save(path)?;
    Ok(result)
}

fn sync_account(id: &str, automatic: bool) -> Result<Option<SyncResult>, String> {
    let path = cache_path(id)?;
    let _lock = account_lock(&path)?;
    let (config, _) = read_config(&config_file()).map_err(|error| error.to_string())?;
    if !calendars(&config)
        .map_err(|error| error.to_string())?
        .iter()
        .any(|calendar| calendar.id == id && calendar.enabled)
    {
        return Ok(None);
    }
    let previous = SyncMetadata::load(&path);
    if automatic {
        let now = SystemTime::now();
        if previous
            .as_ref()
            .is_some_and(|metadata| !metadata.is_due(now))
        {
            return Ok(None);
        }
        let mut attempts = AUTOMATIC_ATTEMPTS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        attempts.retain(|_, time| {
            now.duration_since(*time)
                .is_ok_and(|elapsed| elapsed < SYNC_INTERVAL)
        });
        if attempts.contains_key(id) || !secret_items(id).is_some_and(|(unlocked, _)| unlocked > 0)
        {
            return Ok(None);
        }
        attempts.insert(id.to_owned(), now);
    }
    let url = lookup_secret(id)?;
    let (headers, bytes) = download(&url, previous.as_ref())?;
    apply_response(&path, previous, headers, &bytes).map(Some)
}

pub(crate) fn sync(id: &str) -> Result<SyncResult, String> {
    sync_account(id, false)?.ok_or_else(|| "The calendar is disabled or was removed.".into())
}

pub(crate) fn sync_due() -> bool {
    let Ok(_batch) = AUTOMATIC_SYNC.try_lock() else {
        return false;
    };
    let Ok((config, _)) = read_config(&config_file()) else {
        return false;
    };
    let Ok(entries) = calendars(&config) else {
        return false;
    };
    let mut updated = false;
    for calendar in entries.into_iter().filter(|calendar| calendar.enabled) {
        match sync_account(&calendar.id, true) {
            Ok(Some(SyncResult::Updated(_))) => updated = true,
            Ok(_) => {}
            Err(error) => {
                // Errors never contain the private feed URL.
                eprintln!("[calendars] Automatic synchronization: {error}");
            }
        }
    }
    updated
}

pub(crate) fn start(app: &gtk::Application) {
    let task = glib::spawn_future_local(async {
        loop {
            let _ = gio::spawn_blocking(sync_due).await;
            glib::timeout_future(SYNC_INTERVAL).await;
        }
    });
    app.connect_shutdown(move |_| task.abort());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_calendar_and_counts_event_components() {
        let feed = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nSUMMARY:Example\r\nBEGIN:VALARM\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert_eq!(event_count(feed), Ok(2));
        assert_eq!(event_count(b"BEGIN:VCALENDAR\nEND:VCALENDAR\n"), Ok(0));
    }

    #[test]
    fn rejects_non_calendar_and_incomplete_downloads() {
        assert!(event_count(b"<html>Not found</html>").is_err());
        assert!(event_count(b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nEND:VCALENDAR").is_err());
        assert!(event_count(b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nEND:VEVENT").is_err());
    }

    #[test]
    fn cache_is_private_and_replaces_previous_download() {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::env::temp_dir().join(format!(
            "palobar-calendar-test-{}",
            glib::uuid_string_random()
        ));
        let path = directory.join("calendar.ics");
        let result = (|| {
            save_cache(path.clone(), b"first")?;
            save_cache(path.clone(), b"second")?;
            assert_eq!(fs::read(&path).unwrap(), b"second");
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
            Ok::<_, String>(())
        })();
        fs::remove_dir_all(directory).unwrap();
        result.unwrap();
    }

    #[test]
    fn reads_only_final_response_validators() {
        let headers = response_headers(b"HTTP/1.1 302 Found\r\nETag: \"redirect\"\r\nLast-Modified: old\r\n\r\nHTTP/2 200\r\neTag: W/\"current\"\r\nLAST-MODIFIED: Fri, 25 Dec 2026 10:00:00 GMT\r\n\r\n");
        assert_eq!(headers.status, 200);
        assert_eq!(headers.etag.as_deref(), Some("W/\"current\""));
        assert_eq!(
            headers.last_modified.as_deref(),
            Some("Fri, 25 Dec 2026 10:00:00 GMT")
        );
        let headers =
            response_headers(b"HTTP/1.1 302 Found\r\nETag: old\r\n\r\nHTTP/2 304\r\n\r\n");
        assert_eq!(headers.status, 304);
        assert!(headers.etag.is_none());
        assert!(!valid_header_value("value\r\ninjected: header"));
        assert_eq!(
            curl_config_value("If-None-Match: W/\"current\""),
            "\"If-None-Match: W/\\\"current\\\"\""
        );
    }

    #[test]
    fn conditional_response_preserves_feed_and_refreshes_sync_time() {
        let directory = std::env::temp_dir().join(format!(
            "palobar-calendar-test-{}",
            glib::uuid_string_random()
        ));
        let path = directory.join("calendar.ics");
        let body = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n";
        let headers = ResponseHeaders {
            status: 200,
            etag: Some("\"v1\"".into()),
            last_modified: Some("Fri, 25 Dec 2026 10:00:00 GMT".into()),
        };
        assert!(matches!(
            apply_response(&path, None, headers, body),
            Ok(SyncResult::Updated(0))
        ));
        let mut metadata = SyncMetadata::load(&path).unwrap();
        let modified = metadata.cache_modified;
        metadata.last_sync = SystemTime::now() - SYNC_INTERVAL;
        metadata.save(&path).unwrap();
        assert!(metadata.is_due(SystemTime::now()));
        assert!(matches!(
            apply_response(
                &path,
                Some(metadata),
                ResponseHeaders {
                    status: 304,
                    ..Default::default()
                },
                b""
            ),
            Ok(SyncResult::NotModified)
        ));
        let metadata = SyncMetadata::load(&path).unwrap();
        assert_eq!(metadata.cache_modified, modified);
        assert_eq!(metadata.etag.as_deref(), Some("\"v1\""));
        assert!(metadata.last_modified.is_some());
        assert!(!metadata.is_due(SystemTime::now()));
        assert_eq!(fs::read(&path).unwrap(), body);
        assert!(apply_response(
            &path,
            Some(metadata.clone()),
            ResponseHeaders {
                status: 200,
                ..Default::default()
            },
            b"invalid"
        )
        .is_err());
        assert_eq!(fs::read(&path).unwrap(), body);
        assert_eq!(
            SyncMetadata::load(&path).unwrap().last_sync,
            metadata.last_sync
        );
        let lock = account_lock(&path).unwrap();
        assert!(account_lock(&path).is_err());
        drop(lock);
        assert!(account_lock(&path).is_ok());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn calendar_urls_require_https_and_no_embedded_whitespace() {
        assert_eq!(
            normalized_url("webcal://example.com/feed.ics"),
            Ok("https://example.com/feed.ics".into())
        );
        assert!(normalized_url("http://example.com/feed.ics").is_err());
        assert!(normalized_url("https://example.com/\nurl=example.com").is_err());
    }
}
