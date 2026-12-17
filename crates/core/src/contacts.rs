//! Contacts as a device's sync service keeps them (records of Apple's
//! Sync Services contacts schema) and as vCard files (3.0, the format
//! Contacts, Google and Outlook export and import).
//!
//! A contact is one `com.apple.contacts.Contact` record; its phone
//! numbers, e-mail addresses, street addresses and web addresses are
//! records of their own, each pointing back at it through `contact`.
//! Field names follow the schema iTunes synced with; fields this doesn't
//! know are left out of vCards.

use plist::{Dictionary, Value};
use std::collections::BTreeMap;

pub const CONTACT: &str = "com.apple.contacts.Contact";
pub const PHONE: &str = "com.apple.contacts.Phone Number";
pub const EMAIL: &str = "com.apple.contacts.Email Address";
pub const ADDRESS: &str = "com.apple.contacts.Street Address";
pub const URL: &str = "com.apple.contacts.URL";
const ENTITY: &str = "com.apple.syncservices.RecordEntityName";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contact {
    pub first: Option<String>,
    pub last: Option<String>,
    pub middle: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub nickname: Option<String>,
    pub organization: Option<String>,
    pub department: Option<String>,
    pub job_title: Option<String>,
    /// Year, month, day.
    pub birthday: Option<(i32, u32, u32)>,
    pub notes: Option<String>,
    /// Shown by its organization rather than a person's name.
    pub company: bool,
    /// (type, value), types as the device names them: "mobile", "home"...
    pub phones: Vec<(String, String)>,
    pub emails: Vec<(String, String)>,
    pub urls: Vec<(String, String)>,
    pub addresses: Vec<Address>,
    /// JPEG or PNG.
    pub photo: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Address {
    pub kind: String,
    pub street: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
}

impl Contact {
    /// The name it's listed under.
    pub fn display_name(&self) -> String {
        let person: Vec<&str> = [
            &self.prefix,
            &self.first,
            &self.middle,
            &self.last,
            &self.suffix,
        ]
        .into_iter()
        .filter_map(|s| s.as_deref().filter(|s| !s.is_empty()))
        .collect();
        if self.company || person.is_empty() {
            if let Some(o) = self.organization.as_deref().filter(|s| !s.is_empty()) {
                return o.to_owned();
            }
        }
        if person.is_empty() {
            return self
                .nickname
                .clone()
                .or_else(|| self.emails.first().map(|e| e.1.clone()))
                .or_else(|| self.phones.first().map(|p| p.1.clone()))
                .unwrap_or_default();
        }
        person.join(" ")
    }

    /// For telling the same contact apart from another: its name and its
    /// phone numbers and addresses, lowercased and without spacing.
    pub fn key(&self) -> String {
        let squash = |s: &str| {
            s.chars()
                .filter(|c| c.is_alphanumeric() || *c == '@' || *c == '+')
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        let mut parts = vec![squash(&self.display_name())];
        let mut contacts: Vec<String> = self
            .phones
            .iter()
            .chain(&self.emails)
            .map(|(_, v)| squash(v))
            .collect();
        contacts.sort();
        parts.extend(contacts);
        parts.join("|")
    }
}

fn string(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key)?
        .as_string()
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

/// The record IDs a relationship holds (an array of IDs, or one).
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

/// Year, month and day of a date, in UTC.
pub fn ymd(date: &plist::Date) -> (i32, u32, u32) {
    let secs = std::time::SystemTime::from(*date)
        .duration_since(std::time::UNIX_EPOCH)
        .map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64);
    civil(secs.div_euclid(86_400))
}

/// Days since 1970 to a date (Howard Hinnant's algorithm).
pub fn civil(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

/// A date to days since 1970.
pub fn days(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Midnight UTC of a day; read back to the nearest midnight, so a day
/// stored at a local midnight anywhere reads the same.
fn midnight(y: i32, m: u32, d: u32) -> plist::Date {
    let secs = days(y, m, d) * 86_400;
    let t = if secs >= 0 {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64)
    } else {
        std::time::UNIX_EPOCH - std::time::Duration::from_secs((-secs) as u64)
    };
    plist::Date::from(t)
}

/// The contacts among a device's records.
pub fn from_records(records: &BTreeMap<String, Dictionary>) -> Vec<Contact> {
    let mut contacts: BTreeMap<&str, Contact> = BTreeMap::new();
    for (id, r) in records {
        if r.get(ENTITY).and_then(Value::as_string) != Some(CONTACT) {
            continue;
        }
        let birthday = r.get("birthday").and_then(Value::as_date).map(|d| {
            // Birthdays are stored at some hour of the day; the nearest
            // midnight UTC is the day.
            let secs = std::time::SystemTime::from(d)
                .duration_since(std::time::UNIX_EPOCH)
                .map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64);
            civil((secs + 43_200).div_euclid(86_400))
        });
        contacts.insert(
            id,
            Contact {
                first: string(r, "first name"),
                last: string(r, "last name"),
                middle: string(r, "middle name"),
                prefix: string(r, "title"),
                suffix: string(r, "suffix"),
                nickname: string(r, "nickname"),
                organization: string(r, "company name").or_else(|| string(r, "organization")),
                department: string(r, "department"),
                job_title: string(r, "job title"),
                birthday,
                notes: string(r, "notes"),
                company: string(r, "display as company").as_deref() == Some("company"),
                photo: r.get("image").and_then(Value::as_data).map(<[u8]>::to_vec),
                ..Contact::default()
            },
        );
    }
    for r in records.values() {
        let entity = r.get(ENTITY).and_then(Value::as_string).unwrap_or("");
        for owner in targets(r, "contact") {
            let Some(c) = contacts.get_mut(owner.as_str()) else {
                continue;
            };
            let kind = string(r, "type").unwrap_or_else(|| "other".into());
            match entity {
                PHONE | EMAIL | URL => {
                    let Some(value) = string(r, "value") else {
                        continue;
                    };
                    match entity {
                        PHONE => c.phones.push((kind, value)),
                        EMAIL => c.emails.push((kind, value)),
                        _ => c.urls.push((kind, value)),
                    }
                }
                ADDRESS => c.addresses.push(Address {
                    kind,
                    street: string(r, "street"),
                    city: string(r, "city"),
                    state: string(r, "state"),
                    postal_code: string(r, "postal code"),
                    country: string(r, "country"),
                }),
                _ => {}
            }
        }
    }
    let mut list: Vec<Contact> = contacts.into_values().collect();
    list.sort_by_cached_key(|c| c.display_name().to_lowercase());
    list
}

/// Records for new contacts, with IDs made from `prefix` (the device
/// gives them its own when it takes them).
pub fn to_records(contacts: &[Contact], prefix: &str) -> BTreeMap<String, Dictionary> {
    let mut out = BTreeMap::new();
    let mut n = 0;
    let mut next = || {
        n += 1;
        format!("{prefix}{n}")
    };
    for c in contacts {
        let id = next();
        let mut r = Dictionary::new();
        r.insert(ENTITY.into(), CONTACT.into());
        let mut put = |k: &str, v: &Option<String>| {
            if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
                r.insert(k.into(), v.into());
            }
        };
        put("first name", &c.first);
        put("last name", &c.last);
        put("middle name", &c.middle);
        put("title", &c.prefix);
        put("suffix", &c.suffix);
        put("nickname", &c.nickname);
        put("company name", &c.organization);
        put("department", &c.department);
        put("job title", &c.job_title);
        put("notes", &c.notes);
        r.insert(
            "display as company".into(),
            if c.company { "company" } else { "person" }.into(),
        );
        if let Some((y, m, d)) = c.birthday {
            r.insert("birthday".into(), Value::Date(midnight(y, m, d)));
        }
        if let Some(p) = &c.photo {
            r.insert("image".into(), Value::Data(p.clone()));
        }
        let mut children = |entity: &str, list_key: &str, items: Vec<Dictionary>| {
            let mut ids = Vec::new();
            for mut child in items {
                let child_id = next();
                child.insert(ENTITY.into(), entity.into());
                child.insert("contact".into(), Value::Array(vec![id.clone().into()]));
                out.insert(child_id.clone(), child);
                ids.push(Value::from(child_id));
            }
            if !ids.is_empty() {
                r.insert(list_key.into(), Value::Array(ids));
            }
        };
        let pairs = |list: &[(String, String)]| {
            list.iter()
                .map(|(t, v)| {
                    let mut d = Dictionary::new();
                    d.insert("type".into(), t.as_str().into());
                    d.insert("value".into(), v.as_str().into());
                    d
                })
                .collect::<Vec<_>>()
        };
        children(PHONE, "phone numbers", pairs(&c.phones));
        children(EMAIL, "email addresses", pairs(&c.emails));
        children(URL, "urls", pairs(&c.urls));
        children(
            ADDRESS,
            "street addresses",
            c.addresses
                .iter()
                .map(|a| {
                    let mut d = Dictionary::new();
                    d.insert("type".into(), a.kind.as_str().into());
                    for (k, v) in [
                        ("street", &a.street),
                        ("city", &a.city),
                        ("state", &a.state),
                        ("postal code", &a.postal_code),
                        ("country", &a.country),
                    ] {
                        if let Some(v) = v {
                            d.insert(k.into(), v.as_str().into());
                        }
                    }
                    d
                })
                .collect(),
        );
        out.insert(id, r);
    }
    out
}

// --- vCard ---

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

/// Folds a line at 75 bytes, as vCard wants, without splitting characters.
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

/// vCard's TYPE for a device type, and back.
fn vcard_type(kind: &str) -> &str {
    match kind {
        "mobile" | "iPhone" => "CELL",
        "home" => "HOME",
        "work" => "WORK",
        "main" => "MAIN",
        "home fax" => "HOME,FAX",
        "work fax" => "WORK,FAX",
        "pager" => "PAGER",
        _ => "OTHER",
    }
}

fn device_type(types: &[String], phone: bool) -> String {
    let has = |t: &str| types.iter().any(|x| x.eq_ignore_ascii_case(t));
    if phone && has("fax") {
        return if has("work") { "work fax" } else { "home fax" }.into();
    }
    if phone && (has("cell") || has("mobile") || has("iphone")) {
        return "mobile".into();
    }
    if phone && has("pager") {
        return "pager".into();
    }
    if phone && has("main") {
        return "main".into();
    }
    if has("home") {
        return "home".into();
    }
    if has("work") {
        return "work".into();
    }
    "other".into()
}

/// Writes contacts as one vCard 3.0 file.
pub fn to_vcard(contacts: &[Contact]) -> String {
    use base64::Engine;
    let mut out = String::new();
    for c in contacts {
        let mut line = |s: String| fold(&s, &mut out);
        line("BEGIN:VCARD".into());
        line("VERSION:3.0".into());
        let e = |s: &Option<String>| escape(s.as_deref().unwrap_or(""));
        line(format!(
            "N:{};{};{};{};{}",
            e(&c.last),
            e(&c.first),
            e(&c.middle),
            e(&c.prefix),
            e(&c.suffix)
        ));
        line(format!("FN:{}", escape(&c.display_name())));
        if let Some(n) = &c.nickname {
            line(format!("NICKNAME:{}", escape(n)));
        }
        if c.organization.is_some() || c.department.is_some() {
            line(format!("ORG:{};{}", e(&c.organization), e(&c.department)));
        }
        if let Some(t) = &c.job_title {
            line(format!("TITLE:{}", escape(t)));
        }
        if c.company {
            line("X-ABShowAs:COMPANY".into());
        }
        if let Some((y, m, d)) = c.birthday {
            line(format!("BDAY;VALUE=date:{y:04}-{m:02}-{d:02}"));
        }
        for (t, v) in &c.phones {
            line(format!("TEL;TYPE={}:{}", vcard_type(t), escape(v)));
        }
        for (t, v) in &c.emails {
            line(format!(
                "EMAIL;TYPE=INTERNET,{}:{}",
                vcard_type(t),
                escape(v)
            ));
        }
        for (t, v) in &c.urls {
            line(format!("URL;TYPE={}:{}", vcard_type(t), escape(v)));
        }
        for a in &c.addresses {
            line(format!(
                "ADR;TYPE={}:;;{};{};{};{};{}",
                vcard_type(&a.kind),
                e(&a.street),
                e(&a.city),
                e(&a.state),
                e(&a.postal_code),
                e(&a.country)
            ));
        }
        if let Some(n) = &c.notes {
            line(format!("NOTE:{}", escape(n)));
        }
        if let Some(p) = &c.photo {
            let kind = if p.starts_with(b"\x89PNG") {
                "PNG"
            } else {
                "JPEG"
            };
            line(format!(
                "PHOTO;ENCODING=b;TYPE={kind}:{}",
                base64::engine::general_purpose::STANDARD.encode(p)
            ));
        }
        line("END:VCARD".into());
    }
    out
}

/// Splits a value on unescaped `sep` and unescapes the parts.
fn split_unescape(s: &str, sep: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => parts.last_mut().unwrap().push('\n'),
                Some(o) => parts.last_mut().unwrap().push(o),
                None => {}
            },
            c if c == sep => parts.push(String::new()),
            c => parts.last_mut().unwrap().push(c),
        }
    }
    parts
}

fn decode_quoted_printable(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' && i + 2 < b.len() + 1 {
            if let Some(h) = b
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// One content line: name, parameters (upper-cased names), value.
struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Line {
    fn parse(raw: &str) -> Option<Line> {
        // The value starts at the first colon outside quotes.
        let mut quoted = false;
        let colon = raw.char_indices().find_map(|(i, c)| match c {
            '"' => {
                quoted = !quoted;
                None
            }
            ':' if !quoted => Some(i),
            _ => None,
        })?;
        let (head, value) = (&raw[..colon], &raw[colon + 1..]);
        let mut parts = head.split(';');
        let name = parts.next()?.to_ascii_uppercase();
        // "item1.TEL": the group is dropped.
        let name = name.rsplit('.').next().unwrap_or(&name).to_owned();
        let params = parts
            .map(|p| match p.split_once('=') {
                Some((k, v)) => (k.to_ascii_uppercase(), v.trim_matches('"').to_owned()),
                // vCard 2.1's bare types: "TEL;CELL:".
                None => ("TYPE".into(), p.to_owned()),
            })
            .collect();
        Some(Line {
            name,
            params,
            value: value.to_owned(),
        })
    }

    fn types(&self) -> Vec<String> {
        self.params
            .iter()
            .filter(|(k, _)| k == "TYPE")
            .flat_map(|(_, v)| v.split(',').map(str::to_owned))
            .collect()
    }

    fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The value, decoded from quoted-printable where it says so.
    fn text(&self) -> String {
        if self
            .param("ENCODING")
            .is_some_and(|e| e.eq_ignore_ascii_case("QUOTED-PRINTABLE"))
        {
            String::from_utf8_lossy(&decode_quoted_printable(&self.value)).into_owned()
        } else {
            self.value.clone()
        }
    }
}

/// Unfolds lines (a line starting with a space or tab continues the one
/// before; quoted-printable soft breaks too).
fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        if let Some(last) = lines.last_mut() {
            if last.ends_with('=') && last.to_ascii_uppercase().contains("QUOTED-PRINTABLE") {
                last.pop();
                last.push_str(raw);
                continue;
            }
        }
        lines.push(raw.to_owned());
    }
    lines
}

fn some(s: String) -> Option<String> {
    let s = s.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Reads the contacts in a vCard file (2.1, 3.0 or 4.0).
pub fn parse_vcard(text: &str) -> Vec<Contact> {
    use base64::Engine;
    let mut out = Vec::new();
    let mut current: Option<Contact> = None;
    let mut formatted: Option<String> = None;
    for raw in unfold(text) {
        let Some(line) = Line::parse(&raw) else {
            continue;
        };
        if line.name == "BEGIN" && line.value.eq_ignore_ascii_case("VCARD") {
            current = Some(Contact::default());
            formatted = None;
            continue;
        }
        let Some(c) = current.as_mut() else { continue };
        let value = line.text();
        match line.name.as_str() {
            "END" => {
                let mut c = current.take().unwrap();
                // A card with only a formatted name: use it as the name.
                if c.display_name().is_empty() {
                    c.first = formatted.take();
                }
                out.push(c);
            }
            "N" => {
                let p = split_unescape(&value, ';');
                let get = |i: usize| p.get(i).cloned().and_then(some);
                c.last = get(0);
                c.first = get(1);
                c.middle = get(2);
                c.prefix = get(3);
                c.suffix = get(4);
            }
            "FN" => formatted = some(split_unescape(&value, '\u{0}').concat()),
            "NICKNAME" => c.nickname = some(split_unescape(&value, '\u{0}').concat()),
            "ORG" => {
                let p = split_unescape(&value, ';');
                c.organization = p.first().cloned().and_then(some);
                c.department = p.get(1).cloned().and_then(some);
            }
            "TITLE" => c.job_title = some(split_unescape(&value, '\u{0}').concat()),
            "NOTE" => c.notes = some(split_unescape(&value, '\u{0}').concat()),
            "X-ABSHOWAS" => c.company = value.eq_ignore_ascii_case("COMPANY"),
            "BDAY" => {
                let digits: String = value.chars().filter(char::is_ascii_digit).collect();
                if digits.len() >= 8 {
                    let y = digits[..4].parse().ok();
                    let m = digits[4..6].parse().ok();
                    let d = digits[6..8].parse().ok();
                    if let (Some(y), Some(m), Some(d)) = (y, m, d) {
                        c.birthday = Some((y, m, d));
                    }
                }
            }
            "TEL" => {
                let v = split_unescape(&value, '\u{0}').concat();
                let v = v.strip_prefix("tel:").unwrap_or(&v).to_owned();
                if let Some(v) = some(v) {
                    c.phones.push((device_type(&line.types(), true), v));
                }
            }
            "EMAIL" => {
                if let Some(v) = some(split_unescape(&value, '\u{0}').concat()) {
                    c.emails.push((device_type(&line.types(), false), v));
                }
            }
            "URL" => {
                if let Some(v) = some(split_unescape(&value, '\u{0}').concat()) {
                    c.urls.push((device_type(&line.types(), false), v));
                }
            }
            "ADR" => {
                let p = split_unescape(&value, ';');
                let get = |i: usize| p.get(i).cloned().and_then(some);
                // PO box and extended address go before the street.
                let street: Vec<String> = [get(0), get(1), get(2)].into_iter().flatten().collect();
                c.addresses.push(Address {
                    kind: device_type(&line.types(), false),
                    street: some(street.join("\n")),
                    city: get(3),
                    state: get(4),
                    postal_code: get(5),
                    country: get(6),
                });
            }
            "PHOTO" => {
                let data = value
                    .strip_prefix("data:")
                    .map_or(value.as_str(), |v| v.split_once(',').map_or(v, |(_, d)| d));
                let cleaned: String = data.chars().filter(|c| !c.is_whitespace()).collect();
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(cleaned) {
                    c.photo = Some(bytes);
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Contact {
        Contact {
            first: Some("Ada".into()),
            last: Some("Example".into()),
            organization: Some("Analytical, Ltd".into()),
            job_title: Some("Engineer".into()),
            birthday: Some((1990, 12, 10)),
            notes: Some("line one\nline; two".into()),
            phones: vec![
                ("mobile".into(), "+1 555 0100".into()),
                ("work fax".into(), "555 0101".into()),
            ],
            emails: vec![("home".into(), "ada@example.com".into())],
            addresses: vec![Address {
                kind: "home".into(),
                street: Some("1 Example Street".into()),
                city: Some("Exampleton".into()),
                postal_code: Some("00-000".into()),
                country: Some("Example".into()),
                ..Address::default()
            }],
            ..Contact::default()
        }
    }

    #[test]
    fn vcards_round_trip() {
        let c = sample();
        let text = to_vcard(std::slice::from_ref(&c));
        assert!(text.contains("TEL;TYPE=CELL:+1 555 0100\r\n"));
        assert!(text.contains("ORG:Analytical\\, Ltd;\r\n"));
        assert!(text.contains("BDAY;VALUE=date:1990-12-10"));
        assert_eq!(parse_vcard(&text), vec![c]);
    }

    #[test]
    fn reads_other_vcards() {
        let text = "BEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=C5=81ukasz;Jan;;;\r\n\
                    item1.TEL;type=CELL;type=pref:+48 500\r\nTEL;HOME;FAX:22 100\r\nEMAIL;TYPE=work:j@example.com\r\n\
                    NOTE:a long note that goes on\r\n  and on\r\nEND:VCARD\r\n\
                    BEGIN:VCARD\nVERSION:3.0\nFN:Only Formatted\nEND:VCARD\n";
        let cards = parse_vcard(text);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].last.as_deref(), Some("Łukasz"));
        assert_eq!(cards[0].phones[0], ("mobile".into(), "+48 500".into()));
        assert_eq!(cards[0].phones[1], ("home fax".into(), "22 100".into()));
        assert_eq!(cards[0].emails[0].0, "work");
        assert_eq!(
            cards[0].notes.as_deref(),
            Some("a long note that goes on and on")
        );
        assert_eq!(cards[1].display_name(), "Only Formatted");
    }

    #[test]
    fn records_round_trip() {
        let c = sample();
        let records = to_records(std::slice::from_ref(&c), "bt-");
        // The contact and its 2 phones, 1 e-mail and 1 address.
        assert_eq!(records.len(), 5);
        let back = from_records(&records);
        assert_eq!(back, vec![c]);
    }

    #[test]
    fn dates_convert() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(days(2000, 3, 1), 11_017);
        assert_eq!(civil(days(1904, 2, 29)), (1904, 2, 29));
        assert_eq!(ymd(&midnight(1990, 12, 10)), (1990, 12, 10));
    }
}
