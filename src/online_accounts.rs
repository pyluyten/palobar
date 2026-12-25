use crate::config::{read_config, update_config};
use glib::variant::ToVariant;
use gtk::{gio, glib};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MAX_FEED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Calendar {
    pub id: String,
    pub name: String,
    pub color: String,
    pub enabled: bool,
}

pub(crate) struct CalendarStatus {
    pub calendar: Calendar,
    pub last_sync: Option<String>,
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
            let last_sync = fs::metadata(cache_path(&calendar.id)?)
                .and_then(|metadata| metadata.modified())
                .ok()
                .map(|time| {
                    chrono::DateTime::<chrono::Local>::from(time)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                });
            Ok(CalendarStatus {
                calendar,
                last_sync,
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

// A missing item is already removed. Distinguish it from a locked or unavailable service.
fn secret_absent(id: &str) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let attributes = BTreeMap::from([("application", "io.Palobar"), ("calendar", id)]);
    let result = bus.call_sync(
        Some("org.freedesktop.secrets"),
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
        "SearchItems",
        Some(&(attributes,).to_variant()),
        Some(glib::VariantTy::new("(aoao)").unwrap()),
        gio::DBusCallFlags::NO_AUTO_START,
        2000,
        gio::Cancellable::NONE,
    );
    result.is_ok_and(|reply| {
        reply.child_value(0).n_children() == 0 && reply.child_value(1).n_children() == 0
    })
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
    // Keep the configuration until the secret has been removed successfully.
    clear_secret(id)?;
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(
                "Could not delete the calendar cache. Try removing the calendar again.".into(),
            )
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

fn download(url: &str) -> Result<Vec<u8>, String> {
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
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start the calendar download.")?;
    // Send the private URL through stdin, not the process arguments or logs.
    let escaped = url.replace('\\', "\\\\").replace('"', "\\\"");
    let write = child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("url = \"{escaped}\"\n").as_bytes());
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
        return Err("The calendar download failed or exceeded the 16 MiB size limit.".into());
    }
    let status = child
        .wait()
        .map_err(|_| "Could not download the calendar.")?;
    if write.is_err() || !status.success() {
        return Err(
            "Could not download the calendar. Check the URL and network connection.".into(),
        );
    }
    Ok(bytes)
}

fn save_cache(path: PathBuf, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("Invalid calendar cache path.")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| "Could not create the calendar cache directory.")?;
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

pub(crate) fn sync(id: &str) -> Result<usize, String> {
    let path = cache_path(id)?;
    let url = lookup_secret(id)?;
    let bytes = download(&url)?;
    let count = event_count(&bytes)?;
    save_cache(path, &bytes)?;
    Ok(count)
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
    fn calendar_urls_require_https_and_no_embedded_whitespace() {
        assert_eq!(
            normalized_url("webcal://example.com/feed.ics"),
            Ok("https://example.com/feed.ics".into())
        );
        assert!(normalized_url("http://example.com/feed.ics").is_err());
        assert!(normalized_url("https://example.com/\nurl=example.com").is_err());
    }
}
