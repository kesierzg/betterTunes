//! `bt contacts` and `bt calendars`: the device's contacts and calendar
//! events, through its sync service (see `bettertunes_device::mobilesync`),
//! to and from vCard and iCalendar files.
//!
//! Reading changes nothing on the device (the sync is cancelled). Adding
//! first saves everything the device has to a file in betterTunes' data
//! folder, leaves out what's already there (same name and numbers, or same
//! title and time), and sends only new records: nothing on the device is
//! changed or removed. Devices that sync contacts or calendars with iCloud
//! refuse.

use bettertunes_core::{calendars, contacts, profile};
use bettertunes_device::mobilesync::{self, Records, Session};
use bettertunes_device::Device;
use clap::{Args, Subcommand};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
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
            eprintln!("bt: {e}");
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
            let list = contacts::from_records(&read_all(&device, mobilesync::CONTACTS)?);
            std::fs::write(&file, contacts::to_vcard(&list)).map_err(fail)?;
            writeln!(out, "Saved {} contacts to {}.", list.len(), file.display()).map_err(fail)
        }
        ContactsCommand::Add { files, yes } => add_contacts(&device, &files, yes, out),
    })())
}

fn add_contacts(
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
        .send(&contacts::to_records(&new, "bettertunes-"))
        .map_err(fail)?;
    session.finish().map_err(fail)?;
    writeln!(
        out,
        "Added {} contacts ({} records taken by the device).",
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
            let mut events = calendars::from_records(&read_all(&device, mobilesync::CALENDARS)?);
            if let Some(c) = &calendar {
                events.retain(|e| e.calendar.as_deref() == Some(c));
            }
            let name = calendar.as_deref().unwrap_or("Device calendars");
            std::fs::write(&file, calendars::to_ics(&events, name)).map_err(fail)?;
            writeln!(out, "Saved {} events to {}.", events.len(), file.display()).map_err(fail)
        }
        CalendarsCommand::Add {
            files,
            calendar,
            yes,
        } => add_events(&device, &files, calendar, yes, out),
    })())
}

/// Same title and start: the same event.
fn event_key(e: &calendars::Event) -> (String, i64) {
    (
        e.summary.clone().unwrap_or_default().trim().to_lowercase(),
        e.start,
    )
}

fn add_events(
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
        .unwrap_or_else(|| "bettertunes-calendar".into());
    let mut send = calendars::to_records(&new, &calendar_id, "bettertunes-event-");
    if existing.is_none() {
        send.insert(calendar_id, calendars::calendar_record(&target));
    }
    session.send(&send).map_err(fail)?;
    session.finish().map_err(fail)?;
    writeln!(out, "Added {} events to \"{target}\".", new.len()).map_err(fail)
}
