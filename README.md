# betterTunes

THIS SOFTWARE IS ENTIRELY VIBECODED!!!

I NEVER WRITTEN A SINGLE CODE OF RUST

duh i cant even read it, looks scary

---

betterTunes is an open-source stand-in for iTunes on macOS and Linux. It
takes your music library (iTunes, Music.app or a Navidrome server) and syncs
it to iPods, iPhones and iPads, including old ones that today's macOS no
longer recognises, such as the first iPod touch on its original firmware. It
also moves photos, voice memos and apps on and off iOS devices, over USB or
Wi-Fi, with no jailbreak.

The library stays the master copy: betterTunes reads it, and what changes on a
device (play counts, ratings, playlist edits) goes back with `bt pull`.

## Status

| | Works | Tested on |
|---|---|---|
| **iPod touch 1G** (iPhone OS 1.x) | Full sync: songs, videos, playlists, cover art, clock; play counts and On-The-Go playlists back to iTunes. Also synced photo albums, contacts, calendars, Safari bookmarks, and full backup and restore | iPhone OS 1.1.2, photos and albums included |
| **iPhones, iPod touches** (iPhone OS 2.x–4.x) | Songs, videos, playlists and covers; unticked songs and playlists removed; play counts back with `bt pull`. The device must have been synced by iTunes or Finder once; betterTunes remembers what it needs from that, even if the device is wiped | iPhone OS 3.1.3, iOS 4.2.1: songs and videos play, with covers and subtitles |
| **iPhones, iPads** (iOS 5+) | Songs, playlists, covers, movies, TV shows, music videos; unticked songs and playlists removed; play counts, ratings and playlist edits back | iOS 6.1.3, 7.1.2, 8.4.1, 10.3.3 |
| **Classic iPods** (3G–5G, mini, early nano) | Sync onto the disk, keeping what's there; covers and videos on the iPod video; hi-res lossless made 16-bit | iPod 3G (firmware 2.3) over USB, with a database iTunes 12.8 wrote |
| **Photos** | Camera Roll off the device, automatically when it's connected if you like; photos into the Camera Roll; synced albums into the Camera Roll | iPhone OS 3.1.3, iOS 6.1.3, 8.4.1; off the device on iOS 4.2.1 |
| **Voice memos** | Copy off, add, delete | iPhone OS 3.1.3, iOS 6.1.3, 8.4.1 |
| **Apps** | List, install, remove; back up as .ipa and app data; put data back | iPhone OS 3.1.3, iOS 6.1.3, 8.4.1 |
| **Backups** | Whole device in iTunes' format (every iPhone OS version), and restore; or only some parts: apps, photos, memos, music the library lacks, jailbreak sources, packages and tweak preferences | Full backup and restore on iPhone OS 1.1.2 and iOS 4.2.1, full backup on iOS 9.3.6; parts on iOS 4.2.1 and 6.1.3 |
| **Wi-Fi** | Everything above, for devices on the same network (iOS 5 and later) | iOS 6.1.3, 8.4.1 |
| **Device info** | What iMazing shows: model, hardware IDs (ECID, die ID, board serials), phone and SIM, security and MDM, accessibility, storage by kind, battery wear; with afc2, the jailbreak's tool, packages and sources. `--raw` prints everything the device answers | iOS 4.2.1, 8.4.1 |

Not done yet:
- iPod classic and later nanos (signed databases).
- Synced photo albums on iPhone OS 2 and later: photos go into the Camera
  Roll there.

### Tested devices

What has been tried on real devices, and what's left to try.

| Device | Version | Jailbroken |
|---|---|---|
| iPod (3rd generation) | 2.3 | |
| iPod touch (1st generation) | 1.1.2 | no |
| iPhone 3G | 3.1.3, 4.2.1 | both |
| iPod touch (4th generation) | 4.2.1 | yes |
| iPhone 4S | 6.1.3 | yes |
| iPhone 4S | 7.1.2 | |
| iPhone 5 | 8.4.1 | yes |
| iPod touch (5th generation) | 8.4.1 | yes |
| iPad mini (1st generation) | 9.3.6 | yes |
| iPad Air | 10.3.3 | |

✅ works; 🟡 written to the device and read back, not yet looked at on its
screen; – not possible there; empty: not tested, or no record of it.

| | 1.1.2 | 3.1.3 | 4.2.1 | 6.1.3 | 8.4.1 | 9.3.6 | 10.3.3 |
|---|:-:|:-:|:-:|:-:|:-:|:-:|:-:|
| Songs and playlists | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Removing unticked songs | ✅ | ✅ | ✅ | | ✅ | ✅ | ✅ |
| Videos | ✅ | ✅ | ✅ | | ✅ | ✅ | ✅ |
| Podcasts, audiobooks | | | ✅ | | ✅ | 🟡 | |
| Ringtones | – | | ✅ | | ✅ | 🟡 | |
| Play counts back | ✅ | ✅ | ✅ | ✅ | | | |
| Photos off | – | ✅ | ✅ | ✅ | ✅ | ✅ | |
| Photos on | ✅ | ✅ | | ✅ | ✅ | ✅ | |
| New photos copied by `bt watch` | – | ✅ | ✅ | | ✅ | ✅ | |
| Voice memos | – | ✅ | 🟡 | ✅ | ✅ | – | |
| Books | – | | 🟡 | | ✅ | 🟡 | |
| Contacts, calendars, bookmarks | ✅ | ✅ | ✅ | | ✅ | 🟡 | |
| Home screen layout | – | ✅ | ✅ | | ✅ | 🟡 | |
| Files | | ✅ | ✅ | | ✅ | ✅ | |
| Device info, rename, clock | | ✅ | ✅ | | ✅ | ✅ | |
| Full backup | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | |
| Full restore | ✅ | ✅ | ✅ | 🟡 | | ✅ | |
| Backing up and restoring parts | | ✅ | ✅ | 🟡 | ✅ | ✅ | |
| Wi-Fi | – | – | – | ✅ | ✅ | | |
| Apps: install, back up, data | – | ✅ | | 🟡 | ✅ | ✅ | |
| Apps saved decrypted (jailbreak) | – | | | ✅ | ✅ | ✅ | |
| iOS settings, messages, calls, notes, passwords (jailbreak) | | | 🟡 | | 🟡 | 🟡 | |

- iPod (3rd generation): songs and playlists synced onto a disk with a
  database iTunes 12.8 wrote.
- iPad mini (1st generation) on 9.3.6: apps saved with their data, and
  passwords loaded back onto the device. Its afc2 stops at every restart;
  betterTunes starts it again over SSH. A full restore keeps the jailbreak.
- iPhone 4S on 7.1.2: songs and playlists.
- Photos onto iOS 4.2.1: they showed once its photo library was rebuilt by
  hand; betterTunes doing that itself hasn't been run on a device yet.
- iPod touch (5th generation): a device iTunes syncs automatically is
  refused, as it would replace its whole library.
- If Finder or iTunes also syncs a device automatically, it replaces what
  betterTunes put there with its own library. Turn that off for the device.

## Install

You need Rust (stable). Everything else is bundled: OpenSSL with the old TLS
that early firmware needs, SQLite and USB access. Converting songs uses
`afconvert` on macOS or `ffmpeg`; videos need `ffmpeg`.

```sh
cargo build --release
./target/release/bt --help
```

To build for an Intel Mac running macOS 10.13 or later (Apple Silicon needs
macOS 11):

```sh
rustup target add x86_64-apple-darwin
MACOSX_DEPLOYMENT_TARGET=10.13 cargo build --release --target x86_64-apple-darwin
```

## Getting started

1. **Choose the library.** By default betterTunes uses this computer's iTunes or
   Music library. Or:

   ```sh
   bt library /Volumes/OtherMac/Users/me/Music/iTunes     # another Mac's, mounted
   bt library --navidrome https://music.example.com --user me   # a Navidrome/Subsonic server
   ```

   Song paths in another Mac's library are mapped to the mount automatically.

2. **Connect the device** and check it shows up: `bt devices`. A first iPod
   touch has to be paired once with `bt pair`.

3. **Run `bt`** for the full-screen view, choose what goes on, and press Enter.

### The full-screen view

Tab moves between sections:

- **Music**: Playlists, Artists, Albums and Genres (← → switch between them)
- **Videos**: video files and folders added for this device
- **Podcasts & Voice Memos**: the device's voice memos, to copy off
- **Apps**: the device's apps, to back up, install or remove
- **Info**: what the device reports about itself

Anything saved from the view goes into `~/Documents/betterTunes/<device>/`.

| Key | |
|---|---|
| tab / shift-tab | next or previous section |
| ← → | switch list within Music, or Voice Memos / Podcasts |
| space | choose or unchoose |
| enter | sync |
| `/` | search |
| `c` / `C` | format: lossless, or AAC or MP3 at 320 to 128 kbps |
| `r` | also remove what other libraries put on the device (on/off) |
| `p` / `P` | convert now / bring device changes back |
| `v` / `t` | add a video file or folder / set what a folder's videos are |
| `e` | copy all voice memos off |
| `b` / `i` / `x` | back up app and data / install an .ipa / remove (press twice) |
| `R` | read the device again |
| `n` / `d` | rename the device / choose another device from a list |
| `q` | quit (choices are saved) |

The bar at the bottom shows the selection's size and whether it fits. A row
marked `[~]` gets songs through another choice.

## Commands

The full-screen view is a front end to these commands. `-d DEVICE` picks a
device (by UDID, the start of it, or its name), and `-l PATH` uses another
library for that one command.

```sh
# Library and devices
bt devices                         # what's connected, by USB or Wi-Fi
bt library [PATH | --navidrome URL --user NAME | --reset]
bt info                            # library summary
bt playlists [NAME] [--sort length]
bt pair                            # pair a device only betterTunes can reach

# Music and videos
bt sync select                     # choose, interactively
bt sync select -p "Road trip" --artist "Some Artist" --genre Trance
bt sync convert aac-256            # this device's format: lossless, aac-128 to -320, mp3-128 to -320
bt sync remove-others on           # also remove other libraries' songs (off by default)
bt sync videos add [--as tv] ~/Movies/TV
bt videos list | export DIR [ID ...] | remove ID ... [--undo]   # those on the device
bt ringtones list | add FILE ... | export DIR [NAME ...] | remove NAME ...   # any sound file
bt sync select --kind podcasts     # also audiobooks, voice-memos (into Voice Memos), ringtones
bt settings fast-transfers off     # if a device has trouble with faster copying (on by default)
bt sync plan [--tracks]            # what would go on, and whether it fits
bt sync run [--dry-run]
bt pull [--script FILE]            # device changes back into iTunes (or the server)
bt clones [--script FILE]          # find "Name 1" playlist copies in the library

# Photos and voice memos
bt photos list | export DIR [--album NAME] | import DIR | move-to-camera-roll NAME
bt photos sync FOLDER... | --clear # iPhone OS 1.x: synced albums, as iTunes does
bt photos auto FOLDER              # copy new photos there whenever it's connected
bt watch [--install]               # act when a device is connected (at login)
bt memos list | export DIR | import [--label TEXT] FILES | delete NAME

# Books, contacts, calendars, bookmarks
bt books list | add BOOK.epub DOC.pdf | remove NAME
bt contacts list | export FILE.vcf | add FILE.vcf
bt calendars list | export FILE.ics [--calendar NAME] | add FILE.ics [--calendar NAME]
bt bookmarks list | export FILE.html | add FILE.html [--folder NAME]

# Apps
bt apps list [--system]
bt apps install a.ipa b.ipa
bt apps uninstall NAME
bt apps backup DIR [NAME ...] [--data-only | --no-data]
bt apps restore-data NAME DIR
bt apps layout save FILE | load FILE | copy --from UDID   # home screen pages, dock, folders
bt apps decrypt A.ipa B.ipa [--out DIR]   # App Store apps, for a device with another Apple ID
bt apps dump DIR [NAME ...] [--only original|decrypted|clutch] [--data] [--delete] [--again]
                                   # IPAs made on the device: original + decrypted (SSH)
bt store login | logout | account       # an Apple ID, through ipatool
bt store purchases [FILTER]             # every app it owns, delisted ones too
bt store search TERM [--country us]
bt store versions APP
bt store get APP ... [--version ID] [--device UDID] [--install]
bt ipas list [FILTER]                   # IPAs here: downloads, dumps, folders added
bt ipas add FILE|FOLDER ... | forget FOLDER
bt ipas install NAME|A.ipa ... [--decrypted]   # the newest version the device runs
bt apps archived DIR|A.ipa ...     # which ones the iPhoneOS Obscura collection lacks

# Backups
bt backup [PART ...]               # everything, or full, apps, app-data, photos, memos,
                                   # music, media, jailbreak, settings, layout, contacts,
                                   # calendars, bookmarks, messages, calls, notes, passwords
bt restore DIR [PART ...]          # put a `bt backup` folder on a device, parts chosen
                                   # (everything: after a new jailbreak, or on another device)
bt transfer --from OLD --to NEW [PART ...]   # move to a new phone, apps decrypted on the way
                                   # (or sources, packages, prefs); asks when none given
bt device full-backup [--into DIR] [--full]
bt device full-restore [--from DIR] [--source UDID]   # asks about a backup first
bt jailbreak list [--all]
bt jailbreak backup DIR [--only sources,packages,prefs] [--packages ...] [--prefs ...]
bt jailbreak restore DIR [--ssh]   # --ssh: install now with dpkg and respring (tethered)
bt jailbreak setup [DIR|FILE.deb|FILE.tar ...]   # OpenSSH, afc2, AppSync Unified; no network needed
bt jailbreak ssh [COMMAND]         # a root shell or command over USB
bt jailbreak settings save DIR | load DIR [--only general,sounds,...]   # move settings to a new phone

# Files
bt files ls [-R] [PATH]            # --root: whole filesystem (afc2); --app ID: an app's files
bt files get PATH ... [--to DIR]
bt files put FILE ... --to DIR
bt files mkdir PATH | mv FROM TO | rm PATH ...

# The device
bt device info [--quick | --raw]
bt device wifi [on|off]
bt device rename "New name"
bt device set-clock
bt device restart [--yes]          # Cydia installs what's in its AutoInstall folder as it starts
bt device backup                   # its music and database
bt device erase-music              # asks about a backup first
```

### Devices plugged into another computer

`USBMUXD_SOCKET_ADDRESS` points betterTunes at another computer's usbmuxd,
forwarded over SSH:

```sh
ssh -f -N -L /tmp/other.sock:/var/run/usbmuxd other-mac
USBMUXD_SOCKET_ADDRESS=/tmp/other.sock bt devices
```

Current macOS's usbmuxd ignores iPhone OS 1.x devices. In that case, run
betterTunes on the other computer as the relay: it serves those devices along
with the system's.

```sh
other-mac$ bt serve-usb /tmp/bt-relay.sock
ssh -f -N -L /tmp/other.sock:/tmp/bt-relay.sock other-mac
```

## How it works

### Libraries

- **iTunes and Music.app.** betterTunes reads `iTunes Library.itl` (iTunes
  10–12.8), Music.app's `Library.musicdb` and iTunes XML exports directly. The
  formats are documented in `itl.rs`, `musicdb.rs` and `chunks.rs`.
- **Navidrome / Subsonic.** Songs, playlists, play counts and ratings come
  through the Subsonic API. A song is downloaded only when a sync needs it, then
  kept in the cache. The password is asked for once and not stored: only the
  API's salted token is kept, in a file only you can read. `bt library --reset`
  forgets it.
  - Covers come from the server when a song's file has none built in. They're
    downloaded with the songs and kept next to them.
  - `bt pull` sends what changed on a device back to the server: each new
    play as a scrobble (at the time of the last play), ratings, and songs
    added to playlists or new playlists made on the device. Skips have
    nowhere to go in the Subsonic API.

Each device has its own profile: what to sync and how to convert it.
Playlists are remembered by ID, so renaming one doesn't lose it. Formats the
devices can't play are always converted: FLAC to Apple Lossless, Ogg to AAC.
A Navidrome server converts songs itself if it's set up to, so only the small
files are downloaded (`bt settings server-conversion off` converts here
instead). Changing the format doesn't replace songs already on a device. Profiles and pairing
records live in `~/Library/Application Support/betterTunes`
(`~/.local/share/bettertunes` on Linux), and converted files in
`~/Library/Caches/betterTunes` (`~/.cache/bettertunes`).

### iPod touch 1G

betterTunes copies songs into `iTunes_Control/Music`, renders every cover in
the five sizes the device wants, and writes an iTunesDB in the iTunes 7.4
layout. The database is signed with the "hash58" signature that iPhone OS 1.x
checks. Songs and covers already on the device are kept, so later syncs copy
only what changed. Symbols the device's fonts lack (✮ ☁ ☾, emoji) are swapped
for look-alikes on the device only. The device's clock is set as iTunes
would.

Photos go on as iTunes 7 put them, since the device has no camera or Camera
Roll: `bt photos sync` renders each photo in the four sizes the device asks
for (640x480 and 160x120 whole, 79x79 and 55x55 cropped) into
`Photos/Thumbs`, listed with their albums in `Photos/Photo Database`. Each
folder given becomes an album. Backups use the device's older backup
service (see Backups).

Current macOS doesn't recognise this device at all. betterTunes then drives it
over USB itself ("USB (direct)"): it switches it to its usbmux configuration,
pairs, and opens an SSL 3 / TLS 1.0 session.

### iPhones and iPads (iOS 5 and later)

betterTunes needs no jailbreak and installs nothing on the device. It speaks
the device's own sync service (`com.apple.atc`), as iTunes and Finder do:

1. It copies the device's music database and works out what's missing.
2. It sends the changes as a signed operation file.
3. The device asks for the songs, videos and covers it needs, and gets them.

Some details:

- **Songs another library put there.** A chosen song the phone already has
  as iTunes' copy (same title, artist and album, length within 2 seconds)
  isn't sent again: that copy is used, and its plays count for the
  library's song. iTunes' playlist of the same name is updated rather than
  duplicated. The same goes for iPhone OS 2.x–4.x.
- **What a sync changes.** Chosen songs and playlists are added or updated.
  This library's songs and playlists that aren't chosen (unticked) are
  removed, as iTunes does. Those another library put there stay, unless
  `remove-others` is on.
  Songs bought or made on the device, its main list and built-in playlists
  are never touched.
- **Videos.** They're described with the keys iTunes 12.8 uses, so TV
  episodes appear under their show and season.
- **Long uploads.** Files are staged before the session starts, because the
  device gives up on a quiet session. Files that an interrupted sync missed
  are sent next time.
- **Devices iTunes manages itself.** If "Manually manage music" is off for
  the device in iTunes (it reports `ManualSync = false`), betterTunes refuses
  to sync it, before changing anything. Syncing such an iPod touch on iOS
  8.4.1 made it erase all its music. Turn on "Manually manage music" in
  iTunes (or Finder) and sync there once first.
- **A copy of the database first.** Before each sync, the device's music
  database is copied into betterTunes' backups (the last ten are kept), so
  what was on it can be seen whatever happens.
- **Library identity.** betterTunes keeps the identity of the library that
  last synced the device, so the songs already there stay. Turn off syncing
  for the device in iTunes afterwards. Otherwise iTunes sees the device has
  moved on and sends its whole library again.
- **Play counts.** The device's "played since last sync" counters are saved
  for `bt pull` before the session starts.
- **Database layouts.** Older iOS versions store the music database
  differently. On iOS 5 and 6, songs and playlists are keyed by the
  library's own IDs, with no sync IDs. Up to iOS 7, playlists have no sync
  IDs and keep their members as a packed list. betterTunes reads all of
  these.

The protocol and its signature come from the
[rustunes](https://github.com/fbiba/rustunes) project. Before a first sync on
a new iOS version, try `bt sync run --dry-run`, then a small playlist.

### iPhones and iPod touches on iPhone OS 2.x–4.x

These have no sync service: like the first iPod touch, the computer writes
the music database to the device. But the database is in a newer form:

- **`iTunesCDB`:** an iTunesDB whose body is zlib-compressed, signed with
  "hash72". betterTunes updates the device's own copy in place, so its
  header and built-in smart playlists stay.
- **`iTunes Library.itlp`** (3.x and later): SQLite databases, which the
  music player reads. They're made the way iTunes makes them: in iTunes'
  layout, then put through SQL the device hands out
  (`SQLMusicLibraryPostProcessCommands`). On first opening them, the device
  upgrades them to its own layout.

hash72 is AES over the file's SHA-1, with a key and IV that differ per
device. The IV can't be worked out from the device's identifiers, but it can
be recovered from any file iTunes signed for it. So a device has to be synced
by iTunes once (an empty sync will do; Finder on macOS 13 still does it for
iOS 4.2.1) before betterTunes can sync it. What was recovered is kept in
betterTunes' data folder (`signing/UDID.plist`) with an empty copy of the
database, so the device can be wiped and synced again without iTunes. On
another computer, copy that file there too.

- **Covers** go into the device's ArtworkDB. When every song on the device
  is chosen it's written afresh; otherwise the new songs' covers are added
  to it, and the covers of songs another library put there stay.
- **Play counts** since the last sync are read from `Dynamic.itdb` for
  `bt pull`, then start afresh, as after an iTunes sync.

### Classic iPods

A classic iPod is a disk. Mount it (turn on disk use in iTunes once) and
betterTunes finds it under `/Volumes` or `/media`.

- **What stays.** Everything already on the iPod is kept byte for byte, and
  new songs are added to the same database. Songs already there are matched
  by ID or by their tags, so they aren't copied twice.
- **Backups.** The old iTunesDB and ArtworkDB are backed up first (the last
  ten are kept).
- **Covers and videos.** The iPod video also gets them.
- **Hi-res lossless.** Classic iPods skip or stutter on Apple Lossless,
  WAV and AIFF above CD quality. Anything above 16-bit or 44.1 kHz is
  converted to 16-bit 44.1 kHz Apple Lossless, whatever the conversion
  setting. Bit depth and rate come from the file's header.

### Videos

Videos don't have to be in iTunes. Add files or folders per device, and new
files in those folders are picked up on later syncs. What a video is comes
from the kind you gave its folder, then its tags, then its file name:

- `Some.Show.S01E08.The.Episode.1080p.mp4` is episode 8 of season 1 of
  "Some Show".
- `Some.Film.2019.mkv` is the movie "Some Film" (2019).

A video that the device can already play is only rewrapped as `.m4v`.
Anything else is re-encoded to H.264 and AAC at the device's limit:

| Device | Plays |
|---|---|
| iPod touch 1G, iPhone, 3G/3GS, iPod video | 640x480, H.264 Baseline 3.0 |
| iPhone 4, iPod touch 4, iPad 1 | 1280x720, H.264 Main 3.1 |
| iPhone 4S, iPad 2 and later | 1920x1080, H.264 High 4.1 |

Subtitles go in as tracks the Videos app offers (its speech bubble
button):

- **Inside the video.** Text subtitles (SubRip, ASS, WebVTT, as in most
  `.mkv` files) keep their language and name. Picture subtitles (Blu-ray
  PGS, DVD VobSub) can't become text and are left out.
- **Beside it.** Files named after the video (`Show.S01E01.srt`,
  `Show.S01E01.pl.srt`), and files in a `Subs`, `Subtitles` or `Napisy`
  folder next to it: in a subfolder named after the video, or loose when
  it's the only video in its folder (`Subs/English.srt`,
  `Subs/SDH.eng.HI.srt`). SubRip, ASS, WebVTT, and MicroDVD or MPL2 in
  `.txt` or `.sub` files.
- **Languages** come from the file name (`pl`, `eng`, `English`, `Polski`).
  Files that aren't UTF-8 are read in their language's usual code page
  (cp1250 for Polish, cp1251 for Russian, and so on).
- Adding or changing a subtitle file later rewraps the converted copy;
  the video isn't encoded again.

### Photos and voice memos

Both go over the device's file service (AFC).

- **Export.** The Camera Roll is copied off as it is, originals with their
  dates. Files already copied are skipped.
- **Automatically.** `bt photos auto FOLDER` picks a folder for a device,
  and `bt watch` copies its new photos there each time it's connected (on
  USB or Wi-Fi). `bt watch --install` starts the watcher at login: a launch
  agent on macOS, logging to `~/Library/Logs/betterTunes-watch.log`, or a
  systemd user service on Linux.
- **Import into the Camera Roll.** iOS has no official way for a computer to
  add to the Camera Roll; iTunes can only add read-only albums.
  1. betterTunes adds the files to `DCIM` under camera-style names.
  2. It removes the photo database.
  3. It restarts the device, which rebuilds the database from `DCIM`.

  Albums made on the device and edits are lost; the photos stay. Moving a
  synced album works the same way, and the album is backed up to the computer
  first.

  iPhone OS 2 and 3 have no photo database: the Camera Roll is the files in
  `DCIM`. Imported photos go into the camera's folder, its file counter
  (`DCIM/.MISC/Info.plist`) is moved past them, and they show the next time
  Photos opens, with no restart. iOS 4 does have one, and is restarted: it
  makes a new one when Photos is opened. Moving synced albums isn't possible there:
  iTunes put only thumbnails of them on the device.
- **Voice memos.** They're `.m4a` files plus Voice Memos' database. Export
  names them by date and label. It also finds recordings that the database
  lost track of, and importing such a recording puts it back in the list.

### Apps

Apps go through the device's installer and app-container services, as
`ideviceinstaller` does.

- **Install.** Apps must be signed for the device, or the device needs
  AppSync.
- **IPA backups.** iOS 6 and older package installed apps themselves. Later
  versions need a jailbreak with afc2. App Store apps stay encrypted to their
  Apple ID.
- **Data backups.** These copy Documents and Library without caches. From
  iOS 8.3 the device opens only the containers of apps that share files,
  unless it has afc2.

### Files

`bt files` browses the device's files over AFC: `ls [-R]`, `get`, `put`,
`mkdir`, `mv` and `rm` (which asks first). It opens the media area (what
iTunes shows as the device's disk: `DCIM`, `iTunes_Control`, `Books`, ...)
by default, the whole filesystem with `--root` (a jailbreak's afc2), or an
app's files with `--app ID` (by bundle ID or name). Paths start at the top
of the place opened and can't climb out of an app's folder.

### Moving to a new phone

`bt transfer --from OLD --to NEW` does what restoring an iPhone from
another one's backup does in iTunes, but you choose what goes (a list to
tick, apps one by one), the phones can be on any firmware, and the
jailbreak comes along. With both phones connected, it copies the chosen
parts off the old one into a folder (kept afterwards), then puts them on
the new one in an order where each has what it needs:

1. **jailbreak**: sources, tweaks and their preferences (AppSync first,
   so apps from the other phone install). Over SSH packages install with
   dpkg and the phone resprings: a tethered phone is never restarted.
2. **apps** and their data. App Store apps are decrypted on the old phone
   on the way (see `bt apps decrypt`), so they open with another Apple ID.
3. **photos**, **memos**, **contacts**, **calendars** and **bookmarks**,
   added to what the new phone has; **music** that was only on the old
   phone joins the new one's sync (`bt sync run` puts it on).
4. **messages** (with attachments), **calls** (call history) and
   **notes**: these replace the new phone's, which are saved first.
5. **passwords**: Wi-Fi, Mail and accounts, apps' logins, from the
   keychain. A helper asks the keychain service on each phone (its file is
   encrypted to the phone), signed with `ldid` for just the groups needed.
   Items meant for one device only stay. The copy is unencrypted, so
   `bt transfer` deletes it at the end; `bt backup passwords` keeps it,
   readable only by you.
6. **settings**: iOS settings and known Wi-Fi networks (`bt jailbreak
   settings`), the new phone's own saved first.
7. **layout**: the home screen, last, once the apps are there.

`bt restore DIR` is the second half alone, for a folder made earlier with
`bt backup` (the old phone needn't be there then, but App Store apps that
are encrypted all through won't open on a phone with another Apple ID).

### Everything into one folder, and back

`bt backup everything --into DIR` saves the whole device into one folder
on disk; `bt restore DIR everything` puts it back. That's for changing
the jailbreak on the same device (say, from a tethered one to an
untethered one on the same iOS version: restore iOS, jailbreak, then
`bt restore`), or moving to another device, Wi-Fi model or cellular. It
moves what iTunes can't: apps from outside the App Store (sideloaded,
Veteris), the jailbreak's sources, tweaks and their settings.

Everything is the full backup (kept in the folder), apps, the media
folder, the jailbreak and passwords, put back in this order:

1. **jailbreak**: the old jailbreak's packages that the new one hasn't
   got, over SSH. The new jailbreak's own packages (its untether among
   them) stay as they are.
2. **apps**, so that their data has somewhere to go.
3. **full**: settings, app data, messages, the Camera Roll. The backup's
   settings are used, and what it doesn't have in the areas it restores is
   removed. It's the device's own restore, the one iTunes uses for a
   backup from another model. The device restarts.
4. **media**: the media folder (music and its database, videos, books,
   synced photos), only onto the same iOS build. Onto the device it came
   from it goes back as it was. Another device won't play songs whose
   database entries the first device signed (each one is shown, then
   skipped), so there the books and photos go back as they were, and the
   music, videos and podcasts are synced from the copy (iOS 5 and later),
   with their play counts, ratings, covers and playlists, for the new
   device to sign. Songs an earlier raw copy put there are sent again.
   Other versions get their music by syncing it from a library.
5. **passwords**, after the restart, since the full backup replaced the
   keychain.

Then the device restarts once more, to load the music database. With a
tethered jailbreak, `--no-restart` never restarts it: you restart it at
the end, then put passwords back with `bt restore DIR passwords`.

### Backups

On a Mac, each full backup is made twice: by betterTunes, and right
after by Apple's own tool, the one Finder and iTunes run, into Finder's
backups (`~/Library/Application Support/MobileSync/Backup`). If
betterTunes' backup ever had a fault, Finder can still restore Apple's.
Apple's tool updates the one backup Finder keeps of the device, so the
one there before is kept beside it first (the last two; on APFS that
takes no extra room). macOS lets only apps with Full Disk Access write
there: give it to Terminal, or to the betterTunes app, in System
Settings > Privacy & Security. `bt settings apple-backup off` turns this
off.

`bt backup` saves the parts you pick into one folder, by default under
betterTunes' data folder in `backups/<udid>/<time>`:

- **full** is what iTunes backs up: settings, app data, messages, call
  history, photos and so on, through the device's own backup service
  (mobilebackup2 on iPhone OS 4 and later). It's written in iTunes' layout,
  one folder per device, and later runs update it rather than starting
  over (`--fresh` starts over). iTunes or Finder can restore it, and `bt
  device full-restore` puts it back, asking whether to back the device up
  first (`--apps-only`: just the App Store apps' data; the device keeps its
  settings, such as Wi-Fi, unless `--settings` is given). What the backup
  doesn't have is removed from the areas it restores, as the device's own
  newer database logs would otherwise be read over the backup's databases
  (`--keep-others` keeps them anyway). A device with a backup password set makes encrypted backups.
  Before iPhone OS 4 the older mobilebackup service is used, in iTunes 7
  and 8's layout: the device sends everything each time (on 1.x a few
  hundred KB of settings, contacts, calendars, messages and keychain), with
  a manifest it signs, and a restore sends the files and that manifest
  back.
- **apps**, **app-data**, **photos** and **memos** are what `bt apps
  backup`, `bt photos export` and `bt memos export` save.
- **media** copies the media folder as it is (resuming where an earlier
  run stopped); see above.
- **music** copies only the songs the library doesn't have (matched by the
  library's IDs, then by name, artist, album and length), as "Artist -
  Title" files. `bt device backup` still copies all of `iTunes_Control`.
- **jailbreak** needs afc2. It saves the package managers' sources (Cydia,
  Sileo, Zebra, Installer, any apt list) with a `repos.txt` of every
  repository, the installed packages as .deb files, and non-Apple
  preference files. You pick packages and preferences from a list, or with
  `--packages` and `--prefs`. Packages that belong to the jailbreak itself
  are listed but not ticked. Each package is the downloaded .deb when the
  package manager kept the same version, or else packed again from the
  installed files, like `dpkg-repack`. AFC doesn't report permissions, so
  those are guessed: programs, scripts and libraries get 0755.

`bt jailbreak restore` adds the backup's repositories that the device's
lists lack, copies preferences back, and puts packages in Cydia's
AutoInstall folder, which Cydia installs from when the device starts. Then
it restarts the device. Cydia 1.1 keeps its sources in its preferences
(`CydiaSources`) and writes `sources.list` from there, so both are merged;
close Cydia first.

A device with a tethered jailbreak doesn't come back from a restart on its
own. `bt jailbreak restore --ssh` installs the packages right away with
dpkg over SSH (OpenSSH on the device, reached over USB with no network) and
resprings instead. `bt jailbreak setup` installs afc2 and AppSync Unified
the same way, from a jailbreak backup or .deb files; where lockdownd no
longer starts services the old way (iOS 6 put on newer hardware), it makes
afc2 an XPC service like afc. The root password is asked by ssh (or taken
from `BT_SSH_PASSWORD`).

A device that has no SSH yet gets OpenSSH (and OpenSSL) first, with no
network, as Legacy-iOS-Kit does it. The packages go into Cydia's AutoInstall
folder, and Cydia installs them as the device starts. With afc2, bt copies
them there and restarts the device, twice if launchd only starts sshd the
second time. Without afc2 either (iPhone OS 2 and 3), bt backs the device up,
adds the packages to that backup and restores it, so the device's data stays as
it was. The device checks a backup only against the SHA-1 hashes in its manifest, which bt
recomputes. That way has worked once, on an iPhone 3G with iPhone OS 3.1.3; three later tries
on the same phone put nothing on it, and why isn't known yet. The OpenSSH packages come from what you name (a .deb, a backup
folder, or a .tar of .debs) or, by default, from Legacy-iOS-Kit's
`resources/jailbreak/sshdeb.tar`. From iOS 4 on, a device with neither SSH nor
afc2 has to get one of them from Cydia first. `bt device restart` restarts a
device. Before iOS 4 that only works on a jailbroken device with OpenSSH, and
it goes over SSH. On such devices, when the installation service
doesn't start, `bt apps install` and `restore-data` use SSH too: IPA
Installer Console (`installipa`) installs, and data goes into the app's
folder.

`bt store` brings back the App Store part of iTunes: it lists the apps an
Apple ID owns, searches the store, and downloads apps as IPAs. With
`--device` it gets the newest version that device runs: the store doesn't
say what a version needs, so it downloads a few to find out. An app only
opens on a device where the Apple ID that got it is signed in. Free apps can
be added to the account; paid ones have to be bought in the App Store first.
It needs [ipatool](https://github.com/majd/ipatool) (`brew install
ipatool`), which keeps the login, password included, in the keychain until
`bt store logout`. `bt tui` has the same under App Store. Signing in to
Apple's servers and installing from there are not tested yet.

`bt ipas` lists every IPA on this computer: downloads, dumps (`bt apps dump`
adds its folder by itself) and folders you add, which stay where they are.

`bt videos remove` marks videos to come off at the next sync, also ones that
were taken off the `bt sync videos` list earlier, which otherwise stay on the
device. `bt ringtones add` makes a ringtone from the first 40 seconds of any
sound file (with ffmpeg). Neither is tested on a device yet.

`bt apps layout` saves, loads or copies the home screen layout through
SpringBoard's service, as iTunes arranges it, leaving out apps the device
doesn't have. The layout it had is saved first. When that service doesn't
start, the layout file is written over SSH and SpringBoard restarted.

`bt jailbreak settings` moves a phone's own settings to another one, with
no backup restore: language, region and keyboards, auto-lock, sounds,
accessibility, learned words and text shortcuts, notifications, wallpapers
(redrawn for the other screen's size), and Apple apps' settings (Safari,
Messages, alarms, Weather and Stocks lists, ...). `save` reads them through
afc2; `load` saves the other phone's first, then puts them in over SSH and
resprings. Passwords (Wi-Fi, Mail) aren't among them: the keychain is
locked to the phone, so the `passwords` part of `bt backup`, `bt restore`
and `bt transfer` moves them one by one over SSH.

App Store apps are encrypted for the Apple ID that bought them. Copied to
another device (with AppSync), they quit as soon as they open, because
that device has no key for them. `bt apps decrypt` makes IPA backups of them
open anywhere. Where only some slices are encrypted (often armv7s beside a
plain armv7, which newer phones pick), the encrypted ones are dropped,
with no device needed. Otherwise it needs the jailbroken device where the
app still opens, with SSH: a small helper copied there starts the app
paused and reads its code back already decrypted. The new IPA is signed
with `ldid` when it's installed here. Only 32-bit apps are handled.

`bt apps dump DIR` archives the apps on a jailbroken device over SSH (through
USB, no `iproxy` needed; put the root password in `BT_SSH_PASSWORD` so you
aren't asked for each app). Each app is saved twice:

- `DIR/original`: as installed, still encrypted, packed by ipainstaller. Big
  apps are copied file by file and packed on this computer, because packing
  them can freeze a device with little memory. **It holds your Apple ID
  details: don't share it.**
- `DIR/decrypted`: opens with any Apple ID (with AppSync). On iOS 8 to 10 bt's
  own helper decrypts the app, its frameworks and its extensions without
  starting any of them; on other versions Clutch does it. Apple Watch parts may
  stay encrypted. An app that was installed decrypted (from an IPA dumped
  before) has nothing to decrypt, so its original is saved here too; Clutch
  says it can't find such an app.

On iPhone OS 3 and 4 bt needs neither tool, which is as well: their builds are
armv7, and the iPhone 3G and iPod touch 2G are armv6. Originals are always
copied file by file, and bt's armv6 helper starts each app paused and reads its
executable back decrypted. The decrypted IPA then holds the slice the device
ran (armv6 on those), which opens on every 32-bit device. Apps that are armv7
only don't install on an armv6 device in the first place.

A device with no SSH yet gets it from `bt jailbreak setup` (see Jailbreak), with no
network needed.

`--data` also saves each app's data, as a tar file in `DIR/data`. `--delete`
removes each app from the device once both its IPAs are saved and read back
without errors. Every IPA gets a line in `DIR/manifest.tsv` with the device, iOS
version, tool and MD5. Run it again to fetch only new and updated apps, or to
carry on after the device restarted. Name apps to do them first, in that order.
`bt backup dumps` does the same into the backup folder.

ipainstaller and Clutch don't come with betterTunes: they're taken from a folder
laid out like Legacy-iOS-Kit's `resources/appdump` (`--tools`,
`$BT_APPDUMP_DIR`, `appdump` in betterTunes' data folder, or
`~/Legacy-iOS-Kit/resources/appdump`).

`bt apps archived DIR` compares IPAs with the iPhoneOS Obscura collection's public
file list on archive.org and says which it lacks, which are still encrypted and
which hold account details. It uploads nothing.

### Bringing changes back

`bt pull` writes an AppleScript for iTunes. It runs the script where iTunes is
installed (after asking), or saves it for the Mac that has iTunes. The
script sets values rather than adding to them, and betterTunes remembers what
it already read, so running it twice is harmless.

- **iPhones.** A phone can't edit a playlist that iTunes put there, so it
  makes a copy that iTunes imports as "Name 1". `bt pull` adds those songs to
  the original playlist and deletes the copy.
- **All devices.** Play counts, skips, ratings and last-played dates come
  back, plus On-The-Go playlists from iPods.

### Wi-Fi

Turn it on once with the device on USB: `bt device wifi on`, which is what
iTunes' "Sync with this device over Wi-Fi" does. That also saves a pairing
record and the device's Wi-Fi address. After that, every command finds the
device on the same network when it's awake or charging.

- **Devices the system's usbmuxd paired.** usbmuxd lists them as on Wi-Fi.
- **Others** (paired by betterTunes, or on Linux). betterTunes reaches them
  itself and lists them as "Wi-Fi (direct)":
  1. It finds them by Bonjour: `_apple-mobdev2._tcp`, or
     `_apple-mobdev._tcp` on iOS 5 and 6.
  2. It connects to lockdown over TCP and opens a TLS session.
  3. It answers the device's heartbeat, as usbmuxd would.

USB is used when a device is on both.

### Old firmware

- Firmware before iOS 10 hangs up on a TLS 1.2 greeting (seen on iOS 6 and
  7), so betterTunes speaks TLS 1.0 to it, and SSL 3 to iPhone OS 1.x.
- An erased device no longer trusts its old pairing. `bt pair` pairs it again
  (unlock it first).

## Roadmap

Next:

1. The gaps in [the tested devices](#tested-devices), and iPhone OS 2.x
2. iPod classic and later nanos (signed databases)
3. Linux and older macOS, tested
4. What's on a device compared with the library

Later: a desktop app on top of `core`. After 1.0, maybe non-Apple devices
(Pocket PC, Nokia and Sony Ericsson phones).

## Front ends

`bt serve` lets other programs drive betterTunes: graphical apps, web pages,
plug-ins. It speaks JSON over standard input and output or a Unix socket.
[docs/FRONTENDS.md](docs/FRONTENDS.md) describes it for anyone who wants to
write one, and [examples/frontend.py](examples/frontend.py) is a small one.

## Project layout

- `crates/core` holds the library and sync logic:
  - library readers: `itl.rs`, `musicdb.rs`, `chunks.rs`, `subsonic.rs`
  - selection and planning: `sync.rs`
  - the iPod database and its signatures: `itunesdb.rs`, `hash58.rs`,
    `hash72.rs`
  - cover art: `artwork.rs`
  - iPhone sync operations and their signature: `atc.rs`, `grappa.rs`
  - conversion, device profiles, and play counts: `pull.rs`
  - jailbreak packages (dpkg status, .deb packing): `dpkg.rs`
- `crates/device` talks to devices:
  - usbmuxd client, and direct USB for devices the system ignores: `usb.rs`
  - lockdown sessions and pairing
  - Wi-Fi discovery: `wifi.rs`
  - file access (AFC) and notifications
  - the sync service: `atc.rs`
  - installer and app containers: `apps.rs`
  - whole-device backups: `backup.rs`
  - device info: `info.rs`
  - the relay: `relay.rs`
- `crates/engine` does what the commands do, for any front end:
  - the front end it runs under (`host.rs`): it asks its questions, reports
    progress and prints its messages through a `Host`, never the terminal
  - which library to read (`library.rs`)
  - sync for the iPod touch 1G (`push.rs`), iPhone OS 2.x–4.x (`iphone3.rs`,
    with its SQLite databases in `itlp.rs`), iOS 5+ (`phone.rs`) and classic
    iPods (`classic.rs`)
  - photos and voice memos (`media.rs`), apps (`apps.rs`), and `bt watch`
    (`watch.rs`)
  - backups: `backupall.rs` (`bt backup`), `fullbackup.rs`, `jailbreak.rs`,
    `devicemusic.rs`
- `crates/cli` is the `bt` command: its options (`main.rs`), the full-screen
  view (`tui.rs`), and the terminal host (`terminal.rs`, `progress.rs`)

## Testing

```sh
cargo test
```

Some tests need real data and are skipped by default. For example, this one
checks the `.itl` reader against iTunes' XML export of the same library:

```sh
BT_ITL=".../iTunes Library.itl" BT_XML=".../iTunes Library.xml" \
    cargo test -p bettertunes-core --test itl_vs_xml -- --ignored
```

`BT_KEEP_PHONE_DB=DIR` keeps a copy of a phone's music database when a sync
reads it.

## Credits

The iPod database layout, the hash58 and hash72 signatures, the iPhone OS 3
SQLite layout and the sync handshake follow
[libgpod](https://github.com/gtkpod/libgpod). The iOS 5+ sync protocol and its
signature follow [rustunes](https://github.com/fbiba/rustunes).

## Licence

betterTunes is free software under the [GNU General Public License v3.0 or
later](LICENSE). You may use, study, change and share it, including selling
copies, as long as what you distribute (changed or not) stays under the same
licence, with its source code available.

`crates/core/src/hash58.rs` contains tables and an algorithm from libgpod
under its BSD licence; hash72 and the iPhone OS 3 database layout come from
libgpod too (WTFPL and LGPL 2.1); and the iPhone sync code follows rustunes
(MIT). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
