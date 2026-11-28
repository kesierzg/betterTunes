# betterTunes

THIS SOFTWARE IS ENTIRELY VIBECODED!!!

v1 supports syncing current iTunes library to iPod touch 1G on iPhoneOS 1.1.2
that's all from me let claude speak for itself

An open-source replacement for iTunes, for macOS and Linux: it reads your
iTunes library and syncs it to iPods and iPhones, including old devices that
current macOS and iTunes no longer handle (such as the first iPod touch on its
original firmware).

**Status: early, but it syncs.** The first iPod touch syncs fully: songs,
videos, playlists and cover art. iPhones and iPads (iOS 5 and later, no
jailbreak) sync songs, playlists and videos (movies and TV shows land in the
Videos app); this is tested on iOS 10.3.3, other iOS versions
not yet. Classic iPods have syncing written and tested against copies of
their databases, but not yet on the devices themselves. Your iTunes library
stays the master copy: betterTunes reads it, and changes made on a device go
back into iTunes through AppleScript.

Photos and voice memos move between the computer and iOS devices with
`bt photos` and `bt memos`, and `bt apps` installs apps and backs them up
(see below). The library can also be a Navidrome server. Not synced yet:
books, podcasts and device backups. Voice memos in the iTunes library go on as songs rather
than into Voice Memos.

## What works

| | |
|---|---|
| **Library** | Reads `iTunes Library.itl` (iTunes 12.8, likely 10+), Music.app's library and iTunes XML exports. A library on another Mac can be used over a network mount. Or a **Navidrome** (or other Subsonic) server: its songs, playlists, play counts and ratings, with the songs downloaded when a sync needs them. |
| **iPod touch 1G** (iPhone OS 1.x) | Full sync: songs, videos, playlists, cover art, clock; play counts and On-The-Go playlists back to iTunes. Works on current macOS, which no longer recognises it, by talking to it over USB directly. |
| **iPhones and iPads** (iOS 5+) | Sync without a jailbreak, through the device's own sync service as iTunes does: adds songs with covers, and movies, TV episodes, music videos and home videos into the Videos/TV app; creates and updates playlists, and optionally removes what isn't chosen. Play counts, ratings and playlist edits made on the device go back to iTunes with `bt pull` (no more "Name 1" copies). Tested on iOS 10.3.3. |
| **Classic iPods** (3G "2003", 4G, 5G video, mini, early nanos) | Sync onto the disk, adding to the database that's there without changing what's already on the iPod; covers and videos on the iPod video; play counts and On-The-Go playlists back to iTunes. **Untested on a real iPod yet.** iPod classic and later nanos (signed databases) aren't supported. |
| **Photos** (iOS 5+) | Copy the Camera Roll to the computer (only new files on later runs); put photos from the computer into the Camera Roll (not a read-only synced album); move an album iTunes synced into the Camera Roll. Tested on iOS 6.1.3; importing on iOS 10 is being tried. |
| **Voice memos** (iOS 5+) | Copy them to the computer, named by date and label, including recordings Voice Memos lost track of; add audio files from the computer to Voice Memos, or delete them. Tested on iOS 6.1.3; iOS 10.3.3 keeps them the same way. |
| **Apps** (iOS 5+) | List, install (.ipa) and remove apps; back up apps as .ipa files and their data, and put data back. **Not tried on a device yet.** IPA backups need iOS 6 or older, or a jailbreak with afc2; data backups of apps that don't share files need iOS 8.2 or older, or afc2. |
| **Conversion** | Lossless and high bit rate songs to AAC (128–320 kbps), like iTunes' "Convert higher bit rate songs", using `afconvert` on macOS or `ffmpeg`; videos to what the device plays (ffmpeg). Converted files are cached. |

## Build

Requires Rust (stable). Everything is bundled (OpenSSL with the old TLS the
first iPod touch needs, SQLite, USB access), so there are no system libraries
to install.

```sh
cargo build --release
./target/release/bt --help
```

For an Intel Mac back to macOS 10.13 High Sierra (Apple Silicon needs macOS 11):

```sh
rustup target add x86_64-apple-darwin
MACOSX_DEPLOYMENT_TARGET=10.13 cargo build --release --target x86_64-apple-darwin
```

## Getting started

1. **Pick the library.** betterTunes uses this Mac's library by default. To use
   another Mac's, mount its disk and point at its iTunes folder once; song paths
   are mapped to the mount automatically:

   ```sh
   bt library /Volumes/macOS/Users/me/Music/iTunes
   ```

   Or use a Navidrome server (any Subsonic-compatible server works):

   ```sh
   bt library --navidrome https://music.example.com --user me
   ```

2. **Connect the device** and check it's seen: `bt devices`. A first iPod touch
   needs pairing once: `bt pair`.

3. **Run `bt`** for the full-screen view, choose what goes on the device, and
   press Enter to sync.

| Key | |
|---|---|
| space | choose or unchoose a playlist, artist, album or genre |
| enter | sync the device |
| ← → / tab | switch between Playlists, Artists, Albums, Genres, Videos |
| `/` | search |
| `c` / `C` | conversion: off, or AAC 128 to 320 kbps |
| `r` | remove songs and playlists that aren't chosen when syncing (on/off) |
| `P` | bring changes made on the device back into iTunes |
| `p` | convert now, without syncing |
| `v` | add a video file or folder (outside iTunes) |
| `t` | on the Videos tab: what the chosen folder's videos are (movie, TV, ...) |
| `n` | rename the device |
| `d` | switch device |
| `q` | quit (choices are saved) |

The bar at the bottom shows how much the selection takes and whether it fits.
A row marked `[~]` has songs coming in through another choice.

## Commands

Everything the full-screen view does is also a command:

```sh
bt devices                    # connected iPhones/iPod touches and mounted iPods
bt serve-usb [SOCKET]         # let another computer sync devices plugged in here
bt pair                       # pair a device only betterTunes can reach
bt library [PATH | --reset]   # show or choose the library
bt library --navidrome URL --user NAME   # a Navidrome server as the library
bt info                       # library summary
bt playlists [--sort length]  # playlists with IDs, song counts and lengths
bt playlists NAME             # songs of a playlist (name, part of it, or ID)

bt sync select                # choose what goes on the device (asks)
bt sync select -p "Road trip" --artist "Some Artist" --genre Trance   # or directly
bt sync convert 256           # or off, 128, 160, 192, 224, 320
bt sync remove-others on      # also remove what isn't chosen (default off)
bt sync plan [--tracks]       # what would go on, and whether it fits
bt sync run --dry-run         # what a sync would change (iPhones, classic iPods)
bt sync run                   # sync
bt pull [--script FILE]       # bring device changes back into iTunes

bt photos list                # Camera Roll and albums on the device
bt photos export ~/Pictures/iPhone           # copy the Camera Roll here (new files only)
bt photos export --album NAME ~/Pictures     # or an album
bt photos import ~/Pictures/trip             # into the Camera Roll (the device restarts)
bt photos move-to-camera-roll NAME           # a synced album into the Camera Roll
bt memos list                 # voice memos on the device
bt memos export ~/Voice\ Memos  # copy them here, "2024-05-01 18.30.00 Label.m4a"
bt memos import a.m4a b.m4a   # add them to Voice Memos
bt memos import --label "Idea" a.m4a        # with the name to show
bt memos delete "2024-05-01 18.30.00"       # by the name `bt memos list` shows

bt apps list [--system]       # installed apps
bt apps install a.ipa b.ipa   # install or upgrade
bt apps uninstall NAME        # by name or bundle ID
bt apps backup ~/Apps [NAME ...]           # .ipa and data of each (all without names)
bt apps backup --data-only ~/Apps NAME     # or --no-data
bt apps restore-data NAME ~/Apps/"NAME (ID) data"

bt device rename "New name"   # rename an iPhone or iPod touch
bt device set-clock           # set its clock from this computer (syncing does too)
bt device backup              # copy a device's music and database here
bt device erase-music         # remove synced music (asks about a backup first)
bt clones [--script FILE]     # find "Name 1" playlist copies in the library
```

`USBMUXD_SOCKET_ADDRESS=/path/to.sock` talks to another usbmuxd, such as
another Mac's forwarded over SSH, to sync a device plugged into that Mac:

```sh
ssh -f -N -L /tmp/other-mac.sock:/var/run/usbmuxd other-mac
USBMUXD_SOCKET_ADDRESS=/tmp/other-mac.sock bt devices
```

A device on another Mac's usbmuxd that it hasn't paired with (the first iPod
touch on High Sierra, say) uses betterTunes' own pairing from `bt pair`. On
a current macOS, whose usbmuxd ignores iPhone OS 1.x devices, run betterTunes
there as the relay instead; it serves those devices alongside the system's:

```sh
other-mac$ bt serve-usb /tmp/bt-relay.sock
ssh -f -N -L /tmp/other-mac.sock:/tmp/bt-relay.sock other-mac
```

`-l PATH` uses a library for one command; `-d DEVICE` picks a device by UDID
(or its start) or name when several are connected.

## How it works

### A Navidrome server as the library

betterTunes reads the server through the Subsonic API: every song, the
playlists, play counts and ratings. Nothing is downloaded until a sync (or
`bt sync prepare`) needs a song; then its original file comes down into
the cache (`navidrome/` in the cache folder) and is kept for later syncs.
Playlists are cached by when the server last changed them, so opening the
library again takes a moment rather than fetching every playlist.

The password is asked for once (or read from `BT_NAVIDROME_PASSWORD`) and
isn't stored: the settings keep the API's login token (a salted hash),
in a file only you can read. That token still opens the account through
the API; `bt library --reset` forgets it.

Not yet: play counts and ratings from devices aren't sent back to the
server, and covers come only from the song files.

### Choosing what to sync

Each device has its own profile: playlists, artists, albums and genres to put
on it (or the whole library), and the conversion setting. Playlists are
remembered by their iTunes ID, so renaming one doesn't lose it. Formats iPods
can't play (FLAC, Ogg) are always converted. Profiles live in
`~/Library/Application Support/betterTunes` (Linux: `~/.local/share/bettertunes`),
converted songs in `~/Library/Caches/betterTunes` (Linux: `~/.cache/bettertunes`).

### Syncing the first iPod touch

betterTunes copies the songs into the device's `iTunes_Control/Music`,
renders each cover in the five sizes the device asks for, and writes a new
iTunesDB in the iTunes 7.4 layout, signed the way iPhone OS 1.x requires
("hash58"). It also sets the device's clock from the computer's, as
iTunes does. Symbols the device's fonts lack (✮ ⋆ ☁ ☾, emoji) are replaced with
look-alikes or left out on the device only, so names don't show as boxes.
Covers come from the song files, or from iTunes' artwork cache for songs
without one. Songs already on the device are kept, and covers that haven't
changed aren't sent again, so later syncs only copy what changed. Like
iTunes, it holds the device's sync lock while it works, which makes the music
player reload afterwards; if an interrupted sync left that lock behind, the
sync still completes but asks you to restart the device.

### Syncing iPhones (iOS 5 and later)

No jailbreak and nothing installed on the phone: betterTunes speaks the
phone's sync service (`com.apple.atc`) the way iTunes and Finder do. It reads
the phone's music database, works out what's missing, and sends the changes
as an operation file signed the way the phone demands; the phone then asks
for the songs and covers it needs. The protocol and the signature come from
the [rustunes](https://github.com/fbiba/rustunes) project's research.

- It adds chosen songs and creates or updates chosen playlists. With
  `bt sync remove-others on` it also removes synced songs and playlists that
  aren't chosen (the phone deletes the files itself); otherwise nothing is
  removed. Songs bought or made on the phone are never touched.
- It keeps the identity of the iTunes library that last synced the phone, so
  the songs already there stay. A phone that no iTunes has synced gets
  betterTunes' own identity.
- Every sync session resets the phone's "played since last sync" counters, so
  betterTunes saves them first, for `bt pull`.
- Once betterTunes syncs a phone, turn off syncing for it in iTunes: iTunes
  would see the phone has moved on and send its whole library again (and
  count the same plays a second time).

- Videos go on the same way, described with the keys iTunes 12.8 uses
  (`is_tv_show`, `series_name`, `season_number`, `episode_id`, ...), so the
  Videos app files TV episodes under their show and season.
- Files are copied to the device's staging folder before the sync session
  starts, and only renamed when the device asks for them: the device gives
  up on a session that goes quiet, which a long video upload would cause.
  Songs or videos an interrupted sync left without their file are sent
  again by the next one.
- The device's own main list (named after it) and built-in playlists such
  as Voice Memos are never removed, even with `remove-others on`.

rustunes worked this out on iOS 26 and 27; betterTunes has been run on iOS
10.3.3. iOS 6 and 8 may differ, so try `bt sync run --dry-run`
first, then a small playlist.

### Syncing classic iPods

A classic iPod is a disk: mount it (enable disk use in iTunes once if it isn't
mounted) and betterTunes finds it under `/Volumes` or `/media`. The sync never
starts the iPod over: songs and playlists already on it, with everything
iTunes recorded about them, are kept byte for byte, and new ones are added to
the same database. Songs already on it are recognised by their iTunes ID or,
for ones an older iTunes put there, by title, artist, album and length, so
they aren't copied again. Chosen playlists replace ones of the same name.
With `remove-others on`, the library's songs and playlists that aren't chosen
are removed; songs the library doesn't know always stay.

Before writing, the old iTunesDB and ArtworkDB are copied to `backups/` in
betterTunes' data folder (the last ten are kept). The iPod video also gets
covers (added to its ArtworkDB in new files) and videos. Eject the iPod before
unplugging it.

### Videos

Videos don't have to be in iTunes: add files or folders per device, and every
video in them (mp4, m4v, mov, mkv, avi, webm, ...) goes on the device, files
added to the folders later included:

```sh
bt sync videos add ~/Movies/TV ~/Downloads/clip.mkv
bt sync videos add --as home ~/Movies/Holidays     # movie, tv, music-video or home
bt sync videos list                                # what each video was taken to be
bt sync videos remove ~/Downloads/clip.mkv
```

or press `v` in the full-screen view (its Videos tab lists them; space takes
one off, `t` sets what the videos in it are). Videos in a chosen iTunes
playlist go on the device too.

What a video is, and its titles, come from the kind you gave its folder, then
the file's tags (as iTunes writes them), then its name. Release names are
understood: `Some.Show.S01E08.The.Episode.1080p.BluRay.mp4` is episode 8
of season 1 of "Some Show", titled "The Episode", and goes under TV Shows,
grouped by show and season; a name without an episode number is a movie
(`Some.Film.2019.1080p.mkv` is "Some Film", 2019). A show missing from the
name is taken from the folder (skipping "Season 1" folders).

Each video is checked with `ffprobe` and made into what the device plays.
One that already fits is only rewrapped as `.m4v` (fast, no quality loss);
anything else (HEVC, AV1, MKV, too large, ...) is re-encoded to H.264 with
AAC stereo:

| Device | Plays |
|---|---|
| iPod touch 1G, iPhone, iPhone 3G/3GS, iPod video | 640x480, H.264 Baseline 3.0 |
| iPhone 4, iPod touch 4, iPad 1 | 1280x720, H.264 Main 3.1 |
| iPhone 4S, iPad 2 and later | 1920x1080, H.264 High 4.1 |

Results are cached like converted songs. On iOS 5 and later a frame from the
video becomes its picture. This needs ffmpeg.

### Photos and voice memos

Both go over the device's file service (AFC), with no jailbreak.

- **Export** copies the Camera Roll (`DCIM`) as it is, originals with
  their dates, into the folder given; files already there are skipped.
- **Import into the Camera Roll.** iOS has no way for a computer to add to
  the Camera Roll; iTunes can only sync photos into read-only albums. So
  betterTunes puts the files into a new `DCIM` folder with the names the
  camera would give them (moving its counter past them), removes the
  device's photo database (`PhotoData/Photos.sqlite`) and restarts the
  device, which rebuilds the database from `DCIM`. Open Photos once it's
  back. What only the database knew is forgotten: albums made on the device
  and edits. The photos themselves stay.
- **Moving a synced album** (photos synced from a computer, say from
  before the phone was erased) does the same with the album's photos. They
  are first copied to the computer (kept in `backups/` in betterTunes' data
  folder), and the synced copies are deleted only once the rebuilt Camera
  Roll has them all.
- **Voice memos** are `.m4a` files in `Recordings`, listed in Voice
  Memos' database (`Recordings.db`). Export names them by date and label
  and dates the files; recordings missing from the database are exported
  too. Import copies the files over and adds them to the database, labelled
  with their file names (an exported memo keeps its label, `--label` sets
  one) and dated by their names ("20240501 183000.m4a", as the device names
  recordings) or modification times. A recording that's on the device but
  missing from the list is listed again rather than copied twice, so
  importing a memo's copy from the iTunes library brings back one Voice
  Memos lost. Delete removes the file and its entry. Close Voice Memos on
  the device first.

### Apps

Through the device's own installer service, as iTunes and
`ideviceinstaller` do, and its app-container service ("house arrest"):

- **Install** copies the .ipa to `PublicStaging` and has the device install
  it. Apps must be signed for the device, or the device jailbroken with
  AppSync.
- **IPA backups.** iOS 6 and older pack an installed app into an .ipa
  themselves. From iOS 7 the device no longer gives apps out; with a
  jailbreak's afc2 (whole-filesystem access), betterTunes zips the app's
  bundle into an .ipa instead. App Store apps stay encrypted: they
  reinstall on devices signed in with the same Apple ID.
- **Data backups** copy the app's container (Documents and Library, without
  caches) into `NAME (ID) data`. Since iOS 8.3 the device only opens the
  containers of apps that share files with the computer (and only their
  Documents) or, with a jailbreak, through afc2. **Restore** copies such a
  folder back, replacing files of the same name.

### Bringing changes back

`bt pull` turns what changed on a device into an AppleScript for iTunes. Where
iTunes is installed it runs it (after asking); elsewhere it saves it for the
Mac that has iTunes. The script sets values rather than adding to them, so
running it twice is harmless.

- **iPhones:** a phone can't edit a playlist that came from iTunes; it makes a
  new one with the same name, which iTunes imports as "Name 1". betterTunes adds
  those songs to the original playlist and deletes the copies. Songs are only
  ever added, never removed, and playlists the phone got from iTunes are left
  as iTunes has them. Play counts, skips, ratings and last played dates come
  from the phone's music database; betterTunes remembers what it read, so
  pulling twice doesn't count plays twice.
- **iPod touch 1G and classic iPods:** play counts, skips, ratings and last
  played dates, and On-The-Go playlists (as "On-The-Go 1", ...).

Play statistics wait in a pending list until iTunes shows them, and a sync
saves them before it changes the device.

### Old firmware and other Macs

- iOS 6 and older hang up on a TLS 1.2 greeting, so betterTunes speaks TLS
  1.0 to them (and SSL 3 to iPhone OS 1.x).
- A device that was erased no longer trusts the pairing usbmuxd kept from
  before; `bt pair` pairs it again with betterTunes' own record (unlock it
  first), which is then used in place of usbmuxd's.

### Devices current macOS ignores

macOS no longer recognises iPhone OS 1.x devices. betterTunes then talks to them
over USB itself (shown as "USB (direct)"): it switches the device to its usbmux
configuration and speaks the protocol, then pairs with the device and opens an
encrypted session using the old SSL 3/TLS 1.0 the firmware knows.

## Roadmap

Next:

1. Photos synced automatically when a device is plugged in
2. First runs on iPhones on iOS 8 and on classic iPods
3. iPod classic and later nanos (signed databases)
4. Running on the High Sierra Mac and on Linux (builds, untested so far)
5. `bt device`: what's on a device compared with the library, and device
   details like 3uTools or iMazing show (battery, storage, firmware)
6. Voice memos and podcasts synced into their own places rather than as songs
7. Navidrome: play counts and ratings from devices sent back to the server,
   covers from the server
8. Faster USB transfers

Planned:

- Apps in the full-screen view; whole-device backups (as iTunes makes them)
  for app data on iOS 8.3 and later without a jailbreak
- A file manager over AFC (and AFC2 on jailbroken devices)
- A desktop app on top of `core`

Later, maybe: devices beyond Apple's, such as Pocket PCs and Nokia and Sony
Ericsson phones.

## Project layout

- `crates/core`: library readers (`itl.rs`, `musicdb.rs` and `chunks.rs`
  document the reverse-engineered formats; `subsonic.rs` reads Navidrome), selection and planning (`sync.rs`),
  the iPod database and its signature (`itunesdb.rs`, `hash58.rs`), cover art
  (`artwork.rs`), the iPhone sync operations and signature (`atc.rs`,
  `grappa.rs`), conversion, device profiles, and `pull.rs`
- `crates/device`: usbmuxd client, usbmux over USB for devices the system
  ignores (`usb.rs`), lockdown sessions and pairing, file access (AFC),
  notifications, the iPhone sync service (`atc.rs`), classic iPod detection,
  the relay that serves devices to another computer (`relay.rs`), and the
  installer and app-container services (`apps.rs`)
- `crates/cli`: the `bt` command, the full-screen view (`tui.rs`) and syncing:
  `push.rs` (iPod touch 1G), `phone.rs` (iOS 5+), `classic.rs` (classic iPods);
  photos and voice memos in `media.rs`, apps in `apps.rs`

## Testing

```sh
cargo test
```

Some tests need real data and are skipped by default; for example, checking the
`.itl` reader against iTunes' XML export of the same library:

```sh
BT_ITL=".../iTunes Library.itl" BT_XML=".../iTunes Library.xml" \
    cargo test -p bettertunes-core --test itl_vs_xml -- --ignored
```

## Credits

The iPod database layout, its hash58 signature and the sync handshake follow
[libgpod](https://github.com/gtkpod/libgpod). The iOS 5+ sync protocol and its
signature follow [rustunes](https://github.com/fbiba/rustunes).

## Licence

betterTunes is free software under the [GNU General Public License v3.0 or
later](LICENSE): you may use, study, change and share it, including selling
copies, as long as what you distribute, changed or not, stays under the same
licence with its source code available.

`crates/core/src/hash58.rs` contains tables and an algorithm from libgpod
under its BSD licence, and the iPhone sync code follows rustunes (MIT); see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
