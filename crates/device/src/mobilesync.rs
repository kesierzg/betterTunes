//! Contacts, calendars and Safari bookmarks, through the device's `com.apple.mobilesync`
//! service, as iTunes syncs them (the device side of Apple's old Sync
//! Services).
//!
//! A session is about one data class (`com.apple.Contacts`,
//! `com.apple.Calendars`). After the DeviceLink handshake the computer asks
//! to sync the class, giving the anchors of the last sync; the device says
//! whether it will send only what changed since (fast) or everything
//! (slow). Records come in batches of entities keyed by record ID, each
//! with `com.apple.syncservices.RecordEntityName` saying what it is; the
//! computer acknowledges each batch. It may then send records of its own:
//! new ones get IDs the device hands back. The session ends with a finish
//! (the anchors move on) or a cancel (nothing changes).
//!
//! Message names and order follow libimobiledevice's `mobilesync.c`.
//! Devices that sync contacts or calendars with iCloud refuse the class.

use crate::backup::{read_array, write_array};
use crate::{Device, Error, Result, Stream};
use plist::{Dictionary, Value};
use std::collections::BTreeMap;

pub const SERVICE: &str = "com.apple.mobilesync";
pub const CONTACTS: &str = "com.apple.Contacts";
pub const CALENDARS: &str = "com.apple.Calendars";
pub const BOOKMARKS: &str = "com.apple.Bookmarks";

/// Where the device keeps a record sent as `id` without a remap: under
/// that ID, or else under a new one (not in `before`, not taken by another
/// record) holding the same plain fields.
fn find_new(
    id: &str,
    sent: &Dictionary,
    before: &Records,
    now: &Records,
    taken: &BTreeMap<String, String>,
) -> Option<String> {
    if now.contains_key(id) {
        return Some(id.to_owned());
    }
    now.iter()
        .filter(|(n, _)| !before.contains_key(*n) && !taken.values().any(|t| t == *n))
        .find(|(_, r)| same_fields(sent, r))
        .map(|(n, _)| n.clone())
}

/// Whether `device` has every plain (non-list) field of `sent`.
fn same_fields(sent: &Dictionary, device: &Dictionary) -> bool {
    sent.iter()
        .filter(|(_, v)| !matches!(v, Value::Array(_)))
        .all(|(k, v)| device.get(k) == Some(v))
}

/// Relationships from a record to the one it belongs to.
const LINKS: [&str; 5] = ["contact", "calendar", "owner", "parent", "main event"];

/// The key naming a record's entity.
pub const ENTITY_NAME: &str = "com.apple.syncservices.RecordEntityName";
const EMPTY: &str = "___EmptyParameterString___";

/// The data class versions iTunes gives.
fn class_version(class: &str) -> u64 {
    match class {
        CALENDARS => 107,
        // Not seen from iTunes yet: a guess.
        BOOKMARKS => 102,
        _ => 106,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncType {
    /// Only changes since the anchors.
    Fast,
    /// Everything: the anchors didn't match.
    Slow,
    /// The device wants to be filled again from the computer.
    Reset,
}

/// Records by ID.
pub type Records = BTreeMap<String, Dictionary>;

pub struct Session {
    stream: Box<dyn Stream>,
    class: String,
    pub sync_type: SyncType,
    /// The anchor the device gave for this sync: pass it next time.
    pub device_anchor: String,
}

impl Session {
    /// Opens the service and starts syncing `class`. `anchors` are the
    /// device's and this computer's from the last sync (None the first
    /// time); `computer_anchor` is this sync's.
    pub fn start(
        device: &Device,
        class: &str,
        device_anchor: Option<&str>,
        computer_anchor: &str,
    ) -> Result<Session> {
        Self::start_with_version(device, class, class_version(class), device_anchor, computer_anchor)
    }

    /// [`Session::start`] with the data class version given.
    pub fn start_with_version(
        device: &Device,
        class: &str,
        version: u64,
        device_anchor: Option<&str>,
        computer_anchor: &str,
    ) -> Result<Session> {
        // Right after a session ends, iPhone OS 1.x turns the next one
        // down for a moment while its sync agent restarts.
        let mut tries = 0;
        let mut stream = loop {
            match device.start_service(SERVICE) {
                Err(Error::Protocol(_)) if tries < 5 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                other => break other?,
            }
        };
        handshake(&mut stream)?;
        write_array(
            &mut stream,
            vec![
                "SDMessageSyncDataClassWithDevice".into(),
                class.into(),
                device_anchor.unwrap_or("---").into(),
                computer_anchor.into(),
                Value::Integer(version.into()),
                EMPTY.into(),
            ],
        )?;
        let reply = read_array(&mut stream)?;
        match name(&reply) {
            Some("SDMessageSyncDataClassWithComputer") => {}
            Some("SDMessageRefuseToSyncDataClassWithComputer") => {
                return Err(Error::Refused(format!(
                    "the device won't sync {}: {} (is it synced with iCloud?)",
                    describe_class(class),
                    text(reply.get(2)).unwrap_or("no reason given")
                )));
            }
            Some("SDMessageCancelSession") => {
                return Err(Error::Refused(format!(
                    "the device cancelled syncing {}: {}",
                    describe_class(class),
                    text(reply.get(2)).unwrap_or("no reason given")
                )));
            }
            _ => return Err(Error::protocol(format!("unexpected reply {reply:?}"))),
        }
        let sync_type = match text(reply.get(4)) {
            Some("SDSyncTypeFast") => SyncType::Fast,
            Some("SDSyncTypeReset") => SyncType::Reset,
            _ => SyncType::Slow,
        };
        Ok(Session {
            stream,
            class: class.into(),
            sync_type,
            device_anchor: text(reply.get(2)).unwrap_or("---").to_owned(),
        })
    }

    /// Every record the device has (or, in a fast sync, the changes since
    /// the last one; `all` asks for everything regardless).
    pub fn records(&mut self, all: bool) -> Result<Records> {
        let request = if all || self.sync_type != SyncType::Fast {
            "SDMessageGetAllRecordsFromDevice"
        } else {
            "SDMessageGetChangesFromDevice"
        };
        write_array(
            &mut self.stream,
            vec![request.into(), self.class.as_str().into()],
        )?;
        let mut records = Records::new();
        loop {
            let msg = read_array(&mut self.stream)?;
            match name(&msg) {
                Some("SDMessageProcessChanges") => {}
                Some("SDMessageCancelSession") => {
                    return Err(Error::Refused(format!(
                        "the device cancelled the sync: {}",
                        text(msg.get(2)).unwrap_or("no reason given")
                    )))
                }
                _ => return Err(Error::protocol(format!("unexpected message {msg:?}"))),
            }
            if let Some(Value::Dictionary(batch)) = msg.get(2) {
                for (id, record) in batch {
                    if let Value::Dictionary(r) = record {
                        records.insert(id.clone(), r.clone());
                    }
                }
            }
            let more = msg.get(3).and_then(Value::as_boolean).unwrap_or(false);
            write_array(
                &mut self.stream,
                vec![
                    "SDMessageAcknowledgeChangesFromDevice".into(),
                    self.class.as_str().into(),
                ],
            )?;
            if !more {
                return Ok(records);
            }
        }
    }

    /// Sends new or changed records (after [`Session::records`]). Records
    /// not sent are left as they are. Returns the IDs the device gave the
    /// new records, by the IDs they were sent with.
    pub fn send(&mut self, records: &Records) -> Result<BTreeMap<String, String>> {
        let msg = read_array(&mut self.stream)?;
        match name(&msg) {
            Some("SDMessageDeviceReadyToReceiveChanges") => {}
            Some("SDMessageCancelSession") => {
                return Err(Error::Refused(format!(
                    "the device cancelled the sync: {}",
                    text(msg.get(2)).unwrap_or("no reason given")
                )))
            }
            _ => return Err(Error::protocol(format!("unexpected message {msg:?}"))),
        }
        write_array(
            &mut self.stream,
            vec![
                "DLMessagePing".into(),
                "Preparing to get changes for device".into(),
            ],
        )?;
        let entities: Dictionary = records
            .iter()
            .map(|(id, r)| (id.clone(), Value::Dictionary(r.clone())))
            .collect();
        let mut names: Vec<&str> = records
            .values()
            .filter_map(|r| r.get(ENTITY_NAME).and_then(Value::as_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut actions = Dictionary::new();
        actions.insert(
            "SyncDeviceLinkEntityNamesKey".into(),
            Value::Array(names.into_iter().map(Value::from).collect()),
        );
        // Not "all records sent": the device keeps what isn't mentioned.
        actions.insert(
            "SyncDeviceLinkAllRecordsOfPulledEntityTypeSentKey".into(),
            false.into(),
        );
        write_array(
            &mut self.stream,
            vec![
                "SDMessageProcessChanges".into(),
                self.class.as_str().into(),
                Value::Dictionary(entities),
                false.into(), // no more to come
                Value::Dictionary(actions),
            ],
        )?;
        let reply = read_array(&mut self.stream)?;
        if std::env::var_os("BT_DEBUG_SYNC").is_some() {
            eprintln!("device reply: {reply:?}");
        }
        match name(&reply) {
            Some("SDMessageRemapRecordIdentifiers") => {}
            Some("SDMessageCancelSession") => {
                return Err(Error::Refused(format!(
                    "the device cancelled the sync: {}",
                    text(reply.get(2)).unwrap_or("no reason given")
                )))
            }
            _ => return Err(Error::protocol(format!("unexpected reply {reply:?}"))),
        }
        Ok(match reply.get(2) {
            Some(Value::Dictionary(d)) => d
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_string()?.to_owned())))
                .collect(),
            _ => BTreeMap::new(),
        })
    }

    /// Ends the sync: the device keeps what was sent and moves its anchor.
    pub fn finish(mut self) -> Result<()> {
        write_array(
            &mut self.stream,
            vec![
                "SDMessageFinishSessionOnDevice".into(),
                self.class.as_str().into(),
            ],
        )?;
        let reply = read_array(&mut self.stream)?;
        if name(&reply) != Some("SDMessageDeviceFinishedSession") {
            return Err(Error::protocol(format!("unexpected reply {reply:?}")));
        }
        disconnect(&mut self.stream);
        Ok(())
    }

    /// Sends new records that link to each other (a contact's phone
    /// numbers, a calendar's events, a folder's bookmarks), then finishes.
    ///
    /// iPhone OS 1.x stores a record only once what it links to is on the
    /// device under the device's own ID: a phone number sent beside its new
    /// contact is dropped, an event beside its new calendar lands in the
    /// default one. So records go in rounds, each in its own session: first
    /// those whose links (`contact`, `calendar`, `owner`, `parent`, ...)
    /// point at nothing new, then the ones linking to those, with the IDs
    /// the device gave them. The lists on the other side (`phone numbers`,
    /// `children`, ...) are left out: the device fills them in. A device
    /// that files a record under an ID of its own without saying so (1.x
    /// does with contacts) has it found among the records that weren't
    /// there before, by its fields. `known` is what the device had (from
    /// [`Session::records`]). Returns the device's ID for every record sent.
    pub fn send_linked(
        self,
        device: &Device,
        known: &Records,
        records: &Records,
        computer_anchor: &str,
    ) -> Result<BTreeMap<String, String>> {
        let mut known = known.clone();
        let mut unresolved: Vec<String> = Vec::new();
        let new: std::collections::HashSet<&String> = records.keys().collect();
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        let mut pending: Vec<&String> = records.keys().collect();
        let class = self.class.clone();
        let mut session = Some(self);
        while !pending.is_empty() {
            // Each round after the first has a session of its own, which
            // first finds where the last round's records went.
            let mut s = match session.take() {
                Some(s) => s,
                None => {
                    let mut s = Session::start(device, &class, None, computer_anchor)?;
                    let now = s.records(true)?;
                    for id in unresolved.drain(..) {
                        let found = find_new(&id, &records[&id], &known, &now, &ids);
                        if std::env::var_os("BT_DEBUG_SYNC").is_some() {
                            eprintln!("{id} is now {found:?}");
                        }
                        if let Some(found) = found {
                            ids.insert(id, found);
                        }
                    }
                    known = now;
                    s
                }
            };
            let mut round = Records::new();
            let mut later = Vec::new();
            for id in pending {
                let record = &records[id];
                let mut out = Dictionary::new();
                let mut ready = true;
                for (key, value) in record {
                    let Value::Array(items) = value else {
                        out.insert(key.clone(), value.clone());
                        continue;
                    };
                    let refs: Vec<&str> = items.iter().filter_map(Value::as_string).collect();
                    let links_new = refs.iter().any(|r| new.iter().any(|n| n.as_str() == *r));
                    if !links_new {
                        out.insert(key.clone(), value.clone());
                    } else if LINKS.contains(&key.as_str()) {
                        if refs.iter().all(|r| ids.contains_key(*r)) {
                            let mapped = refs.iter().map(|r| Value::from(ids[*r].clone())).collect();
                            out.insert(key.clone(), Value::Array(mapped));
                        } else {
                            ready = false;
                        }
                    }
                    // Other lists naming new records are the device's to fill.
                }
                if ready {
                    round.insert(id.clone(), out);
                } else {
                    later.push(id);
                }
            }
            if round.is_empty() {
                let _ = s.cancel("Records link to each other in a loop");
                return Err(Error::protocol("records link to each other in a loop"));
            }
            if std::env::var_os("BT_DEBUG_SYNC").is_some() {
                eprintln!("round: {round:?}");
            }
            let remap = s.send(&round)?;
            for id in round.keys() {
                match remap.get(id) {
                    Some(given) => {
                        ids.insert(id.clone(), given.clone());
                    }
                    None => {
                        // Kept under the ID sent, or renamed silently.
                        ids.insert(id.clone(), id.clone());
                        unresolved.push(id.clone());
                    }
                }
            }
            s.finish()?;
            pending = later;
        }
        Ok(ids)
    }

    /// Ends the sync without changing anything on the device.
    pub fn cancel(mut self, reason: &str) -> Result<()> {
        write_array(
            &mut self.stream,
            vec![
                "SDMessageCancelSession".into(),
                self.class.as_str().into(),
                reason.into(),
            ],
        )?;
        disconnect(&mut self.stream);
        Ok(())
    }
}

/// DeviceLink's version exchange: the device says its version, it's taken.
fn handshake(stream: &mut Box<dyn Stream>) -> Result<()> {
    let hello = read_array(stream)?;
    if name(&hello) != Some("DLMessageVersionExchange") {
        return Err(Error::protocol(format!(
            "sync service opened with {hello:?}"
        )));
    }
    let major = hello
        .get(1)
        .and_then(Value::as_unsigned_integer)
        .unwrap_or(0);
    write_array(
        stream,
        vec![
            "DLMessageVersionExchange".into(),
            "DLVersionsOk".into(),
            Value::Integer(major.into()),
        ],
    )?;
    let ready = read_array(stream)?;
    if name(&ready) != Some("DLMessageDeviceReady") {
        return Err(Error::protocol(format!(
            "sync service not ready: {ready:?}"
        )));
    }
    Ok(())
}

fn disconnect(stream: &mut Box<dyn Stream>) {
    let _ = write_array(
        stream,
        vec![
            "DLMessageDisconnect".into(),
            "All done, thanks for the memories".into(),
        ],
    );
}

fn name(msg: &[Value]) -> Option<&str> {
    msg.first().and_then(Value::as_string)
}

fn text(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_string).filter(|s| *s != EMPTY)
}

fn describe_class(class: &str) -> &str {
    match class {
        CONTACTS => "contacts",
        CALENDARS => "calendars",
        BOOKMARKS => "bookmarks",
        other => other,
    }
}
