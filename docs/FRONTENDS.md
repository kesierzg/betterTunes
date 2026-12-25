# Writing a front end for betterTunes

betterTunes has no window of its own. It is meant to be driven by one: a Mac app, a GTK program, a web page behind a small server, a plug-in for a music player. This page is all you need to write one, in any language that can start a program and read JSON.

The protocol is the contract. No front end gets special treatment, including the author's.

- [The idea](#the-idea)
- [Starting](#starting)
- [Messages](#messages)
- [Questions: devices, library, sync settings](#methods)
- [Jobs: everything else](#jobs)
- [Sync, step by step](#sync-step-by-step)
- [What to show for what](#what-to-show-for-what)
- [Things to get right](#things-to-get-right)
- [Trying it without a device](#trying-it-without-a-device)
- [From Rust](#from-rust)

[`examples/frontend.py`](../examples/frontend.py) is a complete front end in some 100 lines of Python. Start there if you'd rather read code.

## The idea

```
your program  <-- JSON, a line each -->  bt serve  -->  devices, library
                                             \-->  bt sync run ...     (a job)
                                             \-->  bt photos export ...
```

Two kinds of things go over the line:

1. **Questions** with an answer you show: which devices there are, the tracks, whether a selection fits. These are methods, and they answer with JSON.
2. **Jobs**: any `bt` command, run for you. You get its progress, its output, and the questions it asks. So every feature of betterTunes is within reach from the start, even those with no method of their own.

Your program holds no logic about devices. What fits, which format an old iPod plays, whether it's safe to go on: betterTunes decides, and asks when a person has to.

## Starting

Start `bt serve` and talk to its standard input and output. Standard error is for logs. It ends when you close its input.

```
$ echo '{"jsonrpc":"2.0","id":1,"method":"server.info"}' | bt serve
{"id":1,"jsonrpc":"2.0","result":{"data_dir":"...","methods":[...],"protocol":1,"version":"0.1.0"}}
```

Or let several programs share one: `bt serve --socket` listens on a Unix socket, `bt.sock` in the `data_dir` above (`bt serve --socket=PATH` for another place). Every client hears every job's events, and the first to answer a question wins. Only the same user can connect. There is no TCP on purpose: whoever can connect can run any `bt` command, and a port on localhost is open to every user and to web pages.

`bt --library PATH serve` uses another library than the one chosen with `bt library`.

Check `protocol` first. It goes up only when something changes that would break you. New methods, events and fields can appear without that, so **ignore what you don't know**.

## Messages

[JSON-RPC 2.0](https://www.jsonrpc.org/specification), one message a line, UTF-8, no line breaks inside a message. `params` is always an object. No batches.

```json
{"jsonrpc":"2.0","id":7,"method":"plan.get","params":{"device":"..."}}
{"jsonrpc":"2.0","id":7,"result":{...}}
{"jsonrpc":"2.0","id":7,"error":{"code":1,"message":"the device isn't connected"}}
```

Answers can come in another order than the questions: match them by `id`. Messages without an `id` are events.

| Error code | Meaning |
|---|---|
| 1 | It couldn't be done. `message` is for the person |
| 2 | A job is using the device. Try again when it's over |
| -32602 | Wrong parameters; `message` says which. A misspelt name is an error too |
| -32601, -32600, -32700 | No such method, no method given, not JSON |

IDs are strings, sizes are bytes, times are seconds since 1970. A value that isn't known is left out.

## Methods

A `*` marks those that talk to a device: they take from a moment to a minute, are answered one at a time, and give error 2 while a job uses the device.

### Devices

**`devices.list`** * → `{devices, problems}`

```json
{"id":"<UDID>","kind":"ios","name":"My iPhone","model":"iPhone 5","product":"iPhone5,2",
 "version":"8.4.1","connection":"usb","paired":true,
 "identifiers":[{"label":"Serial number","value":"..."},{"label":"IMEI","value":"..."},
                {"label":"ECID","value":"0x..."},{"label":"UDID","value":"..."}]}
{"id":"0x000A27...","kind":"ipod","name":"IPOD","model":"iPod (MA147)","connection":"disk",
 "mounted_at":"/Volumes/IPOD","paired":true}
```

`identifiers` tell devices of the same name apart: those that are known, in the order to show them. betterTunes remembers them, so profiles have them too while the device is away. `connection` is `usb`, `wifi` or `disk`. An unpaired device may tell no more than its name; run the job `["pair", id]`. `ipod` is a classic iPod: music and videos only. While a job runs, this gives the list from before it, since looking could disturb the device.

**`devices.watch`** → `{}`. From then on the event `devices.changed`, with the same content as `devices.list`, comes when a device appears, goes or changes, the first one straight away. Use this rather than asking again and again. With `{"photos": true}`, betterTunes also copies the new photos of each device that's connected to the folder the job `photos auto FOLDER` set for it, as a job you see like any other; `bt watch` leaves that to you while you're open.

**`device.storage`** * `{device}` → `{total, free, music}`

**`device.info`** * `{device, quick?}` → `{sections: [{title, rows: [{label, value}]}]}`, ready to show. `quick: true` leaves out what takes long.

**`apps.list`** * `{device, system?}` → `{apps: [{id, name, version, system, file_sharing, size, data_size}]}`

**`apps.icons`** * `{device, apps: [ID...]}` → `{icons: {ID: base64 of a PNG}}`, without those that have none. Ask for some 20 at a time.

**`media.list`** * `{device, kind}` → `{items, albums}`. `kind` is `video`, `ringtone`, `voice-memo`, `photo` (the Camera Roll, the newest first) or `book`. An item is `{id, name, by, kind, season, episode, path, size, seconds, date, removable}`; `id` is what the jobs in the table below take, and `kind` a video's (`movie`, `tv-show`, `music-video`), missing when the device doesn't say. `albums` are `{name, synced, count}`, for photos.

**`media.thumbnails`** * `{device, paths}` → `{icons: {path: base64 of a JPEG}}` for `photo` items, some 12 at a time.

**`files.list`** * `{device, path?, root?, app?}` → `{path, entries: [{name, folder, link, size, modified}]}`. The media area by default; `root: true` is the whole filesystem (jailbreak with afc2), `app: "com.example.app"` an app's files.

### Library

The library is the one chosen with `bt library`: iTunes, Music, or a Navidrome server.

**`library.info`** → `{path, source, tracks, playlists, conversions}`; `source` is `file` or `navidrome`, and `conversions` the formats a device can be set to: `[{id: "lossless", name: "Lossless (songs as they are)"}, {id: "aac-256", ...}, {id: "mp3-192", ...}]`, in the order to offer them. The first call opens the library, which can take seconds.

**`library.reload`** → the same, after reading it again. Call it after a `library` or `pull` job.

**`library.tracks`** `{offset?, limit?}` → `{total, tracks}`

```json
{"id":"00000000000000A1","title":"Some Song","artist":"Some Artist","album":"Some Album",
 "album_artist":"...","genre":"Pop","track":1,"disc":1,"year":2004,"duration_ms":200000,
 "size":4000000,"bit_rate":256,"format":"MPEG audio file","kind":"music","play_count":3,
 "rating":80,"syncable":true}
```

`kind` is `music`, `podcast`, `audiobook`, `voice-memo` or `ringtone`; `video`, when there, is `movie`, `tv-show`, `music-video` or `home-video`. `syncable: false` is a cloud track with no file. Asking for all at once is fine: 4,000 tracks are 1.3 MB.

**`library.playlists`** → `{playlists: [{id, name, smart, tracks: [track IDs]}]}`. A library whose format has no known playlist IDs leaves out `id`; go by name then.

**`library.artwork`** `{track, size?}` → `{mime, data}` with the picture in base64, or `null` for none. `size` is the longest side in pixels.

### Sync settings

betterTunes keeps a profile for each device, also while it's away.

**`profile.list`** → `{profiles}`. **`profile.get`** `{device}` → one, made on the spot for a connected device that has none (that isn't saved until you set something).

```json
{"device":"...","name":"My iPhone","model":"iPhone 5","identifiers":[...],
 "storage":{"total":16000000000,"free":8000000000,"music":1000000000},
 "conversion":"lossless","remove_others":false,"replaces_music":false,
 "selection":{"everything":false,
   "playlists":[{"id":"00000000000000B1","name":"Some List"}],
   "artists":["Some Artist"],
   "albums":[{"album":"Some Album","artist":"Some Artist"}],
   "genres":["Pop"],"kinds":["podcast"],
   "videos":["/Users/me/Movies/TV"],"video_kinds":{"/Users/me/Movies/TV":"tv-show"}}}
```

- The selection is a sum: everything in any of the lists goes on the device. `everything` overrides them.
- An album is its name and **album artist, or artist where there's no album artist**. Group your album view the same way. Without `artist` it means every album of that name.
- `kinds` takes every podcast, audiobook, voice memo or ringtone.
- `videos` are files and folders outside the library, songs too, as full paths.
- `conversion` is each device's own: an `id` from `conversions`. `lossless` converts only what the device can't play (FLAC to Apple Lossless); the others also convert lossless songs and those above the rate, and leave the rest as they are. With a Navidrome library the server does the converting if it's set up to, so only the small files are downloaded. Songs already on a device stay in the format they have: a new setting is for songs added from then on. Say so next to it.
- `take_off`, when there, are the IDs of videos on the device that the next sync removes; the job `videos remove ID...` sets them, with `--undo` unsets.
- `remove_others` also removes music other libraries put there. `replaces_music` can't be set: it says whether a sync leaves only the selection on the device, which on some devices is always so. **Say so on the screen when it's true.**

**`profile.set`** `{device, selection?, conversion?, remove_others?}` → the new profile. What you leave out stays, inside `selection` too. A list you give replaces the old one. Nothing happens on the device until a sync.

**`plan.get`** `{device, selection?, conversion?, remove_others?, check_files?}` → what a sync would put on the device. The settings you give are tried out, not saved. It's fast enough to call at every tick of a checkbox.

```json
{"songs":312,"videos":2,"voice_memos":0,"ringtones":0,"playlists":4,"bytes":2100000000,
 "converted":20,"converted_bytes":150000000,"room":14000000000,"fits":true,
 "replaces_music":false,"selection_text":"playlists: \"Some List\"",
 "skipped":[{"reason":"not downloaded (no local file)","count":3}],"missing_playlists":[]}
```

`room` and `fits` are missing when the device's storage was never read. `check_files: true` also looks whether each file exists, which is slow on a network disk.

### The App Store

These need `ipatool` in the `PATH` (or its path in `BT_IPATOOL`) and, but for `store.search` and `store.lookup`, someone signed in: run the job `store login`, which asks for the Apple ID and the code as `text` questions and the password as a `password` one. ipatool keeps the login in the keychain. They ask Apple, so some take seconds.

**`store.account`** → `{signed_in, name, apple_id}`

**`store.purchases`** → `{apps}`, what the account owns for iPhone and iPad, the latest first: `{store_id, id, name, version, purchased}`; `id` is the bundle ID

**`store.search`** `{term, country?, limit?}` → `{apps}` with `price`, `seller`, `min_ios`, `size` and `icon` (an address) too

**`store.lookup`** `{apps: [store_id...], country?}` → the same for these apps; those that left the store are missing, though owners can often still download them

**`store.versions`** `{app}` → `{versions}`, IDs, the newest first; `app` is a store number as text, or a bundle ID

**`store.version`** `{app, version}` → `{version, released}`; one request to Apple each, so ask for those on screen

### IPAs on this computer

**`ipas.list`** → `{folder, folders, missing, apps: [{path, store_id, id, name, version, min_ios, size, processors, encrypted}]}`: those in betterTunes' own `folder` (downloads) and in the `folders` added with the job `ipas add`; `missing` are those of them that aren't there now. `encrypted: true` is an original, which opens only with the Apple ID that got it. The first time takes a while with many.

**`ipas.icons`** `{paths}` → `{icons: {path: base64 of a JPEG or PNG}}`, without those that have none. The PNGs can be Apple's variant, which macOS and iOS read and few others do.

### Others

**`settings.get`** → `{fast_transfers, server_conversion, apple_backup, remap: [{from, to}], photo_folders: {device: folder}, watch_at_login}`: what the jobs `settings`, `library PATH --remap FROM=TO`, `photos auto` and `watch --install` or `--uninstall` change.

**`backups.list`** → `{backups}` in betterTunes' folder, newest first: `{kind: "full", path, device, name, product, version, made}` or `{kind: "parts", path, device, name, parts: ["apps", "photos"], made}`.

**`commands.list`** → every `bt` command with its options, help and subcommands: `{name, help, args: [{name, option, takes_value, many, required, values, help}], commands: [...]}`. `option` is null for a plain value. With this you can offer the commands you made no screen for, including ones added after your program was written. An option belongs right after the command it's listed under.

**`server.info`** → `{protocol, version, data_dir, methods}`

## Jobs

**`job.start`** `{args, devices, title?}` → `{job: 3}`

`args` is a `bt` command line without the `bt`, each argument by itself, so nothing needs quoting: `["photos", "--device", id, "export", "/Users/me/Pictures/Phone"]`. `bt help` and `commands.list` say what there is. `devices` are the IDs of the devices it works on, `[]` for none: betterTunes lets one job at a time use a device and answers error 2 to a second one. Always pass `--device` as well, since the person may plug in another device any moment. `title` comes back in `job.started` and `job.list`.

Put `--` before names and paths a person typed, so that one starting with a dash isn't taken for an option.

Then events come, each with `job`:

| Event | Content |
|---|---|
| `job.started` | `args`, `title`, `devices`. Comes before the answer to `job.start` |
| `job.progress` | `state: "step"` with a `label`: a new stage. `state: "update"` with `label`, `done`, `total`, `detail`: draw a bar. `state: "end"`: the stage is over, take the bar away |
| `job.output` | `text`: a line of the result (a listing, a summary) |
| `job.message` | `text`: a warning, a hint, or why it failed |
| `job.question` | `question` (a number), `kind`, `prompt`, `default`, `items`. The job waits |
| `job.answered` | `question`: someone answered it; close your dialog |
| `job.finished` | `ok`, `code` (the exit status), `cancelled` |

Text is written for people. Show it, don't parse it: words change without the protocol number going up. If you need something as data that only a job prints, ask for a method.

**`job.answer`** `{job, question, answer}`:

| `kind` | `default` | `answer` |
|---|---|---|
| `confirm` | true or false | true or false |
| `choose_one` | a number, into `items` | a number |
| `choose_many` | the numbers ticked at first | a list of numbers |
| `text` | (none) | text; may be shown while typed |
| `password` | (none) | text |

`null` is always allowed and means the person closed the dialog. betterTunes then takes the safe choice, usually to stop.

**`job.cancel`** `{job}` stops it at once, like Control-C in a terminal, whatever it was in the middle of. Ask before you do that during a sync or a restore.

**`job.list`** → the jobs running now, with the question each waits on: for a program that connects to a socket while things are going on.

If your program ends, its jobs go on to their end by themselves. Nobody can answer their questions then, so they take the safe choice.

## Sync, step by step

1. `server.info`, check `protocol`.
2. `library.info`, `library.tracks`, `library.playlists`, and draw them. Load covers with `library.artwork` as they scroll into view.
3. `devices.watch`. On `devices.changed`, redraw the list of devices.
4. The person opens a device: `profile.get`, and `device.storage` for the bar.
5. They tick a playlist: `profile.set` with the new `selection`, and `plan.get`. Show the size, and `fits`.
6. They press Preview: a job `["sync", "--device", id, "run", "--dry-run"]`, and show its output.
7. They press Sync: a job `["sync", "--device", id, "run"]`. Show the progress; answer questions; show the last lines at the end.
8. `device.storage` again.

## What to show for what

| Screen | Command (with `--device ID` after the first word) |
|---|---|
| Bring play counts, ratings and playlists back | `pull` |
| Photos | `photos list`, `photos export DIR`, `photos import FILE...` |
| Voice memos | `memos list`, `memos export DIR`, `memos import FILE...` |
| Books | `books list`, `books add FILE...`, `books remove NAME...` |
| Contacts, calendars, bookmarks | `contacts`, `calendars`, `bookmarks`, each with `list`, `export FILE`, `add FILE...` |
| Apps | `apps.list`, then `apps install IPA...`, `apps uninstall ID...`, `apps backup DIR ID...` |
| App Store | `store login`, `store logout`, `store get APP... [--version ID] [--device UDID --install]` (with a device, the newest version it runs) |
| IPAs | `ipas.list`, then `ipas add FILE\|FOLDER...`, `ipas forget FOLDER`, `ipas install --device UDID IPA...` (one IPA for each app, the newest the device runs) |
| Videos | `media.list`, then `videos export DIR ID...`, `videos remove ID...`; to add some, put them in the profile's `videos` and sync |
| Ringtones | `media.list`, then `ringtones add FILE...` (any sound), `ringtones export DIR ID...`, `ringtones remove ID...` |
| Photos, memos | `media.list`, then `photos export DIR --only=ID ...`, `memos export DIR ID...`, `memos delete ID...` |
| Files | `files.list`, then `files get PATH... --to DIR`, `files put FILE... --to DIR`, `files rm PATH...` |
| Back up | `backup PART...` (without parts, it asks) |
| Restore | `restore DIR`, or `device full-restore --source UDID` for a full backup |
| Move to a new device | `transfer --from ID --to ID`, with both in `devices` and no `--device` |
| Choose the library | `library PATH`, `library --reset`, `library --navidrome URL --user NAME` (asks for the password), then `library.reload` |
| Rename, clock, Wi-Fi sync, restart | `device rename NAME`, `device set-clock`, `device wifi on`, `device restart` |

Leave `--yes` out. Then betterTunes asks what it always asks, in its own words, which say what is about to be lost. That's better than a warning you make up, and it stays right when betterTunes changes.

## Things to get right

Learnt while writing the first front end:

- **Read all the time**, on a thread of its own, and never wait for an answer on the one that draws. Events come between a question and its answer.
- **Default buttons.** For `confirm`, make Return mean `default`. It's `false` where something could be lost.
- **Queue questions.** Two jobs on two devices can ask at the same time.
- **Keep the last word.** When settings change quickly, don't put the answer to an older `profile.set` over what the person has ticked since. betterTunes applies them in the order you send them.
- **Wait a moment before `plan.get`** (a quarter of a second) and drop answers that are out of date.
- **Don't quit in silence** while a job runs. Say that it goes on, and to keep the device connected.
- **If `bt` ends**, say so and offer to start it again. Everything it knows is on disk.
- **Passwords**: for a jailbroken device's root password and a Navidrome server, a `password` question comes. Don't store the answer.
- **PATH**: `bt serve` looks in Homebrew's and MacPorts' folders for ffmpeg by itself, since programs started from the Finder don't have them in their PATH.
- **On a Mac**, don't put the app in the App Sandbox: `bt` needs USB devices, the library and the folders the person picks. For devices on Wi-Fi, your Info.plist needs `NSLocalNetworkUsageDescription` and `NSBonjourServices` with `_apple-mobdev2._tcp`. If you ship `bt` inside the app, put it beside your program in `Contents/MacOS` and sign it.
- **Licence**: `bt` is GPL-3.0-or-later. If you ship it with your program, its terms for passing it on apply.

## Trying it without a device

Set `HOME` to an empty folder, and nothing touches your own settings (on Linux also `XDG_DATA_HOME`). Pass an XML library with `--library`. For a device, make a folder that looks like an iPod and name it in `BT_IPOD_PATH`:

```
mkdir -p pod/iPod_Control/iTunes pod/iPod_Control/Device
printf 'ModelNumStr: MA147\nFirewireGuid: 0x000A270000000001\n' > pod/iPod_Control/Device/SysInfo
HOME=$PWD/home BT_IPOD_PATH=$PWD/pod bt --library library.xml serve
```

A sync to it copies the songs and writes the database, as on a real one. `crates/cli/tests/serve.rs` has a small library to start from and shows every step of a job.

## From Rust

A front end in Rust can use the engine without a server: `bettertunes_engine::api::Api::call` answers the same methods. For the commands, set a `host::Host`, which gets progress, messages and questions. The engine has one host for the whole process, so jobs that run at the same time are still best run as `bt serve` does it, each in a process of its own.
