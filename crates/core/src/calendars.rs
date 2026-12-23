//! Calendar events as a device's sync service keeps them (records of
//! Apple's Sync Services calendars schema) and as iCalendar files (.ics,
//! which Calendar, Google and Outlook export and import).
//!
//! An event is a `com.apple.calendars.Event` record pointing at its
//! calendar (`com.apple.calendars.Calendar`) through `calendar`; a repeat
//! rule is a `com.apple.calendars.Recurrence` and an alert a
//! `com.apple.calendars.DisplayAlarm`, each pointing at its event through
//! `owner`. Times are kept in UTC; all-day events by their dates.
//!
//! The field names follow Apple's schema as far as it's known here; what
//! this doesn't know is left out of .ics files.

use crate::contacts::{civil, days};
use plist::{Dictionary, Value};
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CALENDAR: &str = "com.apple.calendars.Calendar";
pub const EVENT: &str = "com.apple.calendars.Event";
pub const RECURRENCE: &str = "com.apple.calendars.Recurrence";
pub const DISPLAY_ALARM: &str = "com.apple.calendars.DisplayAlarm";
pub const AUDIO_ALARM: &str = "com.apple.calendars.AudioAlarm";
const ENTITY: &str = "com.apple.syncservices.RecordEntityName";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    pub summary: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    /// Seconds since 1970, UTC. For all-day events, midnight UTC of the
    /// first day, and of the day after the last.
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    /// The calendar's name.
    pub calendar: Option<String>,
    pub repeat: Option<Repeat>,
    /// Alerts, in seconds before the start.
    pub alerts: Vec<i64>,
    /// The event's ID in its .ics file, if it came from one.
    pub uid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Repeat {
    /// "daily", "weekly", "monthly" or "yearly".
    pub frequency: String,
    pub interval: u32,
    pub count: Option<u32>,
    /// Seconds since 1970.
    pub until: Option<i64>,
}

fn string(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key)?
        .as_string()
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

fn targets(d: &Dictionary, key: &str) -> Vec<String> {
    match d.get(key) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_string().map(str::to_owned))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn secs(d: plist::Date) -> i64 {
    SystemTime::from(d)
        .duration_since(UNIX_EPOCH)
        .map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64)
}

fn date(secs: i64) -> plist::Date {
    let t = if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs((-secs) as u64)
    };
    plist::Date::from(t)
}

fn int(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    v.as_signed_integer()
        .or_else(|| v.as_unsigned_integer().map(|u| u as i64))
        .or_else(|| v.as_real().map(|r| r as i64))
        .or_else(|| v.as_string()?.parse().ok())
}

/// The names of the calendars among a device's records, by record ID.
pub fn calendar_names(records: &BTreeMap<String, Dictionary>) -> BTreeMap<String, String> {
    records
        .iter()
        .filter(|(_, r)| r.get(ENTITY).and_then(Value::as_string) == Some(CALENDAR))
        .map(|(id, r)| {
            (
                id.clone(),
                string(r, "title").unwrap_or_else(|| "Calendar".into()),
            )
        })
        .collect()
}

/// The events among a device's records.
pub fn from_records(records: &BTreeMap<String, Dictionary>) -> Vec<Event> {
    let calendars = calendar_names(records);
    let mut events: BTreeMap<&str, Event> = BTreeMap::new();
    for (id, r) in records {
        if r.get(ENTITY).and_then(Value::as_string) != Some(EVENT) {
            continue;
        }
        let Some(start) = r.get("start date").and_then(Value::as_date).map(secs) else {
            continue;
        };
        let end = r
            .get("end date")
            .and_then(Value::as_date)
            .map_or(start, secs);
        let all_day = r
            .get("all day")
            .is_some_and(|v| v.as_boolean().unwrap_or_else(|| int(Some(v)) == Some(1)));
        // Devices end all-day events at 23:59:59 of the last day; here it's
        // midnight after it.
        let end = match all_day {
            true => end.max(start + 1).div_euclid(86_400) * 86_400
                + if end.max(start + 1).rem_euclid(86_400) > 0 { 86_400 } else { 0 },
            false => end,
        };
        events.insert(
            id,
            Event {
                summary: string(r, "summary"),
                location: string(r, "location"),
                description: string(r, "description"),
                url: string(r, "url"),
                start,
                end,
                all_day,
                calendar: targets(r, "calendar")
                    .first()
                    .and_then(|c| calendars.get(c))
                    .cloned(),
                ..Event::default()
            },
        );
    }
    for r in records.values() {
        let entity = r.get(ENTITY).and_then(Value::as_string).unwrap_or("");
        for owner in targets(r, "owner") {
            let Some(e) = events.get_mut(owner.as_str()) else {
                continue;
            };
            match entity {
                RECURRENCE => {
                    e.repeat = Some(Repeat {
                        frequency: string(r, "frequency").unwrap_or_else(|| "weekly".into()),
                        interval: int(r.get("interval")).unwrap_or(1).max(1) as u32,
                        count: int(r.get("count")).filter(|&c| c > 0).map(|c| c as u32),
                        until: r.get("until").and_then(Value::as_date).map(secs),
                    });
                }
                DISPLAY_ALARM | AUDIO_ALARM => {
                    if let Some(t) = int(r.get("triggerduration")) {
                        e.alerts.push(-t);
                    } else if let Some(t) = r.get("triggerdate").and_then(Value::as_date) {
                        e.alerts.push(e.start - secs(t));
                    }
                }
                _ => {}
            }
        }
    }
    let mut list: Vec<Event> = events.into_values().collect();
    list.sort_by_key(|e| e.start);
    list
}

/// Records for new events, put in the calendar with record ID `calendar`,
/// with IDs made from `prefix`. `zone` is the device's time zone ("Europe/
/// Warsaw"): without one, the device takes the UTC times for local ones that
/// belong to no zone, and shows the event hours off. It's also the zone
/// repeats keep their time of day in.
pub fn to_records(
    events: &[Event],
    calendar: &str,
    prefix: &str,
    zone: &str,
) -> BTreeMap<String, Dictionary> {
    let mut out = BTreeMap::new();
    let mut n = 0;
    let mut next = || {
        n += 1;
        format!("{prefix}{n}")
    };
    for e in events {
        let id = next();
        let mut r = Dictionary::new();
        r.insert(ENTITY.into(), EVENT.into());
        for (k, v) in [
            ("summary", &e.summary),
            ("location", &e.location),
            ("description", &e.description),
            ("url", &e.url),
        ] {
            if let Some(v) = v {
                r.insert(k.into(), v.as_str().into());
            }
        }
        r.insert("start date".into(), Value::Date(date(e.start)));
        let end = if e.all_day { (e.end - 1).max(e.start) } else { e.end };
        r.insert("end date".into(), Value::Date(date(end)));
        if !e.all_day {
            r.insert("start date.timezone".into(), zone.into());
            r.insert("end date.timezone".into(), zone.into());
        }
        // A number: iOS 4 takes a boolean for "no".
        r.insert("all day".into(), Value::Integer(i64::from(e.all_day).into()));
        r.insert("calendar".into(), Value::Array(vec![calendar.into()]));
        if let Some(rep) = &e.repeat {
            let mut d = Dictionary::new();
            d.insert(ENTITY.into(), RECURRENCE.into());
            d.insert("owner".into(), Value::Array(vec![id.clone().into()]));
            d.insert("frequency".into(), rep.frequency.as_str().into());
            d.insert("interval".into(), u64::from(rep.interval).into());
            if let Some(c) = rep.count {
                d.insert("count".into(), u64::from(c).into());
            }
            if let Some(u) = rep.until {
                d.insert("until".into(), Value::Date(date(u)));
            }
            out.insert(next(), d);
        }
        for &before in &e.alerts {
            let mut d = Dictionary::new();
            d.insert(ENTITY.into(), DISPLAY_ALARM.into());
            d.insert("owner".into(), Value::Array(vec![id.clone().into()]));
            d.insert("triggerduration".into(), Value::Integer((-before).into()));
            out.insert(next(), d);
        }
        out.insert(id, r);
    }
    out
}

/// A new calendar's record.
pub fn calendar_record(title: &str) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert(ENTITY.into(), CALENDAR.into());
    d.insert("title".into(), title.into());
    d
}

// --- iCalendar ---

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

fn utc_stamp(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

fn date_stamp(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    format!("{y:04}{m:02}{d:02}")
}

fn duration(secs: i64) -> String {
    let (sign, s) = if secs < 0 { ("-", -secs) } else { ("", secs) };
    if s % 86_400 == 0 && s > 0 {
        format!("{sign}P{}D", s / 86_400)
    } else if s % 3600 == 0 && s > 0 {
        format!("{sign}PT{}H", s / 3600)
    } else {
        format!("{sign}PT{}M", s / 60)
    }
}

/// Writes events as one .ics file. `calendar` names it.
pub fn to_ics(events: &[Event], calendar: &str) -> String {
    let mut out = String::new();
    let mut line = |s: String| fold(&s, &mut out);
    line("BEGIN:VCALENDAR".into());
    line("VERSION:2.0".into());
    line("PRODID:-//betterTunes//EN".into());
    line(format!("X-WR-CALNAME:{}", escape(calendar)));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    for (i, e) in events.iter().enumerate() {
        line("BEGIN:VEVENT".into());
        let uid = e
            .uid
            .clone()
            .unwrap_or_else(|| format!("{}-{i}@bettertunes", e.start));
        line(format!("UID:{}", escape(&uid)));
        line(format!("DTSTAMP:{}", utc_stamp(now)));
        if e.all_day {
            line(format!("DTSTART;VALUE=DATE:{}", date_stamp(e.start)));
            line(format!(
                "DTEND;VALUE=DATE:{}",
                date_stamp(e.end.max(e.start + 86_400))
            ));
        } else {
            line(format!("DTSTART:{}", utc_stamp(e.start)));
            line(format!("DTEND:{}", utc_stamp(e.end.max(e.start))));
        }
        for (k, v) in [
            ("SUMMARY", &e.summary),
            ("LOCATION", &e.location),
            ("DESCRIPTION", &e.description),
            ("URL", &e.url),
        ] {
            if let Some(v) = v {
                line(format!("{k}:{}", escape(v)));
            }
        }
        if let Some(c) = &e.calendar {
            line(format!("CATEGORIES:{}", escape(c)));
        }
        if let Some(r) = &e.repeat {
            let mut rule = format!("RRULE:FREQ={}", r.frequency.to_ascii_uppercase());
            if r.interval > 1 {
                rule.push_str(&format!(";INTERVAL={}", r.interval));
            }
            if let Some(c) = r.count {
                rule.push_str(&format!(";COUNT={c}"));
            } else if let Some(u) = r.until {
                rule.push_str(&format!(";UNTIL={}", utc_stamp(u)));
            }
            line(rule);
        }
        for &before in &e.alerts {
            line("BEGIN:VALARM".into());
            line("ACTION:DISPLAY".into());
            line(format!(
                "DESCRIPTION:{}",
                escape(e.summary.as_deref().unwrap_or("Event"))
            ));
            line(format!("TRIGGER:{}", duration(-before)));
            line("END:VALARM".into());
        }
        line("END:VEVENT".into());
    }
    line("END:VCALENDAR".into());
    out
}

/// A time in an .ics file: `20261217T193000Z` (UTC), `20261217T193000`
/// with a time zone (taken as this computer's local time when it's the
/// same zone, else as UTC: unverified time zones aren't converted), or
/// `20261217` (a date). Returns seconds and whether it's a date.
fn parse_time(value: &str, local_offset: i64) -> Option<(i64, bool)> {
    let v = value.trim();
    let num = |a: usize, b: usize| v.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(4, 6)?, num(6, 8)?);
    let day = days(y as i32, m as u32, d as u32) * 86_400;
    if v.len() == 8 {
        return Some((day, true));
    }
    let (h, mi, s) = (num(9, 11)?, num(11, 13)?, num(13, 15).unwrap_or(0));
    let t = day + h * 3600 + mi * 60 + s;
    Some(if v.ends_with('Z') {
        (t, false)
    } else {
        (t - local_offset, false)
    })
}

fn parse_duration(v: &str) -> Option<i64> {
    let (sign, rest) = match v.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, v.strip_prefix('+').unwrap_or(v)),
    };
    let rest = rest.strip_prefix('P')?;
    let mut total = 0i64;
    let mut num = String::new();
    for c in rest.chars() {
        match c {
            '0'..='9' => num.push(c),
            'T' => {}
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                total += n * match c {
                    'W' => 604_800,
                    'D' => 86_400,
                    'H' => 3600,
                    'M' => 60,
                    _ => 1,
                };
            }
            _ => return None,
        }
    }
    Some(sign * total)
}

/// Reads the events in an .ics file. Times without a zone or with one
/// are read as local time `local_offset` seconds east of UTC.
pub fn parse_ics(text: &str, local_offset: i64) -> Vec<Event> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(raw.to_owned());
    }
    let mut out = Vec::new();
    let mut calendar: Option<String> = None;
    let mut event: Option<Event> = None;
    let mut in_alarm = false;
    let mut has_end = false;
    let mut duration_secs: Option<i64> = None;
    for l in lines {
        let Some((head, value)) = l.split_once(':') else {
            continue;
        };
        let mut parts = head.split(';');
        let name = parts.next().unwrap_or("").to_ascii_uppercase();
        let is_date = parts.any(|p| p.eq_ignore_ascii_case("VALUE=DATE"));
        match (name.as_str(), value) {
            ("X-WR-CALNAME", v) => calendar = Some(unescape(v)),
            ("BEGIN", "VEVENT") => {
                event = Some(Event {
                    calendar: calendar.clone(),
                    ..Event::default()
                });
                has_end = false;
                duration_secs = None;
            }
            ("BEGIN", "VALARM") => in_alarm = true,
            ("END", "VALARM") => in_alarm = false,
            ("END", "VEVENT") => {
                if let Some(mut e) = event.take() {
                    if !has_end {
                        e.end =
                            e.start + duration_secs.unwrap_or(if e.all_day { 86_400 } else { 0 });
                    }
                    out.push(e);
                }
            }
            _ => {
                let Some(e) = event.as_mut() else { continue };
                if in_alarm {
                    if name == "TRIGGER" {
                        if let Some(d) = parse_duration(value.trim()) {
                            e.alerts.push(-d);
                        }
                    }
                    continue;
                }
                match name.as_str() {
                    "UID" => e.uid = Some(unescape(value)),
                    "SUMMARY" => e.summary = Some(unescape(value)),
                    "LOCATION" => e.location = Some(unescape(value)).filter(|s| !s.is_empty()),
                    "DESCRIPTION" => {
                        e.description = Some(unescape(value)).filter(|s| !s.is_empty())
                    }
                    "URL" => e.url = Some(unescape(value)),
                    "DTSTART" => {
                        if let Some((t, date)) = parse_time(value, local_offset) {
                            e.start = t;
                            e.all_day = date || is_date;
                        }
                    }
                    "DTEND" => {
                        if let Some((t, _)) = parse_time(value, local_offset) {
                            e.end = t;
                            has_end = true;
                        }
                    }
                    "DURATION" => duration_secs = parse_duration(value.trim()),
                    "RRULE" => {
                        let mut r = Repeat {
                            interval: 1,
                            ..Repeat::default()
                        };
                        for part in value.split(';') {
                            match part.split_once('=') {
                                Some(("FREQ", f)) => r.frequency = f.to_ascii_lowercase(),
                                Some(("INTERVAL", n)) => r.interval = n.parse().unwrap_or(1),
                                Some(("COUNT", n)) => r.count = n.parse().ok(),
                                Some(("UNTIL", u)) => {
                                    r.until = parse_time(u, local_offset).map(|(t, _)| t)
                                }
                                _ => {}
                            }
                        }
                        if !r.frequency.is_empty() {
                            e.repeat = Some(r);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

/// This computer's offset from UTC now, in seconds east (from `date +%z`).
pub fn local_offset() -> i64 {
    std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            let sign = if s.starts_with('-') { -1 } else { 1 };
            let digits = s.trim_start_matches(['+', '-']);
            let h: i64 = digits.get(..2)?.parse().ok()?;
            let m: i64 = digits.get(2..4)?.parse().ok()?;
            Some(sign * (h * 3600 + m * 60))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting() -> Event {
        Event {
            summary: Some("Planning, part 2".into()),
            location: Some("Room 1".into()),
            start: days(2026, 12, 17) * 86_400 + 9 * 3600,
            end: days(2026, 12, 17) * 86_400 + 10 * 3600,
            calendar: Some("Work".into()),
            repeat: Some(Repeat {
                frequency: "weekly".into(),
                interval: 2,
                count: Some(5),
                until: None,
            }),
            alerts: vec![900],
            uid: Some("a@b".into()),
            ..Event::default()
        }
    }

    #[test]
    fn ics_round_trip() {
        let holiday = Event {
            summary: Some("Holiday".into()),
            start: days(2026, 12, 24) * 86_400,
            end: days(2026, 12, 27) * 86_400,
            all_day: true,
            calendar: Some("Work".into()),
            uid: Some("c@d".into()),
            ..Event::default()
        };
        let text = to_ics(&[meeting(), holiday.clone()], "Work");
        assert!(text.contains("DTSTART:20261217T090000Z\r\n"));
        assert!(text.contains("RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=5\r\n"));
        assert!(text.contains("TRIGGER:-PT15M\r\n"));
        assert!(text.contains("DTSTART;VALUE=DATE:20261224\r\n"));
        assert_eq!(parse_ics(&text, 3600), vec![meeting(), holiday]);
    }

    #[test]
    fn reads_local_times_and_durations() {
        let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Lunch\n\
                    DTSTART;TZID=Europe/Warsaw:20261217T120000\nDURATION:PT1H30M\nEND:VEVENT\nEND:VCALENDAR\n";
        let e = &parse_ics(text, 3600)[0];
        assert_eq!(e.start, days(2026, 12, 17) * 86_400 + 11 * 3600);
        assert_eq!(e.end - e.start, 5400);
    }

    /// As iOS 4 keeps them: zones on timed events, all-day ones up to the
    /// last second of their last day.
    #[test]
    fn records_for_a_device() {
        let day = 86_400;
        let events = [
            Event { summary: Some("timed".into()), start: 36_000, end: 39_600, ..Event::default() },
            Event { summary: Some("two days".into()), start: day, end: 3 * day, all_day: true, ..Event::default() },
        ];
        let records = to_records(&events, "cal-1", "bt-", "Europe/Warsaw");
        let find = |n: &str| records.values().find(|r| string(r, "summary").as_deref() == Some(n)).unwrap();
        assert_eq!(string(find("timed"), "start date.timezone").as_deref(), Some("Europe/Warsaw"));
        let two = find("two days");
        assert!(two.get("start date.timezone").is_none());
        assert_eq!(int(two.get("all day")), Some(1));
        assert_eq!(two.get("end date").and_then(Value::as_date).map(secs), Some(3 * day - 1));
        let back = from_records(&records);
        assert_eq!((back[0].start, back[0].end, back[0].all_day), (36_000, 39_600, false));
        assert_eq!((back[1].start, back[1].end, back[1].all_day), (day, 3 * day, true));
    }

    #[test]
    fn records_round_trip() {
        let mut records = to_records(&[meeting()], "cal-1", "bt-", "Europe/Warsaw");
        records.insert("cal-1".into(), calendar_record("Work"));
        assert_eq!(
            from_records(&records),
            vec![Event {
                uid: None,
                ..meeting()
            }]
        );
    }
}
