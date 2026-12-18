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
        let mut stream = device.start_service(SERVICE)?;
        handshake(&mut stream)?;
        write_array(
            &mut stream,
            vec![
                "SDMessageSyncDataClassWithDevice".into(),
                class.into(),
                device_anchor.unwrap_or("---").into(),
                computer_anchor.into(),
                Value::Integer(class_version(class).into()),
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
