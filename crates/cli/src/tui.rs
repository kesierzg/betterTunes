//! `bt` without a command: a full-screen view for choosing what goes on each
//! device, how it's converted, and whether it fits.

use bettertunes_engine::sync::{self as cli, Seen};
use bettertunes_core::profile::{self, Profile, Storage};
use bettertunes_engine::store;
use bettertunes_core::sync::{self, AlbumRef, Conversion, PlaylistRef, Remap, Skip};
use bettertunes_core::transcode::{self, Encoder};
use bettertunes_core::{Library, VideoKind};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, Paragraph, Row, Table, TableState, Tabs,
};
use ratatui::{DefaultTerminal, Frame};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread::Scope;
use std::time::Duration;

const TAB_NAMES: [&str; 5] = ["Playlists", "Artists", "Albums", "Genres", "Videos"];
/// The lists of the Music section (the rest of `TAB_NAMES` is Videos).
const MUSIC_LISTS: usize = 4;

/// What Tab moves between.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Music,
    Videos,
    Memos,
    Apps,
    Store,
    Info,
}

const SECTIONS: [(Section, &str); 6] = [
    (Section::Music, "Music"),
    (Section::Videos, "Videos"),
    (Section::Memos, "Podcasts & Voice Memos"),
    (Section::Apps, "Apps"),
    (Section::Store, "App Store"),
    (Section::Info, "Info"),
];

/// What's read from the device for a section, in the background.
enum Loaded<T> {
    No,
    Loading,
    Ready(T),
    Failed(String),
}

/// The current device's voice memos, apps and details.
struct Pane {
    memos: Loaded<Vec<bettertunes_engine::media::MemoRow>>,
    apps: Loaded<Vec<bettertunes_device::apps::App>>,
    info: Loaded<Vec<bettertunes_device::info::Section>>,
}

impl Pane {
    fn new() -> Pane {
        Pane {
            memos: Loaded::No,
            apps: Loaded::No,
            info: Loaded::No,
        }
    }
}

/// Conversion settings in the order `c` steps through them.
fn conversions() -> Vec<Conversion> {
    Conversion::all()
}

/// What a row stands for in the selection.
#[derive(Clone)]
enum Key {
    /// A video file or folder added to the device (not from the library).
    Video(PathBuf),
    Everything,
    /// Index into the library's playlists.
    Playlist(usize),
    Artist(String),
    Album(AlbumRef),
    Genre(String),
}

struct Item {
    name: String,
    /// "smart" for smart playlists, the artist for albums.
    detail: String,
    key: Key,
    tracks: Vec<u64>,
    /// Bytes on the device at the current conversion.
    size: u64,
}

struct Device {
    profile: Profile,
    connected: bool,
    checking_storage: bool,
    dirty: bool,
}

enum Msg {
    Storage(usize, Option<Storage>),
    Progress {
        done: usize,
        total: usize,
        failed: usize,
    },
    /// Progress of a sync.
    Status(String),
    /// Progress of the current stage of a sync or conversion.
    Bar(String, usize, usize),
    /// A device (by index) got a new name.
    Renamed(usize, String),
    /// What was read from a device (by index) for a section.
    Memos(usize, Result<Vec<bettertunes_engine::media::MemoRow>, String>),
    Apps(usize, Result<Vec<bettertunes_device::apps::App>, String>),
    Info(
        usize,
        Result<Vec<bettertunes_device::info::Section>, String>,
    ),
    Finished(String),
    /// Apps from the store: found by a search, or without one the
    /// account's own.
    Store(Option<String>, Result<Vec<store::App>, String>),
}

/// The App Store section.
struct StorePane {
    apps: Loaded<Vec<store::App>>,
    /// What was searched for; none shows the account's apps.
    searched: Option<String>,
    /// The search being typed in.
    typing: Option<String>,
    /// Leave the full screen to sign in.
    sign_in: bool,
}

/// Shows a download's progress.
struct StoreWatch(mpsc::Sender<Msg>);

impl store::Watch for StoreWatch {
    fn progress(&self, label: &str, done: u64, total: u64) {
        let mb = |b: u64| (b / 1_000_000) as usize;
        let _ = self.0.send(match total {
            0 => Msg::Status(format!("{label}: {} MB", mb(done))),
            _ => Msg::Bar(format!("{label} (MB)"), mb(done.min(total)), mb(total).max(1)),
        });
    }
    fn say(&self, text: &str) {
        let _ = self.0.send(Msg::Status(text.trim().into()));
    }
    // Enter on an app is what says to get it.
    fn may_add(&self, _: &str) -> bool {
        true
    }
}

struct App<'a> {
    lib: &'a Library,
    /// Where the library is, for the header.
    library: String,
    remap: &'a Remap,
    cancel: &'a AtomicBool,
    devices: Vec<Device>,
    current: usize,
    section: Section,
    /// The list shown in the Music section (index into `TAB_NAMES`).
    music_tab: usize,
    /// In Podcasts & Voice Memos: 0 voice memos, 1 podcasts.
    memo_tab: usize,
    pane: Pane,
    pane_table: TableState,
    store: StorePane,
    /// The IPA path being typed in, on the Apps section.
    installing: Option<String>,
    /// An app waiting for a second `x` to be removed.
    confirm_uninstall: Option<String>,
    tab: usize,
    items: [Vec<Item>; 5],
    /// Rows shown in the current tab, as indices into its items.
    visible: Vec<usize>,
    table: TableState,
    filter: String,
    searching: bool,
    /// Stage, done and total of a running sync or conversion.
    progress: Option<(String, usize, usize)>,
    /// The new name being typed for the current device.
    renaming: Option<String>,
    /// The video file or folder being typed in.
    adding_video: Option<String>,
    /// The device list being picked from (`d`), and the highlighted one.
    picking: Option<usize>,
    /// Size of each planned track at the current conversion.
    sizes: HashMap<u64, u64>,
    planned: HashSet<u64>,
    plan_size: u64,
    plan_songs: usize,
    plan_skipped: usize,
    message: String,
    busy: bool,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    quit: bool,
}

/// Runs the TUI until the user quits, saving changed profiles.
pub fn run(lib: &Library, library: &std::path::Path, remap: &Remap) -> io::Result<()> {
    eprintln!("Looking for devices...");
    let (tx, rx) = mpsc::channel();
    let devices = devices(cli::connected(), &tx);
    if devices.is_empty() {
        eprintln!("bt: no device connected or set up yet; connect one and run `bt` again");
        return Ok(());
    }
    let cancel = AtomicBool::new(false);
    let mut app = App::new(lib, remap, &cancel, devices, tx, rx);
    app.library = library.display().to_string();

    let mut terminal = ratatui::init();
    let result = std::thread::scope(|scope| {
        let result = app.event_loop(&mut terminal, scope);
        ratatui::restore();
        if app.busy {
            cancel.store(true, Ordering::Relaxed);
            eprintln!("Waiting for the conversions in progress to finish...");
        }
        result
    });
    app.save_all();
    result
}

/// Profiles for connected devices (storage read in the background) and for
/// the ones set up before.
fn devices(seen: Vec<Seen>, tx: &mpsc::Sender<Msg>) -> Vec<Device> {
    let saved = Profile::all().unwrap_or_default();
    let mut devices = Vec::new();
    for s in seen {
        let mut profile = saved
            .iter()
            .find(|p| p.id == s.id)
            .cloned()
            .unwrap_or_default();
        profile.id = s.id;
        profile.name = s.name;
        profile.model = s.model;
        let index = devices.len();
        let tx = tx.clone();
        let storage = s.storage;
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Storage(index, storage()));
        });
        devices.push(Device {
            profile,
            connected: true,
            checking_storage: true,
            dirty: true,
        });
    }
    for p in saved {
        if !devices.iter().any(|d| d.profile.id == p.id) {
            devices.push(Device {
                profile: p,
                connected: false,
                checking_storage: false,
                dirty: false,
            });
        }
    }
    devices
}

fn build_items(lib: &Library) -> [Vec<Item>; 5] {
    let item = |name: String, detail: String, key, tracks| Item {
        name,
        detail,
        key,
        tracks,
        size: 0,
    };
    let mut playlists = vec![item(
        "Entire library".into(),
        String::new(),
        Key::Everything,
        lib.tracks.iter().map(|t| t.persistent_id).collect(),
    )];
    for (i, p) in lib
        .playlists
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_user())
    {
        let detail = if p.is_smart { "smart" } else { "" };
        playlists.push(item(
            p.name.clone(),
            detail.into(),
            Key::Playlist(i),
            p.track_ids.clone(),
        ));
    }

    let sorted = |map: BTreeMap<(String, String, String), Vec<u64>>| map.into_iter();
    let mut artists = BTreeMap::new();
    let mut albums = BTreeMap::new();
    let mut genres = BTreeMap::new();
    for t in &lib.tracks {
        let id = t.persistent_id;
        let mut names: Vec<&String> = t.artist.iter().chain(&t.album_artist).collect();
        names.dedup();
        for a in names {
            artists
                .entry((a.to_lowercase(), a.clone(), String::new()))
                .or_insert_with(Vec::new)
                .push(id);
        }
        if let Some(album) = &t.album {
            let artist = t
                .album_artist
                .as_ref()
                .or(t.artist.as_ref())
                .cloned()
                .unwrap_or_default();
            albums
                .entry((
                    format!("{}\0{}", artist.to_lowercase(), album.to_lowercase()),
                    album.clone(),
                    artist,
                ))
                .or_insert_with(Vec::new)
                .push(id);
        }
        if let Some(g) = &t.genre {
            genres
                .entry((g.to_lowercase(), g.clone(), String::new()))
                .or_insert_with(Vec::new)
                .push(id);
        }
    }
    let artists = sorted(artists)
        .map(|((_, name, _), ids)| item(name.clone(), String::new(), Key::Artist(name), ids))
        .collect();
    let albums = sorted(albums)
        .map(|((_, album, artist), ids)| {
            let key = Key::Album(AlbumRef {
                album: album.clone(),
                artist: (!artist.is_empty()).then(|| artist.clone()),
            });
            item(album, artist, key, ids)
        })
        .collect();
    let genres = sorted(genres)
        .map(|((_, name, _), ids)| item(name.clone(), String::new(), Key::Genre(name), ids))
        .collect();
    // Videos depend on the device; see `refresh_videos`.
    [playlists, artists, albums, genres, Vec::new()]
}

impl<'a> App<'a> {
    fn new(
        lib: &'a Library,
        remap: &'a Remap,
        cancel: &'a AtomicBool,
        mut devices: Vec<Device>,
        tx: mpsc::Sender<Msg>,
        rx: mpsc::Receiver<Msg>,
    ) -> App<'a> {
        for d in &mut devices {
            d.profile.selection.relink(lib);
        }
        let mut app = App {
            lib,
            library: String::new(),
            remap,
            cancel,
            devices,
            current: 0,
            section: Section::Music,
            music_tab: 0,
            memo_tab: 0,
            pane: Pane::new(),
            pane_table: TableState::default().with_selected(0),
            store: StorePane { apps: Loaded::No, searched: None, typing: None, sign_in: false },
            installing: None,
            confirm_uninstall: None,
            tab: 0,
            items: build_items(lib),
            visible: Vec::new(),
            table: TableState::default().with_selected(0),
            filter: String::new(),
            searching: false,
            progress: None,
            renaming: None,
            adding_video: None,
            picking: None,
            sizes: HashMap::new(),
            planned: HashSet::new(),
            plan_size: 0,
            plan_songs: 0,
            plan_skipped: 0,
            message: String::new(),
            busy: false,
            tx,
            rx,
            quit: false,
        };
        app.conversion_changed();
        app.refilter();
        app
    }

    fn profile(&self) -> &Profile {
        &self.devices[self.current].profile
    }

    fn event_loop<'s>(
        &mut self,
        terminal: &mut DefaultTerminal,
        scope: &'s Scope<'s, 'a>,
    ) -> io::Result<()> {
        while !self.quit {
            terminal.draw(|f| self.draw(f))?;
            while let Ok(msg) = self.rx.try_recv() {
                self.handle(msg);
            }
            if event::poll(Duration::from_millis(150))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        self.key(key, scope);
                    }
                }
            }
            if std::mem::take(&mut self.store.sign_in) {
                ratatui::restore();
                println!("Signing in to the App Store (Enter on an empty line stops).");
                self.message = match store::login_asking(None) {
                    Ok(a) => format!("Signed in as {}.", a.name),
                    Err(e) => format!("Couldn't sign in: {e}"),
                };
                *terminal = ratatui::init();
                self.store.searched = None;
                self.load(true);
            }
        }
        Ok(())
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Storage(i, storage) => {
                let d = &mut self.devices[i];
                d.checking_storage = false;
                if storage.is_some() {
                    d.profile.storage = storage;
                    d.dirty = true;
                }
            }
            Msg::Progress {
                done,
                total,
                failed,
            } => {
                self.progress = Some(("Converting".into(), done, total));
                self.message = format!("Converting: {done} of {total} songs");
                if failed > 0 {
                    self.message += &format!(", {failed} failed");
                }
            }
            Msg::Status(text) => {
                self.message = text;
                self.progress = None;
            }
            Msg::Bar(label, done, total) => self.progress = Some((label, done, total)),
            Msg::Renamed(i, name) => {
                self.busy = false;
                self.devices[i].profile.name = name.clone();
                self.message = format!("Renamed to \"{name}\".");
            }
            Msg::Memos(i, r) if i == self.current => {
                self.pane.memos = match r {
                    Ok(v) => Loaded::Ready(v),
                    Err(e) => Loaded::Failed(e),
                }
            }
            Msg::Apps(i, r) if i == self.current => {
                self.pane.apps = match r {
                    Ok(v) => Loaded::Ready(v),
                    Err(e) => Loaded::Failed(e),
                }
            }
            Msg::Info(i, r) if i == self.current => {
                self.pane.info = match r {
                    Ok(v) => Loaded::Ready(v),
                    Err(e) => Loaded::Failed(e),
                }
            }
            Msg::Store(searched, r) => {
                if searched == self.store.searched {
                    self.store.apps = match r {
                        Ok(v) => Loaded::Ready(v),
                        Err(e) => Loaded::Failed(e),
                    };
                }
            }
            // For a device no longer shown.
            Msg::Memos(..) | Msg::Apps(..) | Msg::Info(..) => {}
            Msg::Finished(text) => {
                self.busy = false;
                self.progress = None;
                self.message = text;
                if self.section == Section::Apps {
                    self.load(true);
                }
            }
        }
    }

    fn key<'s>(&mut self, key: KeyEvent, scope: &'s Scope<'s, 'a>) {
        if let Some(at) = self.picking {
            let last = self.devices.len().saturating_sub(1);
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('d') => self.picking = None,
                KeyCode::Down | KeyCode::Char('j') => self.picking = Some((at + 1).min(last)),
                KeyCode::Up | KeyCode::Char('k') => self.picking = Some(at.saturating_sub(1)),
                KeyCode::Enter | KeyCode::Char(' ') => {
                    self.picking = None;
                    self.switch_device(at);
                }
                _ => {}
            }
            return;
        }
        if let Some(path) = &mut self.installing {
            match key.code {
                KeyCode::Esc => self.installing = None,
                KeyCode::Enter => {
                    let path = self.installing.take().unwrap_or_default();
                    self.start_install(&path);
                }
                KeyCode::Backspace => {
                    path.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => path.push(c),
                _ => {}
            }
            return;
        }
        if let Some(term) = &mut self.store.typing {
            match key.code {
                KeyCode::Esc => self.store.typing = None,
                KeyCode::Enter => {
                    let term = self.store.typing.take().unwrap_or_default().trim().to_owned();
                    self.store.searched = (!term.is_empty()).then_some(term);
                    self.pane_table.select(Some(0));
                    self.load(true);
                }
                KeyCode::Backspace => {
                    term.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => term.push(c),
                _ => {}
            }
            return;
        }
        if !matches!(self.section, Section::Music | Section::Videos)
            && self.renaming.is_none()
            && self.adding_video.is_none()
        {
            self.pane_key(key);
            return;
        }
        if let Some(path) = &mut self.adding_video {
            match key.code {
                KeyCode::Esc => self.adding_video = None,
                KeyCode::Enter => {
                    let path = self.adding_video.take().unwrap_or_default();
                    self.add_video(&path);
                }
                KeyCode::Backspace => {
                    path.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => path.push(c),
                _ => {}
            }
            return;
        }
        if let Some(name) = &mut self.renaming {
            match key.code {
                KeyCode::Esc => self.renaming = None,
                KeyCode::Enter => {
                    let name = self.renaming.take().unwrap_or_default();
                    self.start_rename(name, scope);
                }
                KeyCode::Backspace => {
                    name.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => name.push(c),
                _ => {}
            }
            return;
        }
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.filter.clear();
                    self.refilter();
                }
                KeyCode::Enter | KeyCode::Down | KeyCode::Up => self.searching = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.refilter();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.push(c);
                    self.refilter();
                }
                _ => {}
            }
            return;
        }
        let rows = self.visible.len();
        let at = self.table.selected().unwrap_or(0);
        let move_to =
            |table: &mut TableState, i: usize| table.select(Some(i.min(rows.saturating_sub(1))));
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Esc => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') => move_to(&mut self.table, at + 1),
            KeyCode::Up | KeyCode::Char('k') => move_to(&mut self.table, at.saturating_sub(1)),
            KeyCode::PageDown => move_to(&mut self.table, at + 15),
            KeyCode::PageUp => move_to(&mut self.table, at.saturating_sub(15)),
            KeyCode::Home | KeyCode::Char('g') => move_to(&mut self.table, 0),
            KeyCode::End | KeyCode::Char('G') => move_to(&mut self.table, rows),
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Enter | KeyCode::Char('S') => self.start_sync(scope),
            KeyCode::Tab => self.switch_section(1),
            KeyCode::BackTab => self.switch_section(SECTIONS.len() - 1),
            KeyCode::Right | KeyCode::Char('l') if self.section == Section::Music => {
                self.switch_tab(1)
            }
            KeyCode::Left | KeyCode::Char('h') if self.section == Section::Music => {
                self.switch_tab(MUSIC_LISTS - 1)
            }
            KeyCode::Char('/') => {
                self.searching = true;
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Char('c') => self.step_conversion(1),
            KeyCode::Char('C') => self.step_conversion(conversions().len() - 1),
            KeyCode::Char('d') => self.pick_device(),
            KeyCode::Char('r') => {
                let d = &mut self.devices[self.current];
                d.profile.remove_others = !d.profile.remove_others;
                d.dirty = true;
                self.message = cli::describe_others(&d.profile).into();
            }
            KeyCode::Char('s') => {
                self.save_all();
                self.message = "Saved.".into();
            }
            KeyCode::Char('p') => self.start_conversion(scope),
            KeyCode::Char('P') => self.start_pull(scope),
            KeyCode::Char('v') => self.adding_video = Some("~/".into()),
            KeyCode::Char('t') if self.tab == 4 => self.cycle_video_kind(),
            KeyCode::Char('n') => {
                if self.devices[self.current].connected {
                    self.renaming = Some(self.profile().name.clone());
                } else {
                    self.message = format!("{} isn't connected.", self.profile().name);
                }
            }
            _ => {}
        }
    }

    /// Moves between the Music section's lists.
    fn switch_tab(&mut self, by: usize) {
        self.music_tab = (self.music_tab + by) % MUSIC_LISTS;
        self.tab = self.music_tab;
        self.filter.clear();
        self.table.select(Some(0));
        self.refilter();
    }

    fn switch_section(&mut self, by: usize) {
        let at = SECTIONS
            .iter()
            .position(|(s, _)| *s == self.section)
            .unwrap_or(0);
        self.section = SECTIONS[(at + by) % SECTIONS.len()].0;
        self.confirm_uninstall = None;
        self.pane_table.select(Some(0));
        match self.section {
            Section::Music => self.tab = self.music_tab,
            Section::Videos => self.tab = MUSIC_LISTS,
            _ => self.load(false),
        }
        if matches!(self.section, Section::Music | Section::Videos) {
            self.filter.clear();
            self.table.select(Some(0));
            self.refilter();
        }
    }

    /// Reads what the current section shows from the device, in the
    /// background, unless it's there already (or `again`).
    fn load(&mut self, again: bool) {
        let index = self.current;
        if self.section == Section::Store {
            if again || matches!(self.store.apps, Loaded::No) {
                self.store.apps = Loaded::Loading;
                let (searched, tx) = (self.store.searched.clone(), self.tx.clone());
                std::thread::spawn(move || {
                    let r = match &searched {
                        Some(term) => store::search(term, None, 50),
                        None => store::purchases(),
                    };
                    let _ = tx.send(Msg::Store(searched, r));
                });
            }
            return;
        }
        if !self.devices[index].connected {
            return;
        }
        let id = self.profile().id.clone();
        let tx = self.tx.clone();
        let device =
            move || bettertunes_engine::push::find(&id).ok_or_else(|| "the device isn't connected".to_string());
        match self.section {
            Section::Memos if again || matches!(self.pane.memos, Loaded::No) => {
                self.pane.memos = Loaded::Loading;
                std::thread::spawn(move || {
                    let r = device().and_then(|d| bettertunes_engine::media::list_memos(&d));
                    let _ = tx.send(Msg::Memos(index, r));
                });
            }
            Section::Apps if again || matches!(self.pane.apps, Loaded::No) => {
                self.pane.apps = Loaded::Loading;
                std::thread::spawn(move || {
                    let r = device().and_then(|d| {
                        bettertunes_device::apps::Installer::connect(&d)
                            .and_then(|mut i| i.list(false))
                            .map_err(|e| e.to_string())
                    });
                    let _ = tx.send(Msg::Apps(index, r));
                });
            }
            Section::Info if again || matches!(self.pane.info, Loaded::No) => {
                self.pane.info = Loaded::Loading;
                std::thread::spawn(move || {
                    let r = device().and_then(|d| bettertunes_engine::deviceinfo::sections(&d, false));
                    let _ = tx.send(Msg::Info(index, r));
                });
            }
            _ => {}
        }
    }

    /// Rows in the current device section's table.
    fn pane_rows(&self) -> usize {
        if self.section == Section::Store {
            return match &self.store.apps {
                Loaded::Ready(a) => a.len(),
                _ => 0,
            };
        }
        match (self.section, &self.pane.memos, &self.pane.apps) {
            (Section::Memos, Loaded::Ready(m), _) if self.memo_tab == 0 => m.len(),
            (Section::Apps, _, Loaded::Ready(a)) => a.len(),
            (Section::Info, _, _) => match &self.pane.info {
                Loaded::Ready(sections) => sections.iter().map(|s| s.rows.len() + 1).sum(),
                _ => 0,
            },
            _ => 0,
        }
    }

    /// The folder the full-screen view saves into for the current device:
    /// ~/Documents/betterTunes/<device>/<what>.
    fn save_dir(&self, what: &str) -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let name = self.profile().name.replace(['/', ':'], "-");
        home.join("Documents")
            .join("betterTunes")
            .join(name)
            .join(what)
    }

    fn selected_app(&self) -> Option<&bettertunes_device::apps::App> {
        match &self.pane.apps {
            Loaded::Ready(apps) => apps.get(self.pane_table.selected()?),
            _ => None,
        }
    }

    /// Downloads the highlighted store app: the newest version the current
    /// device runs, installed on it too, or just the newest.
    fn get_store_app(&mut self, install: bool) {
        let at = self.pane_table.selected().unwrap_or(0);
        let Loaded::Ready(apps) = &self.store.apps else { return };
        let Some(app) = apps.get(at).cloned() else { return };
        if self.busy {
            self.message = "Wait for the current job to finish.".into();
            return;
        }
        if install && !self.devices[self.current].connected {
            self.message = format!("{} isn't connected (s only downloads the app).", self.profile().name);
            return;
        }
        self.busy = true;
        self.message = format!("Getting {}...", app.name);
        let (id, tx) = (self.profile().id.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let number = app.id.to_string();
            let watch = StoreWatch(tx.clone());
            let r = store::folder().and_then(|dir| {
                if !install {
                    let ipa = store::download(&number, None, &dir, &watch)?;
                    return Ok(format!("Saved {} {} in {}.", ipa.name, ipa.version, dir.display()));
                }
                let device = bettertunes_engine::push::find(&id).ok_or("the device isn't connected")?;
                let target = store::Target::of(&device)?;
                let ipa = store::download_for(&number, &target, &dir, &watch)?;
                let _ = tx.send(Msg::Status(format!("Installing {} {}...", ipa.name, ipa.version)));
                bettertunes_engine::apps::install_one(&device, &ipa.path, &mut std::io::sink())?;
                Ok(format!("Installed {} {}. It opens where this Apple ID is signed in.", ipa.name, ipa.version))
            });
            let _ = tx.send(Msg::Finished(r.unwrap_or_else(|e| format!("{}: {e}", app.name))));
        });
    }

    fn pane_key(&mut self, key: KeyEvent) {
        let rows = self.pane_rows();
        let at = self.pane_table.selected().unwrap_or(0);
        let mut move_to = |i: usize| self.pane_table.select(Some(i.min(rows.saturating_sub(1))));
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Tab => self.switch_section(1),
            KeyCode::BackTab => self.switch_section(SECTIONS.len() - 1),
            KeyCode::Down | KeyCode::Char('j') => move_to(at + 1),
            KeyCode::Up | KeyCode::Char('k') => move_to(at.saturating_sub(1)),
            KeyCode::PageDown => move_to(at + 15),
            KeyCode::PageUp => move_to(at.saturating_sub(15)),
            KeyCode::Home | KeyCode::Char('g') => move_to(0),
            KeyCode::End | KeyCode::Char('G') => move_to(rows),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h') | KeyCode::Char('l')
                if self.section == Section::Memos =>
            {
                self.memo_tab = 1 - self.memo_tab;
                self.pane_table.select(Some(0));
            }
            KeyCode::Char('d') => self.pick_device(),
            KeyCode::Char('R') => self.load(true),
            KeyCode::Char('e') if self.section == Section::Memos && self.memo_tab == 0 => {
                self.start_device_job(
                    "Copying the voice memos",
                    |d, dir| {
                        bettertunes_engine::media::export_all_memos(d, dir).map(|(copied, skipped)| {
                            format!(
                                "Copied {copied} voice memos to {} ({skipped} were there already).",
                                dir.display()
                            )
                        })
                    },
                    self.save_dir("Voice Memos"),
                );
            }
            KeyCode::Char('b') if self.section == Section::Apps => {
                if let Some(app) = self.selected_app().cloned() {
                    let dir = self.save_dir("Apps");
                    self.start_device_job(
                        &format!("Backing up {}", app.name),
                        move |d, dir| {
                            let mut log = Vec::new();
                            let r = bettertunes_engine::apps::backup(
                                d,
                                dir,
                                std::slice::from_ref(&app.id),
                                true,
                                true,
                                &mut log,
                            );
                            let text = String::from_utf8_lossy(&log);
                            let saved: Vec<&str> = text
                                .lines()
                                .filter(|l| {
                                    l.trim_start().starts_with("App")
                                        || l.trim_start().starts_with("Data")
                                })
                                .map(str::trim)
                                .collect();
                            match r {
                                Ok(()) => Ok(format!(
                                    "Backed up {} to {}: {}",
                                    app.name,
                                    dir.display(),
                                    saved.join("; ")
                                )),
                                Err(_) => Err(format!("{}: {}", app.name, saved.join("; "))),
                            }
                        },
                        dir,
                    );
                }
            }
            KeyCode::Char('/') if self.section == Section::Store => {
                self.store.typing = Some(String::new());
            }
            KeyCode::Char('p') if self.section == Section::Store => {
                self.store.searched = None;
                self.pane_table.select(Some(0));
                self.load(true);
            }
            KeyCode::Char('L') if self.section == Section::Store => {
                if self.busy {
                    self.message = "Wait for the current job to finish.".into();
                } else {
                    self.store.sign_in = true;
                }
            }
            KeyCode::Enter if self.section == Section::Store => self.get_store_app(true),
            KeyCode::Char('s') if self.section == Section::Store => self.get_store_app(false),
            KeyCode::Char('i') if self.section == Section::Apps => {
                self.installing = Some("~/".into());
            }
            KeyCode::Char('x') if self.section == Section::Apps => {
                let Some(app) = self.selected_app().cloned() else {
                    return;
                };
                if self.confirm_uninstall.as_deref() != Some(&app.id) {
                    self.message = format!(
                        "Press x again to remove {} and its data from the device.",
                        app.name
                    );
                    self.confirm_uninstall = Some(app.id);
                    return;
                }
                self.confirm_uninstall = None;
                let id = app.id.clone();
                self.start_device_job(
                    &format!("Removing {}", app.name),
                    move |d, _| {
                        bettertunes_device::apps::Installer::connect(d)
                            .and_then(|mut i| i.uninstall(&id, |_, _| {}))
                            .map(|()| format!("Removed {}.", app.name))
                            .map_err(|e| e.to_string())
                    },
                    PathBuf::new(),
                );
            }
            KeyCode::Char('n') if self.devices[self.current].connected => {
                self.renaming = Some(self.profile().name.clone());
            }
            _ => {}
        }
    }

    /// Runs `job` on the current device in the background; its message is
    /// shown when done, and the section reloaded.
    fn start_device_job(
        &mut self,
        what: &str,
        job: impl FnOnce(&bettertunes_device::Device, &std::path::Path) -> Result<String, String>
            + Send
            + 'static,
        dir: PathBuf,
    ) {
        if self.busy {
            self.message = "Wait for the current job to finish.".into();
            return;
        }
        if !self.devices[self.current].connected {
            self.message = format!("{} isn't connected.", self.profile().name);
            return;
        }
        self.busy = true;
        self.message = format!("{what}...");
        let id = self.profile().id.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = bettertunes_engine::push::find(&id)
                .ok_or_else(|| "the device isn't connected".to_string())
                .and_then(|d| job(&d, &dir));
            let _ = tx.send(Msg::Finished(match r {
                Ok(m) => m,
                Err(e) => format!("Failed: {e}"),
            }));
        });
    }

    /// Installs a typed-in IPA on the current device.
    fn start_install(&mut self, typed: &str) {
        let path = match typed.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest),
            None => PathBuf::from(typed),
        };
        if !path.is_file() {
            self.message = format!("{} isn't a file.", path.display());
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.start_device_job(
            &format!("Installing {name}"),
            move |d, _| {
                let mut log = Vec::new();
                bettertunes_engine::apps::install_one(d, &path, &mut log).map(|()| format!("Installed {name}."))
            },
            PathBuf::new(),
        );
    }

    /// Opens the list of devices to choose from.
    fn pick_device(&mut self) {
        if self.devices.len() < 2 {
            self.message = "Only one device is set up.".into();
            return;
        }
        if self.busy {
            self.message = "Wait for the conversion to finish first.".into();
            return;
        }
        self.picking = Some(self.current);
    }

    fn switch_device(&mut self, to: usize) {
        if to == self.current || to >= self.devices.len() {
            return;
        }
        self.save_all();
        self.current = to;
        self.pane = Pane::new();
        self.pane_table.select(Some(0));
        self.conversion_changed();
        self.load(false);
        self.message = format!("Now choosing for {}.", self.profile().name);
    }

    fn step_conversion(&mut self, by: usize) {
        let all = conversions();
        let now = all
            .iter()
            .position(|c| *c == self.profile().conversion)
            .unwrap_or(0);
        let d = &mut self.devices[self.current];
        d.profile.conversion = all[(now + by) % all.len()];
        d.dirty = true;
        self.conversion_changed();
    }

    /// The Videos tab: the current device's added video files and folders.
    fn refresh_videos(&mut self) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let rows = self
            .profile()
            .selection
            .videos
            .iter()
            .map(|p| {
                let shown = match home.as_ref().and_then(|h| p.strip_prefix(h).ok()) {
                    Some(rest) => format!("~/{}", rest.display()),
                    None => p.display().to_string(),
                };
                let tracks = self
                    .lib
                    .tracks
                    .iter()
                    .filter(|t| t.location.as_ref().is_some_and(|l| l.starts_with(p)))
                    .map(|t| t.persistent_id)
                    .collect();
                let kind = self
                    .profile()
                    .selection
                    .video_kinds
                    .get(p)
                    .map_or(String::new(), |k| {
                        format!(", as {}", k.label().to_lowercase())
                    });
                Item {
                    name: shown,
                    detail: format!("{}{kind}", if p.is_dir() { "folder" } else { "file" }),
                    key: Key::Video(p.clone()),
                    tracks,
                    size: 0,
                }
            })
            .collect();
        self.items[4] = rows;
        self.refilter();
    }

    /// Adds a typed-in video file or folder to the current device.
    fn add_video(&mut self, typed: &str) {
        let typed = typed.trim();
        if typed.is_empty() || typed == "~/" {
            return;
        }
        let expanded = match (typed.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
            _ => PathBuf::from(typed),
        };
        let Ok(path) = std::path::absolute(&expanded) else {
            return;
        };
        if !path.is_dir() && !bettertunes_core::videos::is_video(&path) {
            self.message = format!("{} isn't a folder or a video file.", path.display());
            return;
        }
        let d = &mut self.devices[self.current];
        if !d.profile.selection.videos.contains(&path) {
            d.profile.selection.videos.push(path.clone());
            d.dirty = true;
        }
        self.save_all();
        self.conversion_changed();
        let known = self.items[4]
            .iter()
            .find(|i| matches!(&i.key, Key::Video(p) if *p == path))
            .is_some_and(|i| !i.tracks.is_empty());
        self.message = if known {
            format!("Added {}.", path.display())
        } else {
            format!(
                "Added {}: its videos go on the device with the next sync (they show here after restarting bt).",
                path.display()
            )
        };
    }

    /// Recomputes every size after the conversion (or device) changed.
    fn conversion_changed(&mut self) {
        self.refresh_videos();
        let conversion = self.profile().conversion;
        self.sizes = self
            .lib
            .tracks
            .iter()
            .filter_map(|t| Some((t.persistent_id, sync::track_outcome(t, conversion).ok()?.1)))
            .collect();
        for items in &mut self.items {
            for item in items {
                item.size = item.tracks.iter().filter_map(|id| self.sizes.get(id)).sum();
            }
        }
        self.replan();
    }

    fn replan(&mut self) {
        let p = &self.devices[self.current].profile;
        let plan = sync::plan(self.lib, &p.selection, p.conversion, self.remap, false);
        self.planned = plan.items.iter().map(|i| i.track.persistent_id).collect();
        self.plan_size = plan.total_size();
        self.plan_songs = plan.items.len();
        self.plan_skipped = plan.skipped.len();
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.visible = self.items[self.tab]
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                needle.is_empty()
                    || it.name.to_lowercase().contains(&needle)
                    || it.detail.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();
        let at = self.table.selected().unwrap_or(0);
        self.table
            .select(Some(at.min(self.visible.len().saturating_sub(1))));
    }

    fn is_selected(&self, key: &Key) -> bool {
        let sel = &self.profile().selection;
        match key {
            Key::Everything => sel.everything,
            Key::Playlist(i) => sel
                .playlists
                .iter()
                .any(|r| r.matches(&self.lib.playlists[*i])),
            Key::Artist(a) => sel.artists.contains(a),
            Key::Album(a) => sel.albums.contains(a),
            Key::Genre(g) => sel.genres.contains(g),
            Key::Video(_) => true,
        }
    }

    /// On the Videos tab: what the chosen file or folder's videos are, in
    /// turn worked out from their names and tags, then each kind.
    fn cycle_video_kind(&mut self) {
        let Some(&index) = self.table.selected().and_then(|i| self.visible.get(i)) else {
            return;
        };
        let Key::Video(path) = self.items[self.tab][index].key.clone() else {
            return;
        };
        let d = &mut self.devices[self.current];
        let kinds = &mut d.profile.selection.video_kinds;
        let next = match kinds.get(&path) {
            None => Some(VideoKind::ALL[0]),
            Some(k) => VideoKind::ALL
                .iter()
                .position(|x| x == k)
                .and_then(|i| VideoKind::ALL.get(i + 1))
                .copied(),
        };
        match next {
            Some(k) => {
                kinds.insert(path.clone(), k);
            }
            None => {
                kinds.remove(&path);
            }
        }
        d.dirty = true;
        self.message = format!(
            "{}: {} (applies from the next sync).",
            path.display(),
            next.map_or("kind worked out from names and tags", |k| k.label())
        );
        self.refresh_videos();
    }

    fn toggle(&mut self) {
        let Some(&index) = self.table.selected().and_then(|i| self.visible.get(i)) else {
            return;
        };
        let key = self.items[self.tab][index].key.clone();
        let on = !self.is_selected(&key);
        let lib = self.lib;
        let d = &mut self.devices[self.current];
        let sel = &mut d.profile.selection;
        fn set<T: PartialEq>(list: &mut Vec<T>, item: T, on: bool) {
            list.retain(|x| *x != item);
            if on {
                list.push(item);
            }
        }
        match key {
            Key::Everything => sel.everything = on,
            Key::Playlist(i) => {
                let p = &lib.playlists[i];
                sel.playlists.retain(|r| !r.matches(p));
                if on {
                    sel.playlists.push(PlaylistRef::new(p));
                }
            }
            Key::Artist(a) => set(&mut sel.artists, a, on),
            Key::Album(a) => set(&mut sel.albums, a, on),
            Key::Genre(g) => set(&mut sel.genres, g, on),
            // Rows here are what's added; space takes one off.
            Key::Video(p) => {
                sel.videos.retain(|x| *x != p);
                sel.video_kinds.remove(&p);
                self.message = format!("Removed {}.", p.display());
                d.dirty = true;
                self.conversion_changed();
                return;
            }
        }
        d.dirty = true;
        self.replan();
    }

    fn start_conversion<'s>(&mut self, scope: &'s Scope<'s, 'a>) {
        if self.busy {
            self.message = "Wait for the current conversion or sync to finish.".into();
            return;
        }
        let p = self.profile().clone();
        if p.selection.is_empty() {
            self.message = "Choose something to sync first.".into();
            return;
        }
        self.busy = true;
        self.message = "Checking song files...".into();
        let (lib, remap, cancel, tx) = (self.lib, self.remap, self.cancel, self.tx.clone());
        scope.spawn(move || {
            let text = convert(lib, remap, &p, cancel, &tx);
            let _ = tx.send(Msg::Finished(text));
        });
    }

    fn start_sync<'s>(&mut self, scope: &'s Scope<'s, 'a>) {
        if self.busy {
            self.message = "Wait for the current conversion or sync to finish.".into();
            return;
        }
        let d = &self.devices[self.current];
        if !d.connected {
            self.message = format!("{} isn't connected.", d.profile.name);
            return;
        }
        if d.profile.selection.is_empty() {
            self.message = "Choose something to sync first.".into();
            return;
        }
        self.save_all();
        let p = self.profile().clone();
        self.busy = true;
        self.message = format!("Syncing {}...", p.name);
        let (lib, remap, tx) = (self.lib, self.remap, self.tx.clone());
        scope.spawn(move || {
            let status = Mutex::new(tx.clone());
            let progress = |e: bettertunes_engine::push::Event| {
                let tx = status.lock().unwrap();
                let _ = match e {
                    bettertunes_engine::push::Event::Step(s) => tx.send(Msg::Status(format!("{s}..."))),
                    bettertunes_engine::push::Event::Converting { done, total } => {
                        tx.send(Msg::Bar("Converting".into(), done, total))
                    }
                    bettertunes_engine::push::Event::PreparingArt { done, total } => {
                        tx.send(Msg::Bar("Preparing cover art".into(), done, total))
                    }
                    bettertunes_engine::push::Event::PreparingVideo { done, total } => {
                        tx.send(Msg::Bar("Preparing videos".into(), done, total))
                    }
                    bettertunes_engine::push::Event::Downloading { done, total } => {
                        tx.send(Msg::Bar("Downloading from the server".into(), done, total))
                    }
                    bettertunes_engine::push::Event::Copying { done, total, track } => tx.send(Msg::Bar(
                        format!("Copying {}", cli::track_name(track)),
                        done + 1,
                        total,
                    )),
                };
            };
            let text = match bettertunes_engine::push::sync(lib, &p, remap, &progress) {
                Ok(r) => {
                    let mut text = format!(
                        "Synced: {} songs, {} playlists (copied {}, kept {}, removed {}).",
                        r.songs, r.playlists, r.copied, r.kept, r.removed
                    );
                    if !r.failed.is_empty() {
                        text += &format!(
                            " {} couldn't be synced (see `bt sync run`).",
                            r.failed.len()
                        );
                    }
                    for w in &r.warnings {
                        text += &format!(" Note: {w}.");
                    }
                    text
                }
                Err(e) => format!("Sync failed: {e}"),
            };
            let _ = tx.send(Msg::Finished(text));
        });
    }

    /// Brings the device's changes back into iTunes (or saves the script).
    fn start_pull<'s>(&mut self, scope: &'s Scope<'s, 'a>) {
        if self.busy {
            self.message = "Wait for the current conversion or sync to finish.".into();
            return;
        }
        let d = &self.devices[self.current];
        if !d.connected {
            self.message = format!("{} isn't connected.", d.profile.name);
            return;
        }
        let p = self.profile().clone();
        self.busy = true;
        self.message = format!("Reading changes from {}...", p.name);
        let (lib, tx) = (self.lib, self.tx.clone());
        scope.spawn(move || {
            let text = (|| {
                let pulled = bettertunes_engine::pull::gather_any(&p, lib)?;
                if pulled.changes.is_empty() {
                    return Ok(format!("Nothing to bring back from {}.", p.name));
                }
                let c = &pulled.changes;
                let summary = format!(
                    "{} playlists to add to, {} new, {} copies to remove, {} songs' play counts. ",
                    c.additions.len(),
                    c.new_playlists.len(),
                    c.copies.len(),
                    c.stats.len()
                );
                bettertunes_engine::pull::apply(c, &p, None).map(|m| summary + &m.replace('\n', " "))
            })()
            .unwrap_or_else(|e: String| format!("Pull failed: {e}"));
            let _ = tx.send(Msg::Finished(text));
        });
    }

    fn start_rename<'s>(&mut self, name: String, scope: &'s Scope<'s, 'a>) {
        let name = name.trim().to_owned();
        if name.is_empty() || name == self.profile().name {
            return;
        }
        if self.busy {
            self.message = "Wait for the current conversion or sync to finish.".into();
            return;
        }
        let (index, id, tx) = (self.current, self.profile().id.clone(), self.tx.clone());
        self.busy = true;
        self.message = format!("Renaming to \"{name}\"...");
        scope.spawn(move || {
            let result = bettertunes_engine::push::find(&id)
                .ok_or_else(|| "the device isn't connected over USB".to_owned())
                .and_then(|d| bettertunes_engine::device::rename(&d, &name));
            let _ = tx.send(match result {
                Ok(()) => Msg::Renamed(index, name),
                Err(e) => Msg::Finished(format!("Couldn't rename: {e}")),
            });
        });
    }

    fn save_all(&mut self) {
        for d in &mut self.devices {
            if d.dirty {
                match d.profile.save() {
                    Ok(()) => d.dirty = false,
                    Err(e) => self.message = format!("Couldn't save {}: {e}", d.profile.name),
                }
            }
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let [header, tabs, list, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(4),
        ])
        .areas(f.area());
        self.draw_header(f, header);
        let titles = SECTIONS.iter().map(|(section, name)| match section {
            Section::Videos => format!(" {name} ({}) ", self.items[MUSIC_LISTS].len()),
            Section::Apps => match &self.pane.apps {
                Loaded::Ready(a) => format!(" {name} ({}) ", a.len()),
                _ => format!(" {name} "),
            },
            _ => format!(" {name} "),
        });
        let selected = SECTIONS
            .iter()
            .position(|(s, _)| *s == self.section)
            .unwrap_or(0);
        f.render_widget(
            Tabs::new(titles)
                .select(selected)
                .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan))
                .divider(""),
            tabs,
        );
        match self.section {
            Section::Music | Section::Videos => self.draw_list(f, list),
            _ => self.draw_pane(f, list),
        }
        self.draw_footer(f, footer);
        if let Some(at) = self.picking {
            self.draw_picker(f, at);
        }
    }

    /// The device list `d` opens, over the middle of the screen.
    fn draw_picker(&self, f: &mut Frame, at: usize) {
        let area = f.area();
        let width = area.width.min(64);
        let height = (self.devices.len() as u16 + 2).min(area.height);
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        let rows = self.devices.iter().enumerate().map(|(i, d)| {
            let state = if d.connected {
                "connected"
            } else {
                "not connected"
            };
            let mark = if i == self.current { "•" } else { " " };
            let row = Row::new(vec![
                Cell::from(format!("{mark} {}", d.profile.name)),
                Cell::from(d.profile.model.clone()),
                Cell::from(state),
            ]);
            if i == at {
                row.style(Style::new().fg(Color::Black).bg(Color::Cyan))
            } else if d.connected {
                row
            } else {
                row.style(Style::new().fg(Color::DarkGray))
            }
        });
        let table = Table::new(
            rows,
            [
                Constraint::Fill(3),
                Constraint::Fill(2),
                Constraint::Length(13),
            ],
        )
        .block(Block::default().borders(Borders::ALL).title(" Device "));
        f.render_widget(Clear, rect);
        f.render_widget(table, rect);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let d = &self.devices[self.current];
        let p = &d.profile;
        let mut first = vec![
            Span::styled(
                " betterTunes ",
                Style::new().fg(Color::Black).bg(Color::Cyan),
            ),
            Span::raw("  "),
            Span::styled(p.name.clone(), Style::new().add_modifier(Modifier::BOLD)),
            Span::raw(format!("  {}", p.model)),
        ];
        if self.devices.len() > 1 {
            first.push(Span::styled(
                format!(
                    "   (device {} of {}, d to switch)",
                    self.current + 1,
                    self.devices.len()
                ),
                Style::new().fg(Color::DarkGray),
            ));
        }
        let second = if d.checking_storage {
            "Checking how much room it has...".to_owned()
        } else {
            let state = if d.connected {
                "connected"
            } else {
                "not connected"
            };
            match p.storage {
                Some(s) => format!(
                    "{state}, {} total, {} room for music",
                    cli::size(s.total),
                    cli::size(p.room_for_music().unwrap_or(0))
                ),
                None => format!("{state}, storage unknown"),
            }
        };
        let dim = Style::new().fg(Color::DarkGray);
        let text = vec![
            Line::from(first),
            Line::styled(format!(" {second}"), dim),
            Line::styled(format!(" Library: {}", self.library), dim),
        ];
        f.render_widget(Paragraph::new(text), area);
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let items = &self.items[self.tab];
        let rows: Vec<Row> = self
            .visible
            .iter()
            .map(|&i| {
                let it = &items[i];
                let mark = if self.is_selected(&it.key) {
                    Span::styled(
                        "[x]",
                        Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                    )
                } else if it.tracks.iter().any(|id| self.planned.contains(id)) {
                    Span::styled("[~]", Style::new().fg(Color::Yellow))
                } else {
                    Span::raw("[ ]")
                };
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from(it.name.clone()),
                    Cell::from(Span::styled(
                        it.detail.clone(),
                        Style::new().fg(Color::DarkGray),
                    )),
                    Cell::from(Line::from(it.tracks.len().to_string()).right_aligned()),
                    Cell::from(Line::from(cli::size(it.size)).right_aligned()),
                ])
            })
            .collect();
        let detail_width = if self.tab == 2 { 24 } else { 6 };
        let title = if self.searching || !self.filter.is_empty() {
            let cursor = if self.searching { "_" } else { "" };
            format!(
                " Search: {}{cursor}  ({} found) ",
                self.filter,
                self.visible.len()
            )
        } else if self.section == Section::Music {
            // The Music lists, the current one marked.
            TAB_NAMES[..MUSIC_LISTS]
                .iter()
                .enumerate()
                .zip(&self.items)
                .map(|((i, name), items)| {
                    if i == self.tab {
                        format!("[{name} ({})]", items.len())
                    } else {
                        format!(" {name} ({}) ", items.len())
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            format!(" {} ", TAB_NAMES[self.tab])
        };
        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Fill(1),
                Constraint::Length(detail_width),
                Constraint::Length(6),
                Constraint::Length(9),
            ],
        )
        .header(
            Row::new([
                Cell::from(""),
                Cell::from("Name"),
                Cell::from(""),
                Cell::from(Line::from("Songs").right_aligned()),
                Cell::from(Line::from("Size").right_aligned()),
            ])
            .style(Style::new().fg(Color::DarkGray)),
        )
        .block(
            Block::new()
                .borders(Borders::TOP | Borders::BOTTOM)
                .title(title),
        )
        .row_highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .column_spacing(1);
        f.render_stateful_widget(table, area, &mut self.table);
    }

    /// Voice memos, apps or the device's details.
    fn draw_pane(&mut self, f: &mut Frame, area: Rect) {
        let dim = Style::new().fg(Color::DarkGray);
        let block = |title: String| {
            Block::new()
                .borders(Borders::TOP | Borders::BOTTOM)
                .title(title)
        };
        let not_yet = |what: &str| -> Option<String> {
            (!self.devices[self.current].connected).then(|| {
                format!(
                    "{} isn't connected; its {what} show when it is.",
                    self.profile().name
                )
            })
        };
        let note = |f: &mut Frame, title: String, text: String| {
            f.render_widget(
                Paragraph::new(format!(" {text}"))
                    .style(Style::new().fg(Color::Yellow))
                    .block(block(title)),
                area,
            );
        };
        let state = |f: &mut Frame,
                     title: String,
                     failed: Option<&String>,
                     loading: bool,
                     what: &str|
         -> bool {
            if let Some(text) = not_yet(what) {
                note(f, title, text);
                return true;
            }
            if loading {
                note(f, title, format!("Reading the {what} from the device..."));
                return true;
            }
            if let Some(e) = failed {
                note(
                    f,
                    title,
                    format!("Couldn't read the {what}: {e} (R tries again)"),
                );
                return true;
            }
            false
        };
        let highlight = Style::new()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD);
        match self.section {
            Section::Memos => {
                let title = if self.memo_tab == 0 {
                    "[Voice Memos]  Podcasts ".to_owned()
                } else {
                    " Voice Memos  [Podcasts]".to_owned()
                };
                if self.memo_tab == 1 {
                    note(
                        f,
                        title,
                        "Podcasts and audiobooks sync as their own kinds: choose them with `bt sync select --kind podcasts` (or audiobooks). Choosing them here isn't built yet.".into(),
                    );
                    return;
                }
                let (failed, loading) = match &self.pane.memos {
                    Loaded::Failed(e) => (Some(e), false),
                    Loaded::Loading | Loaded::No => (None, true),
                    Loaded::Ready(_) => (None, false),
                };
                if state(f, title.clone(), failed, loading, "voice memos") {
                    return;
                }
                let Loaded::Ready(memos) = &self.pane.memos else {
                    return;
                };
                let rows: Vec<Row> = memos
                    .iter()
                    .map(|m| {
                        Row::new(vec![
                            Cell::from(m.name.clone()),
                            Cell::from(Line::from(m.length.clone()).right_aligned()),
                        ])
                    })
                    .collect();
                let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(8)])
                    .header(
                        Row::new([
                            Cell::from("Recorded, label"),
                            Cell::from(Line::from("Length").right_aligned()),
                        ])
                        .style(dim),
                    )
                    .block(block(format!("{title}  ({} memos)", memos.len())))
                    .row_highlight_style(highlight);
                f.render_stateful_widget(table, area, &mut self.pane_table);
            }
            Section::Store => {
                let title = match &self.store.searched {
                    Some(term) => format!(" App Store: \"{term}\" "),
                    None => " App Store: your apps ".to_owned(),
                };
                let apps = match &self.store.apps {
                    Loaded::Ready(apps) => apps,
                    Loaded::Failed(e) if e == store::NOT_SIGNED_IN => {
                        note(f, title, "Sign in with L to see your apps and get them, or search with /.".into());
                        return;
                    }
                    Loaded::Failed(e) => {
                        note(f, title, format!("{e} (R tries again)"));
                        return;
                    }
                    Loaded::Loading | Loaded::No => {
                        note(f, title, "Asking the App Store...".into());
                        return;
                    }
                };
                let rows: Vec<Row> = apps
                    .iter()
                    .map(|a| {
                        let date = a.purchased.as_deref().and_then(|d| d.get(..10));
                        Row::new(vec![
                            Cell::from(a.name.clone()),
                            Cell::from(a.version.clone()),
                            Cell::from(Span::styled(a.bundle_id.clone(), dim)),
                            Cell::from(a.min_ios.clone().unwrap_or_default()),
                            Cell::from(date.map(str::to_owned).or(a.price.clone()).unwrap_or_default()),
                        ])
                    })
                    .collect();
                let columns = [
                    Constraint::Fill(2),
                    Constraint::Length(10),
                    Constraint::Fill(2),
                    Constraint::Length(9),
                    Constraint::Length(10),
                ];
                let last = if self.store.searched.is_some() { "Price" } else { "Bought" };
                let table = Table::new(rows, columns)
                    .header(Row::new(["Name", "Version", "Bundle ID", "Needs iOS", last]).style(dim))
                    .block(block(format!("{title}({}) ", apps.len())))
                    .row_highlight_style(highlight);
                f.render_stateful_widget(table, area, &mut self.pane_table);
            }
            Section::Apps => {
                let title = " Apps ".to_owned();
                let (failed, loading) = match &self.pane.apps {
                    Loaded::Failed(e) => (Some(e), false),
                    Loaded::Loading | Loaded::No => (None, true),
                    Loaded::Ready(_) => (None, false),
                };
                if state(f, title.clone(), failed, loading, "apps") {
                    return;
                }
                let Loaded::Ready(apps) = &self.pane.apps else {
                    return;
                };
                let rows: Vec<Row> = apps
                    .iter()
                    .map(|a| {
                        Row::new(vec![
                            Cell::from(a.name.clone()),
                            Cell::from(a.version.clone()),
                            Cell::from(Span::styled(a.id.clone(), dim)),
                            Cell::from(if a.file_sharing { "files" } else { "" }),
                            Cell::from(
                                Line::from(a.size.map(cli::size).unwrap_or_default())
                                    .right_aligned(),
                            ),
                        ])
                    })
                    .collect();
                let table = Table::new(
                    rows,
                    [
                        Constraint::Fill(2),
                        Constraint::Length(10),
                        Constraint::Fill(2),
                        Constraint::Length(5),
                        Constraint::Length(9),
                    ],
                )
                .header(
                    Row::new([
                        Cell::from("Name"),
                        Cell::from("Version"),
                        Cell::from("Bundle ID"),
                        Cell::from("Share"),
                        Cell::from(Line::from("Size").right_aligned()),
                    ])
                    .style(dim),
                )
                .block(block(title))
                .row_highlight_style(highlight)
                .column_spacing(1);
                f.render_stateful_widget(table, area, &mut self.pane_table);
            }
            _ => {
                let title = " Device details ".to_owned();
                let (failed, loading) = match &self.pane.info {
                    Loaded::Failed(e) => (Some(e), false),
                    Loaded::Loading | Loaded::No => (None, true),
                    Loaded::Ready(_) => (None, false),
                };
                if state(f, title.clone(), failed, loading, "details") {
                    return;
                }
                let Loaded::Ready(sections) = &self.pane.info else {
                    return;
                };
                let width = sections
                    .iter()
                    .flat_map(|s| s.rows.iter().map(|(l, _)| l.chars().count()))
                    .max()
                    .unwrap_or(0);
                // Two columns when there's room.
                let mut lines: Vec<Line> = Vec::new();
                for s in sections {
                    lines.push(Line::styled(
                        format!(" {}", s.title),
                        Style::new().add_modifier(Modifier::BOLD),
                    ));
                    for (label, value) in &s.rows {
                        lines.push(Line::from(vec![
                            Span::styled(format!("   {label:<width$}  "), dim),
                            Span::raw(value.clone()),
                        ]));
                    }
                }
                let half = lines.len().div_ceil(2);
                if area.width >= 110 && lines.len() > area.height as usize - 2 {
                    let inner = block(title.clone()).inner(area);
                    f.render_widget(block(title), area);
                    let [left, right] =
                        Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(inner);
                    // Split at a section boundary near the middle.
                    let split = (half..lines.len())
                        .find(|&i| {
                            !lines[i]
                                .spans
                                .first()
                                .is_some_and(|s| s.content.starts_with("   "))
                        })
                        .unwrap_or(half);
                    let rest = lines.split_off(split);
                    f.render_widget(Paragraph::new(lines), left);
                    f.render_widget(Paragraph::new(rest), right);
                } else {
                    let scroll = self.pane_table.selected().unwrap_or(0) as u16;
                    f.render_widget(
                        Paragraph::new(lines)
                            .block(block(title))
                            .scroll((scroll, 0)),
                        area,
                    );
                }
            }
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let [gauge, info, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .areas(area);
        let p = self.profile();
        let room = p.room_for_music();
        let (ratio, color, verdict) = match room {
            Some(room) if room > 0 => {
                let r = self.plan_size as f64 / room as f64;
                let verdict = if self.plan_size <= room {
                    format!("fits, {} free", cli::size(room - self.plan_size))
                } else {
                    format!("{} too much", cli::size(self.plan_size - room))
                };
                (
                    r.min(1.0),
                    if r <= 1.0 { Color::Green } else { Color::Red },
                    verdict,
                )
            }
            _ => (0.0, Color::Gray, "room unknown".into()),
        };
        let mut label = format!(
            "{} songs, {} of {} ({verdict})",
            self.plan_songs,
            cli::size(self.plan_size),
            room.map_or_else(|| "?".into(), cli::size)
        );
        let (mut ratio, mut color) = (ratio, color);
        // While syncing or converting, the bar shows that instead.
        if let Some((stage, done, total)) = &self.progress {
            ratio = (*done as f64 / (*total).max(1) as f64).min(1.0);
            color = Color::Cyan;
            label = format!("{done}/{total}  {stage}");
        }
        f.render_widget(
            Gauge::default()
                .ratio(ratio)
                .label(label)
                .gauge_style(Style::new().fg(color).bg(Color::Black)),
            gauge,
        );
        let mut lines = vec![Line::from(vec![
            Span::styled(" Conversion: ", Style::new().fg(Color::DarkGray)),
            Span::raw(cli::describe_conversion(p.conversion)),
            Span::styled(
                "   Other libraries' songs: ",
                Style::new().fg(Color::DarkGray),
            ),
            Span::raw(if p.remove_others { "removed" } else { "kept" }),
        ])];
        let status = if let Some(path) = &self.installing {
            format!("Install IPA: {path}_")
        } else if let Some(term) = &self.store.typing {
            format!("Search the App Store: {term}_")
        } else if let Some(name) = &self.renaming {
            format!("New name: {name}_")
        } else if let Some(path) = &self.adding_video {
            format!("Add video file or folder: {path}_")
        } else if !self.message.is_empty() {
            self.message.clone()
        } else if self.plan_skipped > 0 {
            format!(
                "{} chosen songs can't be synced (not downloaded or DRM-protected)",
                self.plan_skipped
            )
        } else {
            String::new()
        };
        lines.push(Line::styled(
            format!(" {status}"),
            Style::new().fg(Color::Yellow),
        ));
        f.render_widget(Paragraph::new(lines), info);
        let help = if self.picking.is_some() {
            " ↑/↓ choose   enter switch to it   esc cancel"
        } else if self.installing.is_some() {
            " type the .ipa's path (~ is your home)   enter install   esc cancel"
        } else if self.section == Section::Memos {
            " ←/→ voice memos, podcasts  e copy all to ~/Documents/betterTunes  R reload  tab next section  d device  q quit"
        } else if self.section == Section::Apps {
            " b back up app and data  i install IPA  x remove  R reload  tab next section  d device  q quit"
        } else if self.store.typing.is_some() {
            " type an app's name   enter search   esc cancel"
        } else if self.section == Section::Store {
            " enter get and install (the newest that runs)  s only save the IPA  / search  p your apps  L sign in  tab next section  d device  q quit"
        } else if self.section == Section::Info {
            " ↑/↓ scroll  R reload  tab next section  d device  n rename  q quit"
        } else if self.adding_video.is_some() {
            " type a path (~ is your home)   enter add   esc cancel"
        } else if self.renaming.is_some() {
            " type the device's new name   enter rename   esc cancel"
        } else if self.searching {
            " type to search   enter done   esc clear"
        } else {
            " space choose  enter sync  tab section  ←/→ lists  / search  c/C conversion  r remove others  v add video  t video kind  P pull  p convert  n rename  d device  q quit"
        };
        f.render_widget(
            Paragraph::new(help).style(Style::new().fg(Color::Black).bg(Color::Gray)),
            keys,
        );
    }
}

/// Converts what the profile needs into the cache, reporting progress.
fn convert(
    lib: &Library,
    remap: &Remap,
    p: &Profile,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<Msg>,
) -> String {
    let plan = sync::plan(lib, &p.selection, p.conversion, remap, true);
    let missing = plan
        .skipped
        .iter()
        .filter(|(_, s)| *s == Skip::Missing)
        .count();
    let missing = if missing > 0 {
        format!(" {missing} song files weren't found.")
    } else {
        String::new()
    };
    let cache = match profile::cache_dir() {
        Ok(c) => c,
        Err(e) => return e.to_string(),
    };
    let video_failures =
        bettertunes_engine::push::prepare_videos(&plan, &cache, remap, p.video_target(), |done, total| {
            let _ = tx.send(Msg::Bar("Preparing videos".into(), done, total));
        });
    // Reported with the other missing files.
    let missing = match video_failures.len() {
        0 => missing,
        n => format!("{missing} {n} videos couldn't be prepared (see `bt sync prepare`)."),
    };
    let (todo, cached) = transcode::jobs(&plan, &cache, remap);
    if todo.is_empty() {
        return format!("Nothing to convert ({cached} already done).{missing}");
    }
    let encoders = Encoder::available();
    if encoders.is_empty() {
        return "No AAC encoder found; install ffmpeg.".into();
    }
    let failed = Mutex::new(0);
    let total = todo.len();
    transcode::run(
        &todo,
        &encoders,
        transcode::default_threads(),
        |done, _, result| {
            let mut failed = failed.lock().unwrap();
            *failed += usize::from(result.is_err());
            let _ = tx.send(Msg::Progress {
                done,
                total,
                failed: *failed,
            });
            !cancel.load(Ordering::Relaxed)
        },
    );
    let failed = failed.into_inner().unwrap();
    if cancel.load(Ordering::Relaxed) {
        return "Conversion stopped.".into();
    }
    let failed = if failed > 0 {
        format!(", {failed} failed (see `bt sync prepare`)")
    } else {
        String::new()
    };
    format!("Converted {} songs{failed}.{missing}", total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bettertunes_core::{Playlist, Track};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::path::PathBuf;

    fn device(storage: Option<Storage>) -> Device {
        Device {
            profile: Profile {
                id: "abc".into(),
                name: "Test iPod".into(),
                model: "iPod touch".into(),
                storage,
                ..Profile::default()
            },
            connected: true,
            checking_storage: false,
            dirty: false,
        }
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                let line: String = (0..width)
                    .map(|x| buf[(x, y)].symbol().to_owned())
                    .collect();
                line.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(app: &mut App<'_>, codes: &[KeyCode]) {
        std::thread::scope(|s| {
            for &code in codes {
                app.key(KeyEvent::new(code, KeyModifiers::NONE), s);
            }
        });
    }

    fn library() -> Library {
        let track = |id, artist: &str, mb: u64| Track {
            persistent_id: id,
            title: Some(format!("song {id}")),
            artist: Some(artist.into()),
            album: Some("Album".into()),
            genre: Some("Pop".into()),
            duration_ms: Some(200_000),
            size: Some(mb << 20),
            bit_rate: Some(1000),
            location: Some(PathBuf::from(format!("/m/{id}.m4a"))),
            ..Track::default()
        };
        Library {
            tracks: vec![
                track(1, "Alpha Band", 30),
                track(2, "Yellow Lake", 40),
                track(3, "Alpha Band", 50),
            ],
            playlists: vec![
                Playlist {
                    name: "####!####".into(),
                    is_master: true,
                    track_ids: vec![1, 2, 3],
                    ..Playlist::default()
                },
                Playlist {
                    name: "Music".into(),
                    distinguished_kind: 4,
                    track_ids: vec![1, 2, 3],
                    ..Playlist::default()
                },
                Playlist {
                    persistent_id: Some(7),
                    name: "★ night ☾".into(),
                    track_ids: vec![2, 3],
                    ..Playlist::default()
                },
            ],
        }
    }

    #[test]
    fn chooses_and_shows_the_fit() {
        let lib = library();
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        // 200 MB is kept free, leaving about 60 MB for music.
        let storage = Storage {
            total: 2 << 30,
            free: 260 << 20,
            music: 0,
        };
        let mut app = App::new(&lib, &remap, &cancel, vec![device(Some(storage))], tx, rx);
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("Test iPod"), "{s}");
        assert!(s.contains("Playlists (2)"), "{s}");
        // Built-in playlists are hidden.
        assert!(!s.contains("[ ] Music"), "{s}");
        assert!(s.contains("0 songs, 0 MB"), "{s}");

        // Choose the playlist: two lossless songs, too big for the room.
        press(&mut app, &[KeyCode::Down, KeyCode::Char(' ')]);
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("[x] ★"), "{s}");
        assert!(s.contains("2 songs, 94 MB"), "{s}");
        assert!(s.contains("too much"), "{s}");

        // Converting to 128 kbps makes it fit.
        press(&mut app, &[KeyCode::Char('c'); 6]);
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("128 kbps AAC"), "{s}");
        assert!(s.contains("fits"), "{s}");

        // Artists already covered by the playlist are marked as partly in.
        press(&mut app, &[KeyCode::Right]);
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("[~] Alpha Band"), "{s}");

        // Searching narrows the list.
        press(
            &mut app,
            &[
                KeyCode::Char('/'),
                KeyCode::Char('y'),
                KeyCode::Char('e'),
                KeyCode::Enter,
            ],
        );
        let s = screen(&mut app, 90, 16);
        assert!(
            s.contains("Yellow Lake") && !s.contains("Alpha Band"),
            "{s}"
        );
        assert!(app.devices[0].dirty);
    }

    #[test]
    fn asks_for_a_new_name() {
        let lib = library();
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut app = App::new(&lib, &remap, &cancel, vec![device(None)], tx, rx);
        press(&mut app, &[KeyCode::Char('n')]);
        assert_eq!(app.renaming.as_deref(), Some("Test iPod"));
        press(
            &mut app,
            &[
                KeyCode::Backspace,
                KeyCode::Backspace,
                KeyCode::Backspace,
                KeyCode::Char('d'),
            ],
        );
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("New name: Test id_"), "{s}");
        assert!(s.contains("enter rename"), "{s}");
        // Escape leaves the name alone.
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.renaming, None);
        assert_eq!(app.profile().name, "Test iPod");
    }

    #[test]
    fn picks_a_device_from_a_list() {
        let lib = library();
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut second = device(None);
        second.profile.id = "def".into();
        second.profile.name = "Other Phone".into();
        second.connected = false;
        let mut app = App::new(&lib, &remap, &cancel, vec![device(None), second], tx, rx);
        press(&mut app, &[KeyCode::Char('d')]);
        assert_eq!(app.picking, Some(0));
        let s = screen(&mut app, 90, 16);
        assert!(s.contains("Test iPod") && s.contains("Other Phone"), "{s}");
        assert!(
            s.contains("not connected") && s.contains("enter switch to it"),
            "{s}"
        );
        // Escape keeps the device.
        press(&mut app, &[KeyCode::Down, KeyCode::Esc]);
        assert_eq!((app.picking, app.current), (None, 0));
        press(
            &mut app,
            &[
                KeyCode::Char('d'),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Enter,
            ],
        );
        assert_eq!((app.picking, app.current), (None, 1));
        assert_eq!(app.profile().name, "Other Phone");
    }

    #[test]
    fn moves_between_sections() {
        let lib = library();
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut offline = device(None);
        // Not connected: nothing is read from a device in this test.
        offline.connected = false;
        let mut app = App::new(&lib, &remap, &cancel, vec![offline], tx, rx);
        let s = screen(&mut app, 120, 16);
        assert!(
            s.contains("[Playlists (") && s.contains("Podcasts & Voice Memos"),
            "{s}"
        );
        press(&mut app, &[KeyCode::Tab, KeyCode::Tab]);
        assert_eq!(app.section, Section::Memos);
        let s = screen(&mut app, 120, 16);
        assert!(s.contains("isn't connected"), "{s}");
        press(&mut app, &[KeyCode::Right]);
        assert!(screen(&mut app, 120, 16).contains("Podcasts and audiobooks sync"));
        // Apps and details, as if read from the device.
        press(&mut app, &[KeyCode::Tab]);
        app.devices[0].connected = true;
        app.pane.apps = Loaded::Ready(vec![bettertunes_device::apps::App {
            id: "com.example.notes".into(),
            name: "Notes Plus".into(),
            version: "2.1".into(),
            kind: "User".into(),
            path: None,
            container: None,
            file_sharing: true,
            size: Some(12_000_000),
            data_size: None,
        }]);
        let s = screen(&mut app, 120, 16);
        assert!(
            s.contains("Notes Plus") && s.contains("com.example.notes") && s.contains("Apps (1)"),
            "{s}"
        );
        // Removing asks for a second x.
        press(&mut app, &[KeyCode::Char('x')]);
        assert!(app.message.contains("Press x again"), "{}", app.message);
        // The store, as if it answered.
        app.store.apps = Loaded::Failed(store::NOT_SIGNED_IN.into());
        press(&mut app, &[KeyCode::Tab]);
        assert_eq!(app.section, Section::Store);
        assert!(screen(&mut app, 120, 16).contains("Sign in with L"));
        app.store.apps = Loaded::Ready(vec![store::App {
            id: 1,
            name: "Old Game".into(),
            bundle_id: "com.example.game".into(),
            purchased: Some("2010-05-01T10:00:00Z".into()),
            ..store::App::default()
        }]);
        let s = screen(&mut app, 120, 16);
        assert!(s.contains("Old Game") && s.contains("2010-05-01") && s.contains("your apps (1)"), "{s}");
        // An answer to an earlier question is passed over.
        app.handle(Msg::Store(Some("old".into()), Ok(Vec::new())));
        assert_eq!(app.pane_rows(), 1);
        press(&mut app, &[KeyCode::Char('/'), KeyCode::Char('q'), KeyCode::Esc]);
        assert!(!app.quit && app.store.typing.is_none());
        press(&mut app, &[KeyCode::Tab]);
        assert_eq!(app.section, Section::Info);
        assert!(app.confirm_uninstall.is_none());
        app.pane.info = Loaded::Ready(vec![bettertunes_device::info::Section {
            title: "Battery",
            rows: vec![("Health".into(), "91% (1569 of 1715 mAh)".into())],
        }]);
        let s = screen(&mut app, 120, 16);
        assert!(s.contains("Battery") && s.contains("91%"), "{s}");
        // Back round to Music.
        press(&mut app, &[KeyCode::Tab]);
        assert_eq!(app.section, Section::Music);
    }

    #[test]
    fn adds_and_removes_video_folders() {
        let dir = std::env::temp_dir().join(format!("bt-tui-videos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut lib = library();
        lib.tracks.push(Track {
            persistent_id: 0xB7B7_0000_0000_0009,
            title: Some("clip".into()),
            location: Some(dir.join("clip.mp4")),
            size: Some(5 << 20),
            duration_ms: Some(10_000),
            ..Track::default()
        });
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut app = App::new(&lib, &remap, &cancel, vec![device(None)], tx, rx);
        press(&mut app, &[KeyCode::Char('v')]);
        assert_eq!(app.adding_video.as_deref(), Some("~/"));
        // Replace the suggestion with the folder.
        press(&mut app, &[KeyCode::Backspace, KeyCode::Backspace]);
        let typed: Vec<KeyCode> = dir.to_string_lossy().chars().map(KeyCode::Char).collect();
        press(&mut app, &typed);
        app.devices[0].dirty = false;
        // Enter adds it (saving the profile, so point HOME somewhere harmless).
        std::env::set_var("HOME", &dir);
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.profile().selection.videos, std::slice::from_ref(&dir));
        assert!(app.planned.contains(&0xB7B7_0000_0000_0009));
        // Tab moves to the Videos section.
        press(&mut app, &[KeyCode::Tab]);
        assert_eq!(app.section, Section::Videos);
        let s = screen(&mut app, 120, 16);
        assert!(s.contains("Videos (1)") && s.contains("folder"), "{s}");
        // Space takes it off again.
        press(&mut app, &[KeyCode::Char(' ')]);
        assert!(app.profile().selection.videos.is_empty());
        assert!(!app.planned.contains(&0xB7B7_0000_0000_0009));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Prints the screen for a real library: `BT_ITL=... cargo test -p
    /// bettertunes-cli shows_a_real_library -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs BT_ITL pointing at a real library"]
    fn shows_a_real_library() {
        let lib = Library::open(std::env::var("BT_ITL").unwrap().as_ref()).unwrap();
        let remap = Remap::default();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let storage = Storage {
            total: 15_925_174_272,
            free: 15_895_154_688,
            music: 0,
        };
        let mut app = App::new(&lib, &remap, &cancel, vec![device(Some(storage))], tx, rx);
        press(
            &mut app,
            &[
                KeyCode::Char('c'),
                KeyCode::Char('c'),
                KeyCode::Char('c'),
                KeyCode::Char('c'),
                KeyCode::Char('c'),
            ],
        );
        press(
            &mut app,
            &[
                KeyCode::Down,
                KeyCode::Char(' '),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Char(' '),
            ],
        );
        println!("{}", screen(&mut app, 100, 30));
        press(
            &mut app,
            &[
                KeyCode::Right,
                KeyCode::Char('/'),
                KeyCode::Char('b'),
                KeyCode::Char('l'),
                KeyCode::Char('a'),
                KeyCode::Enter,
            ],
        );
        println!("{}", screen(&mut app, 100, 14));
    }

    /// Syncs the connected touch through the TUI's own code path:
    /// `BT_TUI_SYNC=1 cargo test -p bettertunes-cli tui_sync -- --ignored --nocapture`.
    #[test]
    #[ignore = "syncs a real device"]
    fn tui_sync() {
        assert!(std::env::var_os("BT_TUI_SYNC").is_some());
        let settings = profile::Settings::load().unwrap();
        let lib = Library::open(settings.library.as_ref().unwrap()).unwrap();
        let remap = Remap(settings.remap.into_iter().map(|m| (m.from, m.to)).collect());
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let devices = devices(cli::connected(), &tx);
        let mut app = App::new(&lib, &remap, &cancel, devices, tx, rx);
        let touch = app
            .devices
            .iter()
            .position(|d| d.profile.model.contains("iPod touch"))
            .unwrap();
        app.current = touch;
        app.conversion_changed();
        std::thread::scope(|s| {
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), s);
            println!("after enter: {}", app.message);
            while app.busy {
                if let Ok(msg) = app.rx.recv_timeout(Duration::from_secs(600)) {
                    let done = matches!(msg, Msg::Finished(_));
                    app.handle(msg);
                    if done {
                        println!("finished: {}", app.message);
                    }
                }
            }
        });
    }
}
