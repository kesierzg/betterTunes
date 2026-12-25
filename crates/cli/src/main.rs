use bettertunes_core::profile::{self, PathMap, Settings};
use bettertunes_core::sync::Remap;
use bettertunes_core::{clones, Library, Track};
use bettertunes_device::{find_devices, ipod, lockdown::Lockdown, model_name, Device};
use bettertunes_engine::library::{open_library, remap};
use bettertunes_engine::{
    apps, backupall, books, device, files, host, jailbreak, media, navidrome, pim, pull, ipas, ondevice, ssh, store, sync,
    transfer, watch,
};
use bettertunes_engine::note;
use clap::{Parser, Subcommand};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod jobhost;
mod progress;
mod serve;
mod terminal;
mod tui;

/// betterTunes: manage your music library and sync it to iPods and iPhones.
#[derive(Parser)]
#[command(name = "bt", version)]
struct Cli {
    /// Library to open: iTunes Library.itl, a .musiclibrary bundle,
    /// Library.musicdb, or an iTunes XML export. Defaults to the usual
    /// Music/iTunes locations.
    #[arg(short, long, global = true)]
    library: Option<PathBuf>,

    /// Rewrite song paths from FROM to TO, for a library made on another Mac
    /// (e.g. `/Users/me=/Volumes/Mac/Users/me`).
    #[arg(long, value_name = "FROM=TO", global = true, value_parser = parse_remap)]
    remap: Vec<(PathBuf, PathBuf)>,

    /// Without a command, opens the full-screen view for choosing what to
    /// sync.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List connected iPhones, iPod touches and mounted iPods.
    Devices,
    /// Let another computer sync the devices plugged into this one: serve
    /// them, including ones only betterTunes can drive (first iPod touch),
    /// as a usbmuxd socket. Forward it with `ssh -L` and set
    /// USBMUXD_SOCKET_ADDRESS to it there. Runs until stopped.
    ServeUsb {
        /// Where to listen.
        #[arg(default_value = "/tmp/bt-relay.sock")]
        socket: PathBuf,
    },
    /// Serve another program, such as a graphical front end: JSON-RPC, one
    /// message a line, on standard input and output, or on a Unix socket
    /// with --socket. docs/FRONTENDS.md describes it. Runs until its input
    /// ends (or, on a socket, until stopped).
    Serve {
        /// Listen on a socket instead (default: bt.sock in betterTunes'
        /// data folder). Only this user can connect.
        #[arg(long, value_name = "PATH")]
        socket: Option<Option<PathBuf>>,
    },
    /// Pair an iPod touch or iPhone that only betterTunes can reach (such as
    /// a first-generation iPod touch on current macOS). This stores
    /// betterTunes' certificates on the device, as iTunes does.
    Pair {
        /// UDID of the device; needed only when several are connected.
        udid: Option<String>,
    },
    /// Choose what to sync to a device (playlists, artists, albums, genres
    /// or everything) and whether to convert songs to AAC, and check it fits.
    Sync(sync::SyncArgs),
    /// Bring changes made on a device back into iTunes: songs added to
    /// playlists on an iPhone (merging the "Name 1" copies iTunes makes),
    /// and play counts and ratings from an iPod touch.
    Pull {
        /// Device: UDID (or its start) or name.
        #[arg(short, long)]
        device: Option<String>,
        /// Save the AppleScript here instead of running it.
        #[arg(long, value_name = "FILE")]
        script: Option<PathBuf>,
        /// Apply without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Back up chosen parts of a device: full (iTunes format), apps,
    /// photos, memos, music the library lacks, jailbreak files.
    Backup(backupall::BackupArgs),
    /// Put a folder made by `bt backup` on a device, the parts chosen:
    /// jailbreak, apps and data, photos, memos, contacts, calendars,
    /// bookmarks, iOS settings, home screen layout.
    Restore(transfer::RestoreArgs),
    /// Move to a new phone: the parts chosen copied off the old one and
    /// put on the new one (App Store apps decrypted on the way, so they
    /// open with another Apple ID). Both connected.
    Transfer(transfer::TransferArgs),
    /// Back up or clear the music on an iPhone or iPod touch.
    Device(device::DeviceArgs),
    /// Photos: copy the Camera Roll off the device, put photos from here
    /// into it, or move a synced album into it.
    Photos(media::PhotosArgs),
    /// Voice memos: copy them off the device, or onto it.
    Memos(media::MemosArgs),
    /// Contacts: list them, save them as a vCard file, add contacts from
    /// vCard files (nothing on the device is changed or removed)
    Contacts(pim::ContactsArgs),
    /// Books: put ePub and PDF files into iBooks, list them, take them off
    Books(books::BooksArgs),
    /// Calendars: list them, save events as an .ics file, add events from
    /// .ics files to a calendar on the device
    Calendars(pim::CalendarsArgs),
    /// Safari bookmarks: list them, save them as a bookmarks HTML file,
    /// add bookmarks from a browser's exported file
    Bookmarks(pim::BookmarksArgs),
    /// Apps: list, install and remove them, back up apps (IPA) and their
    /// data, put data back.
    Apps(apps::AppsArgs),
    /// The App Store account's apps, as iTunes used to show them: sign in,
    /// list what's bought, search, and download IPAs, also older versions
    /// for old devices. Uses ipatool.
    Store(store::StoreArgs),
    /// The IPAs on this computer: downloaded, dumped off devices, or in
    /// folders of yours. List them, add some, install them.
    Ipas(ipas::IpasArgs),
    /// The movies, TV shows and music videos on a device: list them, copy
    /// them off, take them off. `bt sync videos` puts them on.
    Videos(ondevice::VideosArgs),
    /// Ringtones: list them, add them from any sound file, copy them off,
    /// take them off.
    Ringtones(ondevice::RingtonesArgs),
    /// Jailbreak: list, back up and restore package manager sources,
    /// installed packages (as .deb files) and tweak preferences (afc2).
    Jailbreak(jailbreak::JailbreakArgs),
    /// Files on the device: list, copy off and on, rename, delete. The
    /// media area by default; `--root` the whole filesystem (afc2), `--app`
    /// an app's files.
    Files(files::FilesArgs),
    /// Stay running and act when a device is connected: copy its new photos
    /// to the folder `bt photos auto` set. Runs until stopped.
    Watch {
        /// Seconds between looks for devices.
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Start it at login (a launch agent on macOS, a systemd user
        /// service on Linux), and now.
        #[arg(long, conflicts_with = "uninstall")]
        install: bool,
        /// Stop starting it at login.
        #[arg(long)]
        uninstall: bool,
    },
    /// Show or choose the library to use, e.g. another Mac's mounted over
    /// the network: `bt library /Volumes/macOS/Users/me/Music/iTunes`.
    Library {
        /// iTunes folder or library file. Without it, shows the current one.
        path: Option<PathBuf>,
        /// Go back to this computer's own library.
        #[arg(long, conflicts_with_all = ["path", "navidrome"])]
        reset: bool,
        /// Use a Navidrome (or other Subsonic) server instead: its address,
        /// such as https://music.example.com. Asks for the password (or
        /// reads BT_NAVIDROME_PASSWORD); only a login token is kept.
        #[arg(long, value_name = "URL", conflicts_with = "path", requires = "user")]
        navidrome: Option<String>,
        /// The account on the Navidrome server.
        #[arg(long)]
        user: Option<String>,
    },
    /// Show or change settings for every device: `bt settings
    /// fast-transfers off` turns faster copying off if a device has trouble
    /// with it.
    Settings {
        #[command(subcommand)]
        change: Option<SettingsCommand>,
    },
    /// Show a summary of the library.
    Info,
    /// List tracks.
    Tracks {
        /// Only tracks backed by a local file (the ones that can be synced).
        #[arg(long)]
        local: bool,
    },
    /// List your playlists (with IDs and lengths), or the tracks of one.
    Playlists {
        /// Playlist to show the tracks of: name, part of the name, or ID.
        name: Option<String>,
        /// Order of the list.
        #[arg(long, value_enum, default_value_t = SortBy::Library)]
        sort: SortBy,
        /// Include iTunes' built-in playlists (Music, Films, Podcasts...).
        #[arg(long)]
        all: bool,
    },
    /// Find "Name 1" copies that iTunes made of playlists edited on an
    /// iPhone/iPod, and optionally write an AppleScript that merges them.
    Clones {
        /// Leave out the pair whose original (or copy) has this name.
        #[arg(long, value_name = "NAME")]
        exclude: Vec<String>,
        /// Write the merge AppleScript to this file (run it on the Mac with
        /// iTunes, e.g. `osascript FILE`).
        #[arg(long, value_name = "FILE")]
        script: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SortBy {
    /// As in iTunes.
    Library,
    Name,
    Songs,
    Length,
}

fn main() -> ExitCode {
    if ssh::askpass() {
        return ExitCode::SUCCESS;
    }
    if jobhost::wanted() {
        return job();
    }
    let cli = Cli::parse();
    if let Some(Command::Serve { socket }) = cli.command {
        fast_transfers();
        let commands = serve::describe(&<Cli as clap::CommandFactory>::command());
        let served = socket
            .map(|path| path.map_or_else(serve::default_socket, Ok))
            .transpose()
            .and_then(|socket| serve::run(cli.library, cli.remap, commands, socket));
        return match served {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("bt: {e}");
                ExitCode::FAILURE
            }
        };
    }
    bettertunes_engine::host::set(Box::new(terminal::Terminal::new()));
    run(cli, Box::new(io::stdout().lock()))
}

/// One command run for `bt serve`, which talks to it through its host.
fn job() -> ExitCode {
    let started = jobhost::start();
    bettertunes_engine::host::set(Box::new(jobhost::JobHost));
    let job = match started {
        Ok(job) => job,
        Err(e) => {
            note!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let code = match Cli::try_parse() {
        Ok(Cli { command: None | Some(Command::Serve { .. } | Command::ServeUsb { .. }), .. }) => {
            note!("this command can't be run as a job");
            ExitCode::FAILURE
        }
        Ok(cli) => run(cli, Box::new(jobhost::Output::default())),
        Err(e) => {
            note!("{}", e.to_string().trim_end());
            ExitCode::from(2)
        }
    };
    job.finish();
    code
}

fn fast_transfers() {
    bettertunes_device::set_fast_transfers(
        Settings::load()
            .ok()
            .and_then(|s| s.fast_transfers)
            .unwrap_or(true),
    );
}

fn run(cli: Cli, mut out: Box<dyn Write>) -> ExitCode {
    fast_transfers();
    let Some(command) = cli.command else {
        if !io::stdout().is_terminal() {
            note!("bt: no terminal for the full-screen view; see `bt --help`");
            return ExitCode::FAILURE;
        }
        let Some((mut lib, path)) = open_library(cli.library) else {
            return ExitCode::FAILURE;
        };
        // Videos added from outside the library, for every device.
        let profiles = profile::Profile::all().unwrap_or_default();
        let videos: Vec<PathBuf> = profiles
            .iter()
            .flat_map(|p| p.selection.videos.iter().cloned())
            .collect();
        let kinds = profiles
            .iter()
            .flat_map(|p| p.selection.video_kinds.clone())
            .collect();
        sync::add_videos(&mut lib, &videos, &kinds);
        return match tui::run(&lib, &path, &remap(cli.remap)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                note!("bt: {e}");
                ExitCode::FAILURE
            }
        };
    };
    let out = &mut out;
    let result = match command {
        Command::Devices => list_devices(out),
        Command::ServeUsb { socket } => {
            note!("bt: serving devices on {} (ctrl-c stops)", socket.display());
            match bettertunes_device::relay::serve(&socket, |m| note!("bt: {m}")) {
                Ok(()) => Ok(ExitCode::SUCCESS),
                Err(e) => {
                    note!("bt: {e}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
        Command::Serve { .. } => unreachable!("handled before"),
        Command::Pair { udid } => pair(udid.as_deref(), out),
        Command::Device(args) => device::run(args, out),
        Command::Backup(args) => backupall::run(args, cli.library.clone(), out),
        Command::Restore(args) => transfer::restore_cmd(args, out),
        Command::Transfer(args) => transfer::transfer_cmd(args, cli.library.clone(), out),
        Command::Photos(args) => media::photos(args, out),
        Command::Memos(args) => media::memos(args, out),
        Command::Contacts(args) => pim::contacts_cmd(args, out),
        Command::Books(args) => books::run(args, out),
        Command::Calendars(args) => pim::calendars_cmd(args, out),
        Command::Bookmarks(args) => pim::bookmarks_cmd(args, out),
        Command::Apps(args) => apps::run(args, out),
        Command::Store(args) => store::run(args, out),
        Command::Ipas(args) => ipas::run(args, out),
        Command::Videos(args) => ondevice::run_videos(args, out),
        Command::Ringtones(args) => ondevice::run_ringtones(args, out),
        Command::Jailbreak(args) => jailbreak::run(args, out),
        Command::Files(args) => files::run(args, out),
        Command::Watch {
            interval,
            install,
            uninstall,
        } => watch::run(interval, install, uninstall, out),
        Command::Pull {
            device,
            script,
            yes,
        } => (|| {
            let Some(profile) = sync::resolve(device.as_deref(), false) else {
                return Ok(ExitCode::FAILURE);
            };
            let Some((lib, _)) = open_library(cli.library) else {
                return Ok(ExitCode::FAILURE);
            };
            pull::run(&profile, &lib, script, yes, out)
        })(),
        Command::Library {
            navidrome: Some(url),
            user,
            ..
        } => set_navidrome(&url, user.as_deref().unwrap_or_default(), out),
        Command::Library { path, reset, .. } => set_library(path, reset, cli.remap, out),
        Command::Settings { change } => settings(change, out),
        Command::Sync(args) => sync::run(
            args,
            &remap(cli.remap),
            || open_library(cli.library).map(|(l, _)| l),
            out,
        ),
        command => {
            let Some((lib, path)) = open_library(cli.library) else {
                return ExitCode::FAILURE;
            };
            report(&lib, &path, command, out)
        }
    };
    match result {
        Ok(code) => code,
        // Output piped into e.g. `head`, which exited early.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            note!("bt: {e}");
            ExitCode::FAILURE
        }
    }
}

fn parse_remap(s: &str) -> Result<(PathBuf, PathBuf), String> {
    let (from, to) = s.split_once('=').ok_or("expected FROM=TO")?;
    Ok((from.into(), to.into()))
}

/// `bt library`: shows, sets or resets the library to use.
/// `bt library --navidrome URL --user NAME`: logs in and keeps the token.
fn set_navidrome(url: &str, user: &str, out: &mut impl Write) -> io::Result<ExitCode> {
    let password = match std::env::var("BT_NAVIDROME_PASSWORD") {
        Ok(p) => p,
        Err(_) => match host::get().password(&format!("Password for {user}"))? {
            Some(p) => p,
            None => {
                note!("bt: no terminal to ask for the password in; set BT_NAVIDROME_PASSWORD");
                return Ok(ExitCode::FAILURE);
            }
        },
    };
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    let server = match bettertunes_core::subsonic::Server::login(&url, user, &password) {
        Ok(s) => s,
        Err(e) => {
            note!("bt: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let lib = match navidrome::open(&server) {
        Ok(l) => l,
        Err(e) => {
            note!("bt: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut settings = Settings::load().map_err(io::Error::other)?;
    settings.navidrome = Some(server);
    settings.save().map_err(io::Error::other)?;
    writeln!(
        out,
        "Library: Navidrome at {url}: {} songs, {} playlists. Songs are downloaded when a sync needs them.",
        lib.tracks.len(),
        lib.playlists.len()
    )?;
    Ok(ExitCode::SUCCESS)
}

fn set_library(
    path: Option<PathBuf>,
    reset: bool,
    remap_args: Vec<(PathBuf, PathBuf)>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let mut settings = Settings::load().map_err(io::Error::other)?;
    if reset {
        // Only the library's settings; the identity given to phones stays.
        settings.library = None;
        settings.remap.clear();
        settings.navidrome = None;
        settings.save().map_err(io::Error::other)?;
        writeln!(out, "Using this computer's own library again.")?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(path) = path else {
        if let Some(server) = &settings.navidrome {
            writeln!(
                out,
                "Library: Navidrome at {} (account {})",
                server.url, server.user
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        let (source, path) = match &settings.library {
            Some(p) => ("set with `bt library`", Some(p.clone())),
            None => (
                "this computer's",
                Library::default_paths().into_iter().find(|p| p.exists()),
            ),
        };
        let Some(path) = path else {
            writeln!(out, "No library found; choose one with `bt library PATH`.")?;
            return Ok(ExitCode::SUCCESS);
        };
        writeln!(out, "Library ({source}): {}", path.display())?;
        for m in &settings.remap {
            writeln!(
                out,
                "Song files: {} is read from {}",
                m.from.display(),
                m.to.display()
            )?;
        }
        if !path.exists() {
            writeln!(
                out,
                "Not available right now: is the other Mac's disk mounted?"
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    };
    let path = std::path::absolute(&path)?;
    let lib = match Library::open(&path) {
        Ok(lib) => lib,
        Err(e) => {
            note!("bt: {}: {e}", path.display());
            return Ok(ExitCode::FAILURE);
        }
    };
    // Given mappings win over the guess from where the library is mounted.
    let maps: Vec<PathMap> = if remap_args.is_empty() {
        profile::guess_remap(&path).into_iter().collect()
    } else {
        remap_args
            .into_iter()
            .map(|(from, to)| PathMap { from, to })
            .collect()
    };
    let remap = Remap(
        maps.iter()
            .map(|m| (m.from.clone(), m.to.clone()))
            .collect(),
    );
    // Check a sample of songs can be found here.
    let sample: Vec<_> = lib
        .tracks
        .iter()
        .filter_map(|t| t.location.as_ref())
        .take(50)
        .collect();
    let found = sample.iter().filter(|p| remap.apply(p).is_file()).count();
    settings.library = Some(path.clone());
    settings.navidrome = None;
    settings.remap = maps;
    settings.save().map_err(io::Error::other)?;
    let playlists = lib.playlists.iter().filter(|p| p.is_user()).count();
    writeln!(
        out,
        "Using {} ({} songs, {playlists} playlists).",
        path.display(),
        lib.tracks.len()
    )?;
    for m in &settings.remap {
        writeln!(
            out,
            "Song files under {} on that Mac are read from {}.",
            m.from.display(),
            m.to.display()
        )?;
    }
    if found < sample.len() {
        writeln!(
            out,
            "Warning: only {found} of {} sampled song files were found here; \
             use --remap FROM=TO if they live elsewhere.",
            sample.len()
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// "Model, iOS version, "name"", read inside a session when the device is
/// paired. Unpaired old firmware reveals little more than its name.
fn device_summary(d: &Device) -> bettertunes_device::Result<String> {
    let (mut l, paired) = match d.session() {
        Ok(l) => (l, true),
        Err(_) => (Lockdown::connect(d)?, false),
    };
    let mut value = |key| -> bettertunes_device::Result<Option<String>> {
        match l.get_value(key) {
            Ok(v) => Ok(v.and_then(|v| v.as_string().map(str::to_owned))),
            Err(bettertunes_device::Error::Refused(_)) => Ok(None),
            Err(e) => Err(e),
        }
    };
    let product = value("ProductType")?;
    let version = value("ProductVersion")?;
    let name = value("DeviceName")?;
    let mut s = match product {
        Some(p) => model_name(&p).map_or_else(|| p.clone(), |m| format!("{m} ({p})")),
        None => value("DeviceClass")?.unwrap_or_else(|| "iOS device".into()),
    };
    if let Some(v) = version {
        s += &format!(", iOS {v}");
    }
    if let Some(name) = name {
        s += &format!(", \"{name}\"");
    }
    if !paired {
        s += " (not paired: see `bt pair`)";
    }
    Ok(s)
}

fn pair(udid: Option<&str>, out: &mut impl Write) -> io::Result<ExitCode> {
    // A UDID or its start; without one, the device that isn't paired yet.
    let devices: Vec<_> = find_devices(|e| note!("bt: {e}"))
        .into_iter()
        .filter(|d| match udid {
            Some(u) => d
                .udid
                .to_ascii_lowercase()
                .starts_with(&u.to_ascii_lowercase()),
            None => d.session().is_err(),
        })
        .collect();
    let [d] = &devices[..] else {
        note!(
            "bt: {} matching devices; pass the UDID shown by `bt devices`",
            devices.len()
        );
        return Ok(ExitCode::FAILURE);
    };
    if d.session().is_ok() {
        writeln!(out, "{} is already paired.", d.udid)?;
        return Ok(ExitCode::SUCCESS);
    }
    match d.pair() {
        Ok(()) => {
            writeln!(out, "Paired {}.", d.udid)?;
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            note!("bt: pairing {} failed: {e}", d.udid);
            Ok(ExitCode::FAILURE)
        }
    }
}

fn list_devices(out: &mut impl Write) -> io::Result<ExitCode> {
    let mut found = false;
    // Without usbmuxd there can still be iPods mounted as disks.
    for d in find_devices(|e| note!("bt: {e}")) {
        found = true;
        match device_summary(&d) {
            Ok(summary) => writeln!(out, "{summary}")?,
            // Over Wi-Fi, lockdownd only answers inside a TLS session.
            Err(_) if d.is_wifi() => writeln!(
                out,
                "iOS device on Wi-Fi (not paired with this computer: connect it with USB once)"
            )?,
            Err(e) => writeln!(out, "iOS device (can't read details: {e})")?,
        }
        let link = match d.connection() {
            "Network" => "Wi-Fi",
            other => other,
        };
        writeln!(out, "    UDID {}, {link}", d.udid)?;
    }
    for ipod in ipod::find() {
        found = true;
        let model = ipod.model_number.as_deref().unwrap_or("unknown model");
        writeln!(
            out,
            "iPod ({model})\n    mounted at {}",
            ipod.mount_point.display()
        )?;
    }
    if !found {
        writeln!(out, "No devices found.")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn report(
    lib: &Library,
    path: &Path,
    command: Command,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    match command {
        Command::Info => {
            let local = lib.tracks.iter().filter(|t| t.location.is_some()).count();
            let playlists = lib.playlists.iter().filter(|p| !p.is_master).count();
            writeln!(out, "Library:   {}", path.display())?;
            let remote = lib.tracks.iter().filter(|t| t.remote_id.is_some()).count();
            if remote > 0 {
                let here = lib
                    .tracks
                    .iter()
                    .filter(|t| {
                        t.remote_id.is_some() && t.location.as_ref().is_some_and(|l| l.is_file())
                    })
                    .count();
                writeln!(
                    out,
                    "Tracks:    {} on the server ({here} downloaded here so far)",
                    lib.tracks.len()
                )?;
            } else {
                writeln!(
                    out,
                    "Tracks:    {} ({local} local files, {} streaming/cloud only)",
                    lib.tracks.len(),
                    lib.tracks.len() - local
                )?;
            }
            writeln!(out, "Playlists: {playlists}")?;
            let mut kinds = std::collections::BTreeMap::new();
            for t in &lib.tracks {
                let label = match t.video_kind {
                    Some(v) => v.label(),
                    None => t.media.label(),
                };
                *kinds.entry(label).or_insert(0usize) += 1;
            }
            if kinds.len() > 1 {
                let list: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}: {n}")).collect();
                writeln!(out, "Kinds:     {}", list.join(", "))?;
            }
        }
        Command::Tracks { local } => {
            for t in lib.tracks.iter().filter(|t| !local || t.location.is_some()) {
                print_track(out, t, local)?;
            }
        }
        Command::Playlists {
            name: None,
            sort,
            all,
        } => {
            let mut list: Vec<_> = lib
                .playlists
                .iter()
                .filter(|p| if all { !p.is_master } else { p.is_user() })
                .map(|p| (p, lib.duration_ms(p)))
                .collect();
            match sort {
                SortBy::Library => {}
                SortBy::Name => list.sort_by_key(|(p, _)| p.name.to_lowercase()),
                SortBy::Songs => list.sort_by_key(|(p, _)| p.track_ids.len()),
                SortBy::Length => list.sort_by_key(|&(_, ms)| ms),
            }
            for (p, ms) in list {
                let id = p
                    .persistent_id
                    .map_or_else(|| " ".repeat(16), |id| format!("{id:016X}"));
                let smart = if p.is_smart { "  [smart]" } else { "" };
                writeln!(
                    out,
                    "{id}  {:>5} songs  {:>9}  {}{smart}",
                    p.track_ids.len(),
                    length(ms),
                    p.name
                )?;
            }
        }
        Command::Playlists {
            name: Some(name), ..
        } => {
            let found = lib.find_playlists(&name);
            let [p] = found[..] else {
                if found.is_empty() {
                    note!("bt: no playlist matches {name:?}");
                } else {
                    note!(
                        "bt: {name:?} matches several playlists; use more of the name or the ID:"
                    );
                    for p in found {
                        let id = p
                            .persistent_id
                            .map_or_else(String::new, |id| format!("{id:016X}"));
                        note!("    {id}  {}", p.name);
                    }
                }
                return Ok(ExitCode::FAILURE);
            };
            for t in p.track_ids.iter().filter_map(|&id| lib.track(id)) {
                print_track(out, t, false)?;
            }
        }
        Command::Devices
        | Command::ServeUsb { .. }
        | Command::Serve { .. }
        | Command::Pair { .. }
        | Command::Sync(_)
        | Command::Device(_)
        | Command::Backup(_)
        | Command::Restore(_)
        | Command::Transfer(_)
        | Command::Photos(_)
        | Command::Memos(_)
        | Command::Contacts(_)
        | Command::Books(_)
        | Command::Calendars(_)
        | Command::Bookmarks(_)
        | Command::Apps(_)
        | Command::Store(_)
        | Command::Ipas(_)
        | Command::Videos(_)
        | Command::Ringtones(_)
        | Command::Jailbreak(_)
        | Command::Files(_)
        | Command::Watch { .. }
        | Command::Library { .. }
        | Command::Settings { .. }
        | Command::Pull { .. } => {
            unreachable!("handled separately")
        }
        Command::Clones { exclude, script } => {
            return report_clones(lib, &exclude, script.as_deref(), out)
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Subcommand)]
enum SettingsCommand {
    /// Faster copying (on by default): file reads and writes sent ahead of
    /// the device's replies, USB writes queued. Off, each chunk waits for
    /// its answer, as in earlier versions.
    FastTransfers {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Navidrome only: whether the server converts songs for devices set to
    /// AAC or MP3, so only the small files are downloaded (on by default).
    /// Off, the originals are downloaded and converted here.
    ServerConversion {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Whether each full backup is also made by Apple's own tool, the one
    /// Finder and iTunes run, into Finder's backups (on by default, where
    /// the computer has it: macOS). A safety net in case betterTunes' own
    /// backup has a fault.
    AppleBackup {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

fn settings(change: Option<SettingsCommand>, out: &mut impl Write) -> io::Result<ExitCode> {
    let mut s = Settings::load().map_err(io::Error::other)?;
    // On is the default: nothing kept for it.
    let kept = |state: String| (state != "on").then_some(false);
    if let Some(change) = change {
        match change {
            SettingsCommand::FastTransfers { state } => s.fast_transfers = kept(state),
            SettingsCommand::ServerConversion { state } => s.server_conversion = kept(state),
            SettingsCommand::AppleBackup { state } => s.apple_backup = kept(state),
        }
        s.save().map_err(io::Error::other)?;
    }
    let on = s.fast_transfers.unwrap_or(true);
    writeln!(
        out,
        "Fast transfers: {}",
        if on {
            "on"
        } else {
            "off (bt settings fast-transfers on)"
        }
    )?;
    if cfg!(target_os = "macos") {
        writeln!(
            out,
            "Apple's own backup with each full backup: {}",
            if s.apple_backup.unwrap_or(true) {
                "on"
            } else {
                "off (bt settings apple-backup on)"
            }
        )?;
    }
    if s.navidrome.is_some() {
        writeln!(
            out,
            "Songs converted by: {}",
            if s.server_conversion.unwrap_or(true) {
                "the Navidrome server"
            } else {
                "this computer (bt settings server-conversion on)"
            }
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn report_clones(
    lib: &Library,
    exclude: &[String],
    script: Option<&Path>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let pairs: Vec<_> = clones::find(lib)
        .into_iter()
        .filter(|p| !exclude.contains(&p.original.name) && !exclude.contains(&p.copy.name))
        .collect();
    if pairs.is_empty() {
        writeln!(out, "No playlist copies found.")?;
        return Ok(ExitCode::SUCCESS);
    }
    let name = |id: &u64| {
        lib.track(*id).map_or_else(
            || format!("{id:016X}"),
            |t| {
                let artist = t.artist.as_deref().unwrap_or("Unknown Artist");
                format!("{artist} - {}", t.title.as_deref().unwrap_or("(untitled)"))
            },
        )
    };
    for p in &pairs {
        writeln!(out, "{}  <-  {}", p.original.name, p.copy.name)?;
        writeln!(out, "    adds {} from the copy", p.added.len())?;
        for id in &p.added {
            writeln!(out, "      + {}", name(id))?;
        }
        if !p.missing.is_empty() {
            writeln!(out, "    keeps {} not in the copy", p.missing.len())?;
            for id in &p.missing {
                writeln!(out, "      = {}", name(id))?;
            }
        }
    }
    if let Some(path) = script {
        std::fs::write(path, clones::merge_script(&pairs))?;
        writeln!(
            out,
            "\nWrote merge script for {} pairs to {}",
            pairs.len(),
            path.display()
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// "h:mm:ss", or "m:ss" under an hour.
fn length(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn print_track(out: &mut impl Write, t: &Track, with_path: bool) -> io::Result<()> {
    let title = t.title.as_deref().unwrap_or("(untitled)");
    let artist = t.artist.as_deref().unwrap_or("Unknown Artist");
    let mut line = format!("{artist} - {title}");
    if let Some(album) = &t.album {
        line += &format!("  [{album}]");
    }
    if let Some(ms) = t.duration_ms {
        line += &format!("  {}:{:02}", ms / 60_000, ms / 1000 % 60);
    }
    if with_path {
        if let Some(path) = &t.location {
            line += &format!("\n    {}", path.display());
        }
    }
    writeln!(out, "{line}")
}
