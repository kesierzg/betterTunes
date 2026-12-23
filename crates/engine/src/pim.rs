//! `bt contacts`, `bt calendars` and `bt bookmarks`: the device's
//! contacts, calendar events and Safari bookmarks, through its sync service
//! (see `bettertunes_device::mobilesync`), to and from vCard, iCalendar
//! and bookmarks HTML files.
//!
//! Reading changes nothing on the device (the sync is cancelled). Adding
//! first saves everything the device has to a file in betterTunes' data
//! folder, leaves out what's already there (same name and numbers, or same
//! title and time), and sends only new records: nothing on the device is
//! changed or removed. Devices that sync contacts or calendars with iCloud
//! refuse.

use bettertunes_core::{bookmarks, calendars, contacts, profile};
use bettertunes_device::mobilesync::{self, Records, Session};
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct ContactsArgs {
    /// UDID (or its start) of the device; needed only when several are
    /// connected.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: ContactsCommand,
}

#[derive(Subcommand)]
enum ContactsCommand {
    /// List the contacts.
    List,
    /// Save the contacts to a vCard file (.vcf), for Contacts, Google or
    /// Outlook.
    Export { file: PathBuf },
    /// Add the contacts in vCard files to the device. Ones it already has
    /// are left out; nothing there is changed or removed.
    Add {
        files: Vec<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    /// Print the device's records as they come (for checking fields).
    Raw,
}

#[derive(Args)]
pub struct CalendarsArgs {
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: CalendarsCommand,
}

#[derive(Subcommand)]
enum CalendarsCommand {
    /// List the calendars and their events.
    List,
    /// Save the events to an iCalendar file (.ics); with --calendar, only
    /// that calendar's.
    Export {
        file: PathBuf,
        #[arg(long)]
        calendar: Option<String>,
    },
    /// Add the events in .ics files to a calendar on the device (made if
    /// it isn't there; default: the file's calendar name, else
    /// "betterTunes"). Events already there are left out.
    Add {
        files: Vec<PathBuf>,
        #[arg(long)]
        calendar: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Print the device's records as they come (for checking fields).
    Raw,
}

#[derive(Args)]
pub struct BookmarksArgs {
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: BookmarksCommand,
}

#[derive(Subcommand)]
enum BookmarksCommand {
    /// List Safari's bookmarks, in their folders.
    List,
    /// Save the bookmarks as a bookmarks HTML file, which every browser
    /// imports.
    Export { file: PathBuf },
    /// Add the bookmarks in a browser's exported HTML file to a folder on
    /// the device (made if it isn't there; default "Imported"). Links it
    /// already has are left out; nothing there is changed or removed.
    Add {
        files: Vec<PathBuf>,
        #[arg(long, default_value = "Imported")]
        folder: String,
        #[arg(long)]
        yes: bool,
    },
    /// Print the device's records as they come (for checking fields).
    Raw,
}

fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// This sync's anchor: the time.
fn computer_anchor() -> String {
    crate::device::timestamp()
}

/// Every record of `class` on the device, changing nothing.
fn read_all(device: &Device, class: &str) -> Result<Records, String> {
    let mut s = Session::start(device, class, None, &computer_anchor()).map_err(fail)?;
    let records = s.records(true).map_err(fail)?;
    s.cancel("Only reading").map_err(fail)?;
    Ok(records)
}

/// Where what a device had is saved before anything is added.
fn safety_copy(device: &Device, name: &str) -> Result<PathBuf, String> {
    let dir = profile::data_dir()
        .map_err(fail)?
        .join("backups")
        .join("contacts-calendars")
        .join(&device.udid);
    std::fs::create_dir_all(&dir).map_err(fail)?;
    Ok(dir.join(format!("{} {name}", crate::device::timestamp())))
}

fn run_result(r: Result<(), String>) -> io::Result<ExitCode> {
    Ok(match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::note!("bt: {e}");
            ExitCode::FAILURE
        }
    })
}

fn print_raw(records: &Records, out: &mut impl Write) -> Result<(), String> {
    let dict: plist::Dictionary = records
        .iter()
        .map(|(k, v)| (k.clone(), plist::Value::Dictionary(v.clone())))
        .collect();
    plist::Value::Dictionary(dict)
        .to_writer_xml(&mut *out)
        .map_err(fail)?;
    writeln!(out).map_err(fail)
}

pub fn contacts_cmd(args: ContactsArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    run_result((|| match args.command {
        ContactsCommand::Raw => print_raw(&read_all(&device, mobilesync::CONTACTS)?, out),
        ContactsCommand::List => {
            let list = contacts::from_records(&read_all(&device, mobilesync::CONTACTS)?);
            for c in &list {
                let first = c
                    .phones
                    .first()
                    .or(c.emails.first())
                    .map(|(_, v)| format!("  {v}"))
                    .unwrap_or_default();
                writeln!(out, "{}{first}", c.display_name()).map_err(fail)?;
            }
            writeln!(out, "{} contacts", list.len()).map_err(fail)
        }
        ContactsCommand::Export { file } => {
            let n = export_contacts(&device, &file)?;
            writeln!(out, "Saved {n} contacts to {}.", file.display()).map_err(fail)
        }
        ContactsCommand::Add { files, yes } => add_contacts(&device, &files, yes, out),
    })())
}

/// The device's contacts into a vCard file; returns how many.
pub fn export_contacts(device: &Device, file: &Path) -> Result<usize, String> {
    let list = contacts::from_records(&read_all(device, mobilesync::CONTACTS)?);
    std::fs::write(file, contacts::to_vcard(&list)).map_err(fail)?;
    Ok(list.len())
}

/// The device's events (of one calendar, or all) into an .ics file;
/// returns how many.
pub fn export_events(device: &Device, file: &Path, calendar: Option<&str>) -> Result<usize, String> {
    let mut events = calendars::from_records(&read_all(device, mobilesync::CALENDARS)?);
    if let Some(c) = calendar {
        events.retain(|e| e.calendar.as_deref() == Some(c));
    }
    let name = calendar.unwrap_or("Device calendars");
    std::fs::write(file, calendars::to_ics(&events, name)).map_err(fail)?;
    Ok(events.len())
}

/// Safari's bookmarks into a bookmarks HTML file; returns how many.
pub fn export_bookmarks(device: &Device, file: &Path) -> Result<usize, String> {
    let tree = bookmarks::from_records(&read_all(device, mobilesync::BOOKMARKS)?);
    std::fs::write(file, bookmarks::to_html(&tree, "Bookmarks")).map_err(fail)?;
    Ok(tree.iter().map(bookmarks::Node::count).sum())
}

pub fn add_contacts(
    device: &Device,
    files: &[PathBuf],
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut new = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let found = contacts::parse_vcard(&text);
        if found.is_empty() {
            return Err(format!("{}: no contacts in it", f.display()));
        }
        new.extend(found);
    }
    let mut session =
        Session::start(device, mobilesync::CONTACTS, None, &computer_anchor()).map_err(fail)?;
    let records = session.records(true).map_err(fail)?;
    let there = contacts::from_records(&records);
    let copy = safety_copy(device, "contacts.vcf")?;
    std::fs::write(&copy, contacts::to_vcard(&there)).map_err(fail)?;
    writeln!(
        out,
        "The device's {} contacts are saved in {}.",
        there.len(),
        copy.display()
    )
    .map_err(fail)?;
    let mut known: HashSet<String> = there.iter().map(contacts::Contact::key).collect();
    let before = new.len();
    new.retain(|c| known.insert(c.key()));
    if new.is_empty() {
        session.cancel("Nothing to add").map_err(fail)?;
        return writeln!(out, "The device has all {before} contacts already.").map_err(fail);
    }
    writeln!(
        out,
        "{} contacts to add ({} already there):",
        new.len(),
        before - new.len()
    )
    .map_err(fail)?;
    for c in new.iter().take(20) {
        writeln!(out, "  {}", c.display_name()).map_err(fail)?;
    }
    if new.len() > 20 {
        writeln!(out, "  ... and {} more", new.len() - 20).map_err(fail)?;
    }
    if !yes && !crate::device::confirm("Add them to the device?")? {
        session.cancel("Cancelled").map_err(fail)?;
        return Ok(());
    }
    let ids = session
        .send_linked(device, &records, &contacts::to_records(&new, &new_ids("contact")), &computer_anchor())
        .map_err(fail)?;
    writeln!(
        out,
        "Added {} contacts ({} records with their numbers, addresses and so on).",
        new.len(),
        ids.len()
    )
    .map_err(fail)
}

pub fn calendars_cmd(args: CalendarsArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    run_result((|| match args.command {
        CalendarsCommand::Raw => print_raw(&read_all(&device, mobilesync::CALENDARS)?, out),
        CalendarsCommand::List => {
            let records = read_all(&device, mobilesync::CALENDARS)?;
            let events = calendars::from_records(&records);
            for name in calendars::calendar_names(&records).values() {
                let n = events
                    .iter()
                    .filter(|e| e.calendar.as_deref() == Some(name))
                    .count();
                writeln!(out, "{name}: {n} events").map_err(fail)?;
            }
            writeln!(out, "{} events in all", events.len()).map_err(fail)
        }
        CalendarsCommand::Export { file, calendar } => {
            let n = export_events(&device, &file, calendar.as_deref())?;
            writeln!(out, "Saved {n} events to {}.", file.display()).map_err(fail)
        }
        CalendarsCommand::Add {
            files,
            calendar,
            yes,
        } => add_events(&device, &files, calendar, yes, out),
    })())
}

/// What the record IDs of one run start with. The device keeps them as they
/// are for bookmarks, so they can't be used again: a later run's would
/// stand for records already there.
fn new_ids(kind: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("bettertunes-{kind}-{now}-")
}

/// Same title and start: the same event.
fn event_key(e: &calendars::Event) -> (String, i64) {
    (
        e.summary.clone().unwrap_or_default().trim().to_lowercase(),
        e.start,
    )
}

pub fn add_events(
    device: &Device,
    files: &[PathBuf],
    calendar: Option<String>,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let offset = calendars::local_offset();
    let mut new = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let found = calendars::parse_ics(&text, offset);
        if found.is_empty() {
            return Err(format!("{}: no events in it", f.display()));
        }
        new.extend(found);
    }
    let target = calendar
        .or_else(|| new.iter().find_map(|e| e.calendar.clone()))
        .unwrap_or_else(|| "betterTunes".into());
    let mut session =
        Session::start(device, mobilesync::CALENDARS, None, &computer_anchor()).map_err(fail)?;
    let records = session.records(true).map_err(fail)?;
    let there = calendars::from_records(&records);
    let copy = safety_copy(device, "calendars.ics")?;
    std::fs::write(&copy, calendars::to_ics(&there, "Device calendars")).map_err(fail)?;
    writeln!(
        out,
        "The device's {} events are saved in {}.",
        there.len(),
        copy.display()
    )
    .map_err(fail)?;
    let mut known: HashSet<(String, i64)> = there.iter().map(event_key).collect();
    let before = new.len();
    new.retain(|e| known.insert(event_key(e)));
    if new.is_empty() {
        session.cancel("Nothing to add").map_err(fail)?;
        return writeln!(out, "The device has all {before} events already.").map_err(fail);
    }
    let existing = calendars::calendar_names(&records)
        .into_iter()
        .find(|(_, name)| *name == target)
        .map(|(id, _)| id);
    writeln!(
        out,
        "{} events to add to \"{target}\"{} ({} already there).",
        new.len(),
        if existing.is_some() {
            ""
        } else {
            ", a new calendar"
        },
        before - new.len()
    )
    .map_err(fail)?;
    if !yes && !crate::device::confirm("Add them to the device?")? {
        session.cancel("Cancelled").map_err(fail)?;
        return Ok(());
    }
    let calendar_id = existing
        .clone()
        .unwrap_or_else(|| new_ids("calendar"));
    let zone = device
        .session()
        .ok()
        .and_then(|mut s| s.get_value("TimeZone").ok().flatten())
        .and_then(|v| v.as_string().map(str::to_owned))
        .filter(|z| !z.is_empty())
        .unwrap_or_else(|| "GMT".into());
    let mut send = calendars::to_records(&new, &calendar_id, &new_ids("event"), &zone);
    if existing.is_none() {
        send.insert(calendar_id, calendars::calendar_record(&target));
    }
    session
        .send_linked(device, &records, &send, &computer_anchor())
        .map_err(fail)?;
    writeln!(out, "Added {} events to \"{target}\".", new.len()).map_err(fail)
}

pub fn bookmarks_cmd(args: BookmarksArgs, out: &mut impl Write) -> io::Result<ExitCode> {
    let Some(device) = crate::device::pick(args.device.as_deref()) else {
        return Ok(ExitCode::FAILURE);
    };
    run_result((|| match args.command {
        BookmarksCommand::Raw => print_raw(&read_all(&device, mobilesync::BOOKMARKS)?, out),
        BookmarksCommand::List => {
            let tree = bookmarks::from_records(&read_all(&device, mobilesync::BOOKMARKS)?);
            fn show(nodes: &[bookmarks::Node], depth: usize, out: &mut impl Write) -> Result<(), String> {
                for n in nodes {
                    let pad = "  ".repeat(depth);
                    match n {
                        bookmarks::Node::Folder(name, children) => {
                            writeln!(out, "{pad}{name}/").map_err(fail)?;
                            show(children, depth + 1, out)?;
                        }
                        bookmarks::Node::Link { title, url } => {
                            writeln!(out, "{pad}{title}  {url}").map_err(fail)?;
                        }
                    }
                }
                Ok(())
            }
            show(&tree, 0, out)?;
            let count: usize = tree.iter().map(bookmarks::Node::count).sum();
            writeln!(out, "{count} bookmarks").map_err(fail)
        }
        BookmarksCommand::Export { file } => {
            let count = export_bookmarks(&device, &file)?;
            writeln!(out, "Saved {count} bookmarks to {}.", file.display()).map_err(fail)
        }
        BookmarksCommand::Add { files, folder, yes } => add_bookmarks(&device, &files, Some(&folder), yes, out),
    })())
}

/// Adds bookmarks to the folder named `folder` at the top level, or without
/// one puts them where the files have them (a top folder the device has too
/// gets the new ones).
pub fn add_bookmarks(
    device: &Device,
    files: &[PathBuf],
    folder: Option<&str>,
    yes: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut new = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let found = bookmarks::parse_html(&text);
        if found.iter().map(bookmarks::Node::count).sum::<usize>() == 0 {
            return Err(format!("{}: no bookmarks in it", f.display()));
        }
        new.extend(found);
    }
    let mut session =
        Session::start(device, mobilesync::BOOKMARKS, None, &computer_anchor()).map_err(fail)?;
    let records = session.records(true).map_err(fail)?;
    let there = bookmarks::from_records(&records);
    let copy = safety_copy(device, "bookmarks.html")?;
    std::fs::write(&copy, bookmarks::to_html(&there, "Device bookmarks")).map_err(fail)?;
    let had: usize = there.iter().map(bookmarks::Node::count).sum();
    writeln!(out, "The device's {had} bookmarks are saved in {}.", copy.display()).map_err(fail)?;
    let mut known = Vec::new();
    there.iter().for_each(|n| n.urls(&mut known));
    let mut known: HashSet<String> = known.into_iter().collect();
    let before: usize = new.iter().map(bookmarks::Node::count).sum();
    let new = bookmarks::without(new, &mut known);
    let count: usize = new.iter().map(bookmarks::Node::count).sum();
    if count == 0 {
        session.cancel("Nothing to add").map_err(fail)?;
        return writeln!(out, "The device has all {before} bookmarks already.").map_err(fail);
    }
    let tops = bookmarks::top_folders(&records);
    let existing = |name: &str| tops.iter().find(|(_, n)| n == name).map(|(id, _)| id.as_str());
    let place = match folder {
        Some(f) if existing(f).is_some() => format!("to \"{f}\""),
        Some(f) => format!("to \"{f}\", a new folder"),
        None => "where they were".to_owned(),
    };
    writeln!(out, "{count} bookmarks to add {place} ({} already there).", before - count)
        .map_err(fail)?;
    if !yes && !crate::device::confirm("Add them to the device?")? {
        session.cancel("Cancelled").map_err(fail)?;
        return Ok(());
    }
    // New items go after what's there.
    let after = |parent: Option<&str>| {
        records
            .values()
            .filter(|r| {
                let p = r.get("parent").and_then(|v| v.as_array()).and_then(|a| a.first()).and_then(|v| v.as_string());
                p == parent
            })
            .count()
    };
    let nodes = match folder {
        Some(f) => vec![bookmarks::Node::Folder(f.to_owned(), new)],
        None => new,
    };
    let prefix = new_ids("bookmark");
    let mut send = BTreeMap::new();
    let mut top = Vec::new();
    for (i, node) in nodes.into_iter().enumerate() {
        match node {
            bookmarks::Node::Folder(name, children) if existing(&name).is_some() => {
                let id = existing(&name);
                let prefix = format!("{prefix}{i}-");
                send.append(&mut bookmarks::to_records(&children, id, after(id), &prefix));
            }
            node => top.push(node),
        }
    }
    send.append(&mut bookmarks::to_records(&top, None, after(None), &prefix));
    session
        .send_linked(device, &records, &send, &computer_anchor())
        .map_err(fail)?;
    writeln!(out, "Added {count} bookmarks.").map_err(fail)
}
