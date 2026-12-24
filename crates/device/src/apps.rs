//! Apps on an iPhone, iPad or iPod touch: listing, installing and removing
//! them (`com.apple.mobile.installation_proxy`), packing an installed app
//! into an IPA on firmware that still can ("Archive", iOS 6 and older),
//! and reaching an app's data (`com.apple.mobile.house_arrest`).
//!
//! The installation service speaks lockdown's framing: a big-endian length,
//! then a plist. Long requests (Install, Archive) answer with progress
//! messages until `Status` is `Complete`, or with an `Error`.
//!
//! House arrest hands over an app's container as an AFC connection: the
//! whole container (`Documents`, `Library`, `tmp`, and on old firmware the
//! app bundle too) with `VendContainer`, or only `Documents` with
//! `VendDocuments`. Since iOS 8.3 the container is only vended for apps
//! that share files with iTunes or were installed for development; others
//! need `com.apple.afc2` (a jailbreak's whole-filesystem AFC).

use crate::afc::Afc;
use crate::lockdown::{read_message, write_message};
use crate::{Device, Error, Result, Stream};
use plist::{Dictionary, Value};

pub const INSTALLATION_PROXY: &str = "com.apple.mobile.installation_proxy";
pub const HOUSE_ARREST: &str = "com.apple.mobile.house_arrest";
/// A jailbreak's AFC over the whole filesystem.
pub const AFC2: &str = "com.apple.afc2";
/// Where IPAs are uploaded before installing.
pub const STAGING: &str = "/PublicStaging";

/// An installed app.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub version: String,
    /// "User" or "System".
    pub kind: String,
    /// Where the bundle is on the device ("/var/mobile/Applications/<UUID>/X.app").
    pub path: Option<String>,
    /// Where its data is ("/var/mobile/Applications/<UUID>" on old firmware,
    /// "/private/var/mobile/Containers/Data/Application/<UUID>" later).
    pub container: Option<String>,
    /// It shares files with iTunes (its Documents are reachable on any
    /// firmware).
    pub file_sharing: bool,
    /// Bytes, when the device says.
    pub size: Option<u64>,
    /// Of which its documents and data (the rest is the app itself).
    pub data_size: Option<u64>,
}

pub struct Installer {
    stream: Box<dyn Stream>,
    /// The request being answered, for explaining its errors.
    command: String,
}

impl Installer {
    pub fn connect(device: &Device) -> Result<Installer> {
        Ok(Installer {
            stream: device.start_service(INSTALLATION_PROXY)?,
            command: String::new(),
        })
    }

    fn request(&mut self, command: &str, args: Dictionary) -> Result<()> {
        let mut msg = args;
        msg.insert("Command".into(), command.into());
        self.command = command.to_owned();
        write_message(&mut self.stream, &msg)
    }

    /// Reads replies until the request completes, passing progress (0-100)
    /// and status text to `progress`. Returns the replies' contents.
    fn wait(&mut self, mut progress: impl FnMut(u64, &str)) -> Result<Vec<Dictionary>> {
        let mut replies = Vec::new();
        loop {
            let reply = read_message(&mut self.stream)?;
            if let Some(e) = reply.get("Error").and_then(Value::as_string) {
                let detail = reply
                    .get("ErrorDescription")
                    .and_then(Value::as_string)
                    .unwrap_or_default();
                return Err(Error::Refused(explain(&self.command, e, detail)));
            }
            let status = reply.get("Status").and_then(Value::as_string).unwrap_or("");
            if let Some(p) = reply
                .get("PercentComplete")
                .and_then(Value::as_unsigned_integer)
            {
                progress(p, status);
            }
            let done = status == "Complete";
            replies.push(reply);
            if done {
                return Ok(replies);
            }
        }
    }

    /// The installed apps: the user's, or with `system` all of them.
    pub fn list(&mut self, system: bool) -> Result<Vec<App>> {
        let mut options = Dictionary::new();
        options.insert(
            "ApplicationType".into(),
            if system { "Any" } else { "User" }.into(),
        );
        let attrs = [
            "CFBundleIdentifier",
            "CFBundleDisplayName",
            "CFBundleName",
            "CFBundleShortVersionString",
            "CFBundleVersion",
            "ApplicationType",
            "Path",
            "Container",
            "UIFileSharingEnabled",
            "StaticDiskUsage",
            "DynamicDiskUsage",
        ];
        options.insert(
            "ReturnAttributes".into(),
            Value::Array(attrs.iter().map(|&a| a.into()).collect()),
        );
        let mut args = Dictionary::new();
        args.insert("ClientOptions".into(), Value::Dictionary(options));
        self.request("Browse", args)?;
        let mut apps = Vec::new();
        for reply in self.wait(|_, _| {})? {
            let Some(list) = reply.get("CurrentList").and_then(Value::as_array) else {
                continue;
            };
            for a in list.iter().filter_map(Value::as_dictionary) {
                let s = |k: &str| a.get(k).and_then(Value::as_string).map(str::to_owned);
                let n = |k: &str| a.get(k).and_then(Value::as_unsigned_integer);
                let Some(id) = s("CFBundleIdentifier") else {
                    continue;
                };
                apps.push(App {
                    name: s("CFBundleDisplayName")
                        .or_else(|| s("CFBundleName"))
                        .unwrap_or_else(|| id.clone()),
                    version: s("CFBundleShortVersionString")
                        .or_else(|| s("CFBundleVersion"))
                        .unwrap_or_default(),
                    kind: s("ApplicationType").unwrap_or_default(),
                    path: s("Path"),
                    container: s("Container"),
                    file_sharing: a.get("UIFileSharingEnabled").and_then(Value::as_boolean)
                        == Some(true),
                    size: match (n("StaticDiskUsage"), n("DynamicDiskUsage")) {
                        (None, None) => None,
                        (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
                    },
                    data_size: n("DynamicDiskUsage"),
                    id,
                });
            }
        }
        apps.sort_by_key(|a| a.name.to_lowercase());
        Ok(apps)
    }

    /// Installs (or upgrades) the IPA already uploaded to `package` (a path
    /// on the AFC root, such as `/PublicStaging/x.ipa`).
    pub fn install(&mut self, package: &str, progress: impl FnMut(u64, &str)) -> Result<()> {
        let mut args = Dictionary::new();
        args.insert("PackagePath".into(), package.trim_start_matches('/').into());
        args.insert("ClientOptions".into(), Value::Dictionary(Dictionary::new()));
        self.request("Install", args)?;
        self.wait(progress).map(drop)
    }

    pub fn uninstall(&mut self, id: &str, progress: impl FnMut(u64, &str)) -> Result<()> {
        let mut args = Dictionary::new();
        args.insert("ApplicationIdentifier".into(), id.into());
        self.request("Uninstall", args)?;
        self.wait(progress).map(drop)
    }

    /// Packs an installed app into `/ApplicationArchives/<id>.zip` on the
    /// device (an IPA). With `data`, its Documents and Library go in too.
    /// Firmware since iOS 7 no longer does this.
    pub fn archive(&mut self, id: &str, data: bool, progress: impl FnMut(u64, &str)) -> Result<()> {
        let mut options = Dictionary::new();
        options.insert(
            "ArchiveType".into(),
            if data { "All" } else { "ApplicationOnly" }.into(),
        );
        // Keep the app installed.
        options.insert("SkipUninstall".into(), true.into());
        let mut args = Dictionary::new();
        args.insert("ApplicationIdentifier".into(), id.into());
        args.insert("ClientOptions".into(), Value::Dictionary(options));
        self.request("Archive", args)?;
        self.wait(progress).map(drop)
    }

    /// Removes the archive `archive` left on the device.
    pub fn remove_archive(&mut self, id: &str) -> Result<()> {
        let mut args = Dictionary::new();
        args.insert("ApplicationIdentifier".into(), id.into());
        args.insert("ClientOptions".into(), Value::Dictionary(Dictionary::new()));
        self.request("RemoveArchive", args)?;
        self.wait(|_, _| {}).map(drop)
    }
}

fn explain(command: &str, error: &str, detail: &str) -> String {
    let why = match error {
        "APIInternalError" | "UnknownCommand" if detail.is_empty() && command == "Archive" => {
            "the device doesn't do this (Archive is gone since iOS 7)"
        }
        // Seen on iOS 6 when installd wasn't running: AppSync's installer
        // restarts it with launchctl, which can fail over SSH.
        "APIInternalError" if detail.is_empty() && command == "Install" => {
            "the device's installer isn't answering; restarting the device usually brings it back"
        }
        "ApplicationVerificationFailed" => {
            "the app's signature isn't accepted (a cracked or re-signed IPA needs AppSync on a jailbroken device)"
        }
        "DeviceOSVersionTooLow" => "the app needs a newer iOS",
        "IncorrectArchitecture" => "the app isn't built for this device's processor",
        "PackageInspectionFailed" | "PackageExtractionFailed" => "the IPA is damaged or isn't an IPA",
        "APIEpicFail" => "the device's installer failed",
        _ => "",
    };
    match (why.is_empty(), detail.is_empty()) {
        (true, true) => error.to_owned(),
        (true, false) => format!("{error}: {detail}"),
        (false, true) => format!("{error}: {why}"),
        (false, false) => format!("{error}: {why} ({detail})"),
    }
}

/// An app's container (or with `documents_only`, its Documents folder) as
/// a file connection.
pub fn container(device: &Device, id: &str, documents_only: bool) -> Result<Afc> {
    let mut stream = device.start_service(HOUSE_ARREST)?;
    let mut msg = Dictionary::new();
    msg.insert(
        "Command".into(),
        if documents_only {
            "VendDocuments"
        } else {
            "VendContainer"
        }
        .into(),
    );
    msg.insert("Identifier".into(), id.into());
    write_message(&mut stream, &msg)?;
    let reply = read_message(&mut stream)?;
    if let Some(e) = reply.get("Error").and_then(Value::as_string) {
        let why = match e {
            // iOS 8.3 and later answer this for installed apps that don't
            // share files too (seen on 8.4.1).
            "InstallationLookupFailed" => format!(
                "{e}: no such app, or one that doesn't share files: iOS 8.3 and later only open the data of apps that do (a jailbreak's afc2 opens any)"
            ),
            "PermissionDenied" | "AccessDenied" => format!(
                "{e}: the device only opens the data of apps that share files (or with a jailbreak's afc2)"
            ),
            _ => e.to_owned(),
        };
        return Err(Error::Refused(why));
    }
    Ok(Afc::new(stream))
}

/// The whole filesystem, on a jailbroken device with afc2 installed.
pub fn root_filesystem(device: &Device) -> Result<Afc> {
    device.start_service(AFC2).map(Afc::new).map_err(|e| {
        Error::Refused(format!(
            "no afc2 (whole-filesystem access needs a jailbreak with afc2 installed): {e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_installer_errors() {
        assert!(explain("Install", "ApplicationVerificationFailed", "").contains("AppSync"));
        assert_eq!(explain("Install", "Weird", "x"), "Weird: x");
        assert!(explain("Archive", "APIInternalError", "").contains("iOS 7"));
        assert!(explain("Install", "APIInternalError", "").contains("restarting"));
    }
}
