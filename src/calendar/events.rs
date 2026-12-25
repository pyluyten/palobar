use crate::online_accounts::{self, Calendar};
use chrono::{DateTime, Days, Duration, Local, NaiveDate, NaiveDateTime, TimeZone};
use ical::{parser::ical::component::IcalEvent, property::Property, IcalParser};
use rrule::{RRule, RRuleSet, Tz};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone)]
pub(super) struct Event {
    pub title: String,
    pub calendar: String,
    pub color: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
}

impl Event {
    pub fn time_label(&self, day: NaiveDate) -> String {
        if self.all_day {
            return "All day".into();
        }
        if self.start.date() < day {
            if self.end.date() == day {
                return format!("Until {}", self.end.format("%H:%M"));
            }
            return "All day".into();
        }
        if self.end.date() > day || self.end == self.start {
            return self.start.format("%H:%M").to_string();
        }
        format!(
            "{} – {}",
            self.start.format("%H:%M"),
            self.end.format("%H:%M")
        )
    }
}

#[derive(Default)]
pub(super) struct MonthEvents {
    pub days: BTreeMap<NaiveDate, Vec<Event>>,
    pub unavailable: usize,
    pub unsynchronized: usize,
}

pub(super) fn load(first: NaiveDate, end: NaiveDate) -> Result<MonthEvents, String> {
    let mut result = MonthEvents::default();
    for entry in online_accounts::load()? {
        let calendar = entry.calendar;
        if !calendar.enabled {
            continue;
        }
        match online_accounts::cached_feed(&calendar.id) {
            Ok(Some(bytes)) => match parse_feed(&bytes, &calendar, first, end) {
                Ok(events) => {
                    for (day, events) in events {
                        result.days.entry(day).or_default().extend(events);
                    }
                }
                Err(_) => result.unavailable += 1,
            },
            Ok(None) => result.unsynchronized += 1,
            Err(_) => result.unavailable += 1,
        }
    }
    for events in result.days.values_mut() {
        events
            .sort_by(|a, b| (!a.all_day, a.start, &a.title).cmp(&(!b.all_day, b.start, &b.title)));
    }
    Ok(result)
}

fn property<'a>(event: &'a IcalEvent, name: &str) -> Option<&'a Property> {
    event.properties.iter().find(|p| p.name == name)
}

fn value<'a>(event: &'a IcalEvent, name: &str) -> Option<&'a str> {
    property(event, name)?.value.as_deref()
}

fn parameter<'a>(property: &'a Property, name: &str) -> Option<&'a str> {
    property
        .params
        .as_ref()?
        .iter()
        .find(|(key, _)| key == name)?
        .1
        .first()
        .map(String::as_str)
}

fn date_time(property: &Property, value: &str) -> Option<(DateTime<Tz>, bool)> {
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y%m%d") {
        return Some((Tz::UTC.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?), true));
    }
    let (value, timezone) = if let Some(value) = value.strip_suffix('Z') {
        (value, Tz::UTC)
    } else if let Some(timezone) = parameter(property, "TZID") {
        (value, Tz::Tz(timezone.parse::<chrono_tz::Tz>().ok()?))
    } else {
        (value, Tz::LOCAL)
    };
    let date = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    Some((timezone.from_local_datetime(&date).earliest()?, false))
}

fn event_date(event: &IcalEvent, name: &str) -> Option<(DateTime<Tz>, bool)> {
    let property = property(event, name)?;
    date_time(property, property.value.as_deref()?)
}

fn duration(value: &str) -> Option<Duration> {
    let value = value
        .strip_prefix('P')
        .or_else(|| value.strip_prefix("+P"))?;
    let mut seconds = 0i64;
    let mut number = 0i64;
    let mut time = false;
    let mut digits = false;
    for character in value.chars() {
        if let Some(digit) = character.to_digit(10) {
            number = number.checked_mul(10)?.checked_add(i64::from(digit))?;
            digits = true;
            continue;
        }
        if character == 'T' && !time && !digits {
            time = true;
            continue;
        }
        let unit = match (time, character) {
            (false, 'W') => 604800,
            (false, 'D') => 86400,
            (true, 'H') => 3600,
            (true, 'M') => 60,
            (true, 'S') => 1,
            _ => return None,
        };
        if !digits {
            return None;
        }
        seconds = seconds.checked_add(number.checked_mul(unit)?)?;
        number = 0;
        digits = false;
    }
    if digits {
        return None;
    }
    Duration::try_seconds(seconds)
}

fn text(value: &str) -> String {
    let mut result = String::new();
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            match characters.next() {
                Some('n' | 'N') => result.push(' '),
                Some(character) => result.push(character),
                None => result.push('\\'),
            }
        } else {
            result.push(character);
        }
    }
    result
}

fn parse_feed(
    bytes: &[u8],
    calendar: &Calendar,
    first: NaiveDate,
    end: NaiveDate,
) -> Result<BTreeMap<NaiveDate, Vec<Event>>, String> {
    let mut days = BTreeMap::new();
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    for source in IcalParser::new(bytes) {
        let source = source.map_err(|_| "Could not parse an iCalendar feed.")?;
        // A modified or cancelled occurrence replaces the original occurrence from its series.
        let mut overrides: HashMap<&str, Vec<DateTime<Tz>>> = HashMap::new();
        for event in &source.events {
            if let (Some(uid), Some((date, _))) =
                (value(event, "UID"), event_date(event, "RECURRENCE-ID"))
            {
                overrides.entry(uid).or_default().push(date);
            }
        }
        for event in &source.events {
            if value(event, "STATUS").is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"))
            {
                continue;
            }
            let Some((start, all_day)) = event_date(event, "DTSTART") else {
                continue;
            };
            let duration = event_date(event, "DTEND")
                .map(|(end, _)| end.signed_duration_since(start))
                .or_else(|| value(event, "DURATION").and_then(duration))
                .unwrap_or_else(|| {
                    if all_day {
                        Duration::days(1)
                    } else {
                        Duration::zero()
                    }
                });
            if duration < Duration::zero() {
                continue;
            }
            let title = value(event, "SUMMARY")
                .map(text)
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Untitled event".into());
            let exception = property(event, "RECURRENCE-ID").is_some();
            let mut rules = RRuleSet::new(start).rdate(start);
            let mut recurring = false;
            if !exception {
                for property in &event.properties {
                    let Some(value) = property.value.as_deref() else {
                        continue;
                    };
                    match property.name.as_str() {
                        "RRULE" => {
                            if let Ok(rule) = value
                                .parse::<RRule<rrule::Unvalidated>>()
                                .and_then(|rule| rule.validate(start))
                            {
                                rules = rules.rrule(rule);
                                recurring = true;
                            }
                        }
                        "RDATE" | "EXDATE" => {
                            for date in value.split(',').filter_map(|value| {
                                date_time(property, value).map(|(date, _)| date)
                            }) {
                                rules = if property.name == "RDATE" {
                                    rules.rdate(date)
                                } else {
                                    rules.exdate(date)
                                };
                                recurring = true;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(excluded) = value(event, "UID").and_then(|uid| overrides.get(uid)) {
                    for date in excluded {
                        rules = rules.exdate(*date);
                    }
                    recurring = true;
                }
            }
            let mut dates = if recurring {
                let timezone = if all_day { Tz::UTC } else { Tz::LOCAL };
                let Some(range_start) = first
                    .and_hms_opt(0, 0, 0)
                    .and_then(|date| timezone.from_local_datetime(&date).earliest())
                    .and_then(|date| date.checked_sub_signed(duration))
                else {
                    continue;
                };
                let Some(range_end) = end
                    .and_hms_opt(0, 0, 0)
                    .and_then(|date| timezone.from_local_datetime(&date).earliest())
                else {
                    continue;
                };
                rules.after(range_start).before(range_end).all(4096).dates
            } else {
                vec![start]
            };
            dates.sort_unstable();
            dates.dedup();
            for date in dates {
                let Some(event_end) = date.checked_add_signed(duration) else {
                    continue;
                };
                let local = |date: DateTime<Tz>| {
                    if all_day {
                        date.naive_utc()
                    } else {
                        date.with_timezone(&Local).naive_local()
                    }
                };
                let start = local(date);
                let end_time = local(event_end);
                let item = Event {
                    title: title.clone(),
                    calendar: calendar.name.clone(),
                    color: calendar.color.clone(),
                    start,
                    end: end_time,
                    all_day,
                };
                let mut day = first.max(start.date());
                while day < end
                    && (day == start.date()
                        || day
                            .and_hms_opt(0, 0, 0)
                            .is_some_and(|midnight| midnight < end_time))
                {
                    days.entry(day).or_insert_with(Vec::new).push(item.clone());
                    let Some(next) = day.checked_add_days(Days::new(1)) else {
                        break;
                    };
                    day = next;
                }
            }
        }
    }
    Ok(days)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn parse(body: &str) -> BTreeMap<NaiveDate, Vec<Event>> {
        let calendar = Calendar {
            id: String::new(),
            name: "Example".into(),
            color: "#123456".into(),
            enabled: true,
        };
        let feed = format!("BEGIN:VCALENDAR\nVERSION:2.0\n{body}\nEND:VCALENDAR\n");
        parse_feed(
            feed.as_bytes(),
            &calendar,
            date(1),
            NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn displays_all_day_date_ranges_and_unescapes_summary() {
        let events = parse("BEGIN:VEVENT\nUID:trip\nDTSTART;VALUE=DATE:20261203\nDTEND;VALUE=DATE:20261205\nSUMMARY:Trip\\, day one\nEND:VEVENT");
        assert_eq!(events[&date(3)][0].title, "Trip, day one");
        assert_eq!(events[&date(4)][0].time_label(date(4)), "All day");
        assert!(!events.contains_key(&date(5)));
        assert_eq!(events[&date(4)][0].color, "#123456");
    }

    #[test]
    fn expands_recurring_events_with_exclusions_and_moved_occurrences() {
        let events = parse("BEGIN:VEVENT\nUID:series\nDTSTART;VALUE=DATE:20261201\nRRULE:FREQ=DAILY;COUNT=4\nEXDATE;VALUE=DATE:20261202\nSUMMARY:Series\nEND:VEVENT\nBEGIN:VEVENT\nUID:series\nRECURRENCE-ID;VALUE=DATE:20261203\nDTSTART;VALUE=DATE:20261206\nSUMMARY:Moved\nEND:VEVENT\nBEGIN:VEVENT\nUID:series\nRECURRENCE-ID;VALUE=DATE:20261204\nSTATUS:CANCELLED\nEND:VEVENT");
        assert_eq!(events[&date(1)].len(), 1);
        assert_eq!(events[&date(6)][0].title, "Moved");
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn converts_named_timezones_and_duration_to_local_time() {
        let events = parse("BEGIN:VEVENT\nUID:timed\nDTSTART;TZID=Europe/Paris:20261205T130000\nDURATION:PT1H30M\nSUMMARY:Meeting\nEND:VEVENT");
        let expected = chrono_tz::Europe::Paris
            .with_ymd_and_hms(2026, 12, 5, 13, 0, 0)
            .unwrap()
            .with_timezone(&Local)
            .naive_local();
        let item = &events[&expected.date()][0];
        assert_eq!(item.start, expected);
        assert_eq!(item.end - item.start, Duration::minutes(90));
        assert!(!item.all_day);
    }
}
