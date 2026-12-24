//! `bt serve`: betterTunes for other programs, such as a GUI. JSON-RPC
//! 2.0, one message a line, on standard input and output or on a Unix
//! socket. docs/FRONTENDS.md is the description for whoever writes one.
//!
//! Questions about devices and the library are answered here, by the
//! engine's [`Api`]. Everything else is a bt command run as a job: another
//! bt process (see `jobhost`), so that a job can be stopped, several can
//! run, and one that crashes takes nothing with it.

use crate::jobhost::{DEVICES_VAR, HOST_VAR};
use bettertunes_core::profile;
use bettertunes_engine::api::{Api, ApiError, METHODS};
use bettertunes_engine::host::{Host, Progress};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Raised when a change would break front ends written for the one before.
pub const PROTOCOL: u32 = 1;

const PARSE: i64 = -32700;
const INVALID: i64 = -32600;
const NO_METHOD: i64 = -32601;
const PARAMS: i64 = -32602;
const FAILED: i64 = 1;
const BUSY: i64 = 2;

/// Threads answering questions about the library (covers, mostly).
const WORKERS: usize = 6;

thread_local! {
    /// What the engine said while answering the question at hand.
    static SAID: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The host for questions answered in this process: it asks nothing back,
/// and what the engine says becomes the error's text.
pub struct ServeHost;

impl Host for ServeHost {
    fn interactive(&self) -> bool {
        false
    }
    fn confirm(&self, _: &str, _: bool) -> io::Result<Option<bool>> {
        Ok(None)
    }
    fn choose_many(&self, _: &str, _: &[String], _: &[bool]) -> io::Result<Option<Vec<usize>>> {
        Ok(None)
    }
    fn choose_one(&self, _: &str, _: &[String], _: usize) -> io::Result<Option<usize>> {
        Ok(None)
    }
    fn text(&self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn password(&self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn progress(&self, _: Progress) {}
    fn note(&self, text: &str) {
        let text = text.strip_prefix("bt: ").unwrap_or(text).trim().to_owned();
        SAID.with(|s| s.borrow_mut().push(text));
    }
    fn say(&self, text: &str) {
        self.note(text);
    }
}

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

struct Failure {
    code: i64,
    message: String,
}

fn failure(code: i64, message: impl Into<String>) -> Failure {
    Failure { code, message: message.into() }
}

struct Job {
    args: Vec<String>,
    title: Option<String>,
    devices: Vec<String>,
    pid: i32,
    answers: Option<ChildStdin>,
    /// The question waiting for an answer.
    question: Option<Value>,
    cancelled: bool,
}

struct Server {
    api: Api,
    /// Passed on to jobs.
    library: Option<PathBuf>,
    remap: Vec<(PathBuf, PathBuf)>,
    /// `bt`'s commands, for `commands.list`.
    commands: Value,
    clients: Mutex<Vec<(u64, Out)>>,
    jobs: Mutex<BTreeMap<u64, Job>>,
    /// Held while a question to a device is answered or a job starts: some
    /// devices are driven over USB directly and take one user at a time.
    device: Mutex<()>,
    /// The devices seen last, and what went wrong then.
    seen: Mutex<Option<Value>>,
    watching: AtomicBool,
    /// A client wants devices' new photos copied as they're connected.
    photos: AtomicBool,
    /// Jobs that failed, for those started here.
    failed: Mutex<std::collections::HashSet<u64>>,
    next: AtomicU64,
    /// Calls taken and not answered yet.
    pending: AtomicU64,
}

/// Whether answering talks to a device: the methods that say so, and those
/// about sync settings for a device that has none yet, which are made from
/// the device itself.
fn on_device(method: &str, params: &Value) -> bool {
    if method.starts_with("profile.") || method == "plan.get" {
        let id = params.get("device").and_then(Value::as_str).unwrap_or_default();
        return !id.is_empty() && matches!(profile::Profile::load(id), Ok(None));
    }
    // Starting a job waits for the device.
    method == "job.start" || METHODS.iter().any(|(m, device)| *m == method && *device)
}

/// Where calls go to be answered.
#[derive(Clone)]
struct Queues {
    /// About devices, one at a time.
    device: Sender<Call>,
    /// About sync settings, one at a time and in order, so that the last
    /// change made is the one that stays.
    settings: Sender<Call>,
    /// The rest, several at once.
    rest: Sender<Call>,
}

struct Call {
    client: Out,
    id: Option<Value>,
    method: String,
    params: Value,
}

pub fn run(
    library: Option<PathBuf>,
    remap: Vec<(PathBuf, PathBuf)>,
    commands: Value,
    socket: Option<PathBuf>,
) -> io::Result<()> {
    bettertunes_engine::host::set(Box::new(ServeHost));
    add_tool_folders();
    let server = Arc::new(Server {
        api: Api::new(library.clone()),
        library,
        remap,
        commands,
        clients: Mutex::new(Vec::new()),
        jobs: Mutex::new(BTreeMap::new()),
        device: Mutex::new(()),
        seen: Mutex::new(None),
        watching: AtomicBool::new(false),
        photos: AtomicBool::new(false),
        failed: Mutex::default(),
        next: AtomicU64::new(1),
        pending: AtomicU64::new(0),
    });
    let workers = |count: usize| {
        let (calls, waiting) = channel::<Call>();
        let waiting = Arc::new(Mutex::new(waiting));
        for _ in 0..count {
            let (server, waiting) = (server.clone(), waiting.clone());
            std::thread::spawn(move || worker(&server, &waiting));
        }
        calls
    };
    let queues = Queues { device: workers(1), settings: workers(1), rest: workers(WORKERS) };
    let Some(path) = socket else {
        let out: Out = Arc::new(Mutex::new(Box::new(io::stdout())));
        serve(&server, io::stdin().lock(), out, &queues);
        // Requests piped in at once still get their answers. Jobs running
        // now finish by themselves.
        for _ in 0..600 {
            if server.pending.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Ok(());
    };
    let listener = listen(&path)?;
    eprintln!("bt: listening on {} (ctrl-c stops)", path.display());
    for stream in listener.incoming().flatten() {
        let (server, queues) = (server.clone(), queues.clone());
        std::thread::spawn(move || {
            let Ok(write) = stream.try_clone() else { return };
            // A client that stops reading doesn't hold up the others.
            let _ = write.set_write_timeout(Some(Duration::from_secs(10)));
            serve(&server, BufReader::new(stream), Arc::new(Mutex::new(Box::new(write))), &queues);
        });
    }
    Ok(())
}

/// The socket used without a path given.
pub fn default_socket() -> io::Result<PathBuf> {
    Ok(profile::data_dir().map_err(io::Error::other)?.join("bt.sock"))
}

fn listen(path: &Path) -> io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(io::Error::other(format!("{}: a server is running there", path.display())));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        use std::os::unix::fs::FileTypeExt;
        // One left by a server that's gone; never another kind of file.
        if !meta.file_type().is_socket() {
            return Err(io::Error::other(format!("{}: not a socket", path.display())));
        }
        std::fs::remove_file(path)?;
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // Whoever can connect can run any bt command: this user only, from the
    // moment the socket is there.
    // SAFETY: umask can't fail; no other thread makes files yet.
    let listener = unsafe {
        let old = libc::umask(0o177);
        let l = UnixListener::bind(path);
        libc::umask(old);
        l
    }?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Programs started from the Finder or a desktop don't get the folders a
/// shell adds, where ffmpeg and ldid usually are.
fn add_tool_folders() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
        let extra = PathBuf::from(extra);
        if extra.is_dir() && !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        std::env::set_var("PATH", path);
    }
}

fn write_line(out: &Out, v: &Value) -> bool {
    let Ok(mut out) = out.lock() else { return false };
    out.write_all(format!("{v}\n").as_bytes()).and_then(|()| out.flush()).is_ok()
}

fn reply(out: &Out, id: Option<Value>, result: Result<Value, Failure>) {
    // Without an ID nobody waits for an answer.
    let Some(id) = id else { return };
    write_line(
        out,
        &match result {
            Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }),
            Err(e) => json!({
                "jsonrpc": "2.0", "id": id, "error": { "code": e.code, "message": e.message },
            }),
        },
    );
}

/// Reads a client's messages until it's gone.
fn serve(
    server: &Arc<Server>,
    input: impl BufRead,
    out: Out,
    queues: &Queues,
) {
    let me = server.next.fetch_add(1, Ordering::Relaxed);
    server.clients.lock().unwrap().push((me, out.clone()));
    for line in input.split(b'\n') {
        let Ok(line) = line else { break };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(mut msg) = serde_json::from_slice::<Value>(&line) else {
            reply(&out, Some(Value::Null), Err(failure(PARSE, "not JSON")));
            continue;
        };
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str).map(str::to_owned) else {
            reply(&out, Some(id.unwrap_or(Value::Null)), Err(failure(INVALID, "no method")));
            continue;
        };
        let params = msg.get_mut("params").map(Value::take).unwrap_or(Value::Null);
        if !(params.is_object() || params.is_null()) {
            reply(&out, id, Err(failure(PARAMS, "params: expected an object")));
            continue;
        }
        let call = Call { client: out.clone(), id, method, params };
        match server.quick(&call) {
            Some(result) => reply(&call.client, call.id, result),
            None => {
                server.pending.fetch_add(1, Ordering::AcqRel);
                let to = if on_device(&call.method, &call.params) {
                    &queues.device
                } else if call.method.starts_with("profile.") {
                    &queues.settings
                } else {
                    &queues.rest
                };
                let _ = to.send(call);
            }
        }
    }
    server.clients.lock().unwrap().retain(|(id, _)| *id != me);
}

fn worker(server: &Arc<Server>, calls: &Mutex<Receiver<Call>>) {
    loop {
        let Ok(call) = calls.lock().unwrap().recv() else { return };
        // A panic in the engine is this call's failure only.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if call.method == "job.start" {
                server.start(&call.params)
            } else {
                server.answer(&call.method, &call.params)
            }
        }))
        .unwrap_or_else(|_| Err(failure(FAILED, "betterTunes ran into a bug answering this")));
        reply(&call.client, call.id, result);
        server.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Server {
    fn tell(&self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let clients: Vec<_> = self.clients.lock().unwrap().clone();
        let gone: Vec<u64> =
            clients.iter().filter(|(_, out)| !write_line(out, &msg)).map(|(id, _)| *id).collect();
        self.clients.lock().unwrap().retain(|(id, _)| !gone.contains(id));
    }

    /// What's answered on the spot, so that a question can be answered and
    /// a job stopped whatever else goes on.
    fn quick(self: &Arc<Self>, call: &Call) -> Option<Result<Value, Failure>> {
        let p = &call.params;
        Some(match call.method.as_str() {
            "server.info" => Ok(json!({
                "protocol": PROTOCOL,
                "version": env!("CARGO_PKG_VERSION"),
                "data_dir": profile::data_dir().ok(),
                "methods": METHODS.iter().map(|(m, _)| *m).chain([
                    "server.info", "commands.list", "devices.watch",
                    "job.start", "job.answer", "job.cancel", "job.list",
                ]).collect::<Vec<_>>(),
            })),
            "commands.list" => Ok(self.commands.clone()),
            "devices.watch" => {
                if p.get("photos").and_then(Value::as_bool) == Some(true) {
                    self.photos.store(true, Ordering::Relaxed);
                }
                // Once: every client hears of changes.
                if !self.watching.swap(true, Ordering::Relaxed) {
                    let server = self.clone();
                    std::thread::spawn(move || server.watch());
                }
                Ok(json!({}))
            }
            "job.answer" => self.give_answer(p),
            "job.cancel" => self.cancel(p),
            "job.list" => {
                let jobs = self.jobs.lock().unwrap();
                Ok(json!({ "jobs": jobs.iter().map(|(id, j)| about(*id, j)).collect::<Vec<_>>() }))
            }
            _ => return None,
        })
    }

    fn answer(&self, method: &str, params: &Value) -> Result<Value, Failure> {
        let on_device = on_device(method, params);
        let _one = on_device.then(|| self.device.lock().unwrap_or_else(|e| e.into_inner()));
        if on_device {
            let jobs = self.jobs.lock().unwrap();
            if method == "devices.list" {
                // Looking for devices can disturb one a job is using.
                if !jobs.is_empty() {
                    if let Some(seen) = self.seen.lock().unwrap().clone() {
                        return Ok(seen);
                    }
                }
            } else if let Some(id) = params.get("device").and_then(Value::as_str) {
                if jobs.values().any(|j| j.uses(id)) {
                    return Err(failure(BUSY, "a job is using this device"));
                }
            }
        }
        SAID.with(|s| s.borrow_mut().clear());
        let result = self.api.call(method, params);
        let said = SAID.with(|s| s.take());
        match result {
            Ok(v) => {
                if method == "devices.list" {
                    *self.seen.lock().unwrap() = Some(v.clone());
                }
                Ok(v)
            }
            Err(ApiError::NoMethod) => Err(failure(NO_METHOD, format!("no method {method}"))),
            Err(ApiError::Params(e)) => Err(failure(PARAMS, e)),
            Err(ApiError::Failed(e)) => {
                // What the engine said is why.
                let why = if said.is_empty() { e } else { said.join("\n") };
                Err(failure(FAILED, why))
            }
        }
    }

    /// Looks for devices every few seconds and tells when that changed.
    fn watch(self: &Arc<Self>) {
        let mut last = Value::Null;
        let mut photos = Photos::default();
        // Kept from the first time it's ours until this ends.
        let mut turn = None;
        loop {
            // While a job runs, the devices are left alone.
            if self.jobs.lock().unwrap().is_empty() {
                if let Ok(v) = self.answer("devices.list", &Value::Null) {
                    if v["devices"] != last {
                        last = v["devices"].clone();
                        self.tell("devices.changed", v);
                    }
                    if self.photos.load(Ordering::Relaxed) {
                        if turn.is_none() {
                            turn = bettertunes_engine::watch::turn();
                        }
                        if turn.is_some() {
                            let folders =
                                profile::Settings::load().map(|s| s.photo_folders).unwrap_or_default();
                            photos.copy_new(self, &last, &folders);
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(4));
        }
    }

    fn start(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let strings = |key: &str| -> Result<Option<Vec<String>>, Failure> {
            match p.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_array()
                    .and_then(|a| a.iter().map(|s| s.as_str().map(str::to_owned)).collect())
                    .map(Some)
                    .ok_or_else(|| failure(PARAMS, format!("{key}: expected a list of text"))),
            }
        };
        let args = strings("args")?.unwrap_or_default();
        if args.is_empty() {
            return Err(failure(PARAMS, "args is missing: a bt command, such as [\"sync\", \"run\"]"));
        }
        let devices = strings("devices")?
            .ok_or_else(|| failure(PARAMS, "devices is missing: the IDs of those the command uses, or []"))?;
        let title = p.get("title").and_then(Value::as_str).map(str::to_owned);

        let _one = self.device.lock().unwrap_or_else(|e| e.into_inner());
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(j) = jobs.values().find(|j| devices.iter().any(|d| j.uses(d))) {
            return Err(failure(
                BUSY,
                format!("the device is busy: {}", j.title.clone().unwrap_or_else(|| j.args.join(" "))),
            ));
        }
        let fail = |e: io::Error| failure(FAILED, format!("can't start bt: {e}"));
        let mut cmd = Command::new(std::env::current_exe().map_err(fail)?);
        if let Some(l) = &self.library {
            cmd.arg("--library").arg(l);
        }
        for (from, to) in &self.remap {
            let mut map = from.clone().into_os_string();
            map.push("=");
            map.push(to);
            cmd.arg("--remap").arg(map);
        }
        let mut child = cmd
            .args(&args)
            .env(HOST_VAR, "1")
            .env(DEVICES_VAR, devices.join("\n"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A group of its own, so that stopping it stops ssh and ffmpeg
            // too, and ctrl-c here doesn't.
            .process_group(0)
            .spawn()
            .map_err(fail)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let job = Job {
            args,
            title,
            devices,
            pid: child.id() as i32,
            answers: child.stdin.take(),
            question: None,
            cancelled: false,
        };
        let started = about(id, &job);
        jobs.insert(id, job);
        drop(jobs);
        self.tell("job.started", started);
        let server = self.clone();
        std::thread::spawn(move || {
            if let Some(out) = child.stdout.take() {
                server.relay(id, BufReader::new(out));
            }
            let code = child.wait().ok().and_then(|s| s.code());
            // Before it's off the list, which is when it's looked at.
            if code != Some(0) {
                server.failed.lock().unwrap().insert(id);
            }
            let cancelled = server.jobs.lock().unwrap().remove(&id).is_some_and(|j| j.cancelled);
            server.tell(
                "job.finished",
                json!({
                    "job": id, "ok": code == Some(0), "code": code,
                    "cancelled": cancelled && code != Some(0),
                }),
            );
        });
        Ok(json!({ "job": id }))
    }

    /// Passes a job's events on until it ends.
    fn relay(&self, id: u64, from: impl BufRead) {
        for line in from.split(b'\n') {
            let Ok(line) = line else { break };
            let Ok(Value::Object(mut event)) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            let Some(Value::String(kind)) = event.remove("event") else { continue };
            event.insert("job".into(), json!(id));
            let event = Value::Object(event);
            if kind == "question" {
                if let Some(j) = self.jobs.lock().unwrap().get_mut(&id) {
                    j.question = Some(event.clone());
                }
            }
            self.tell(&format!("job.{kind}"), event);
        }
    }

    fn give_answer(&self, p: &Value) -> Result<Value, Failure> {
        let mut jobs = self.jobs.lock().unwrap();
        let (id, job) = find(&mut jobs, p)?;
        let question = p.get("question").cloned().unwrap_or(Value::Null);
        if job.question.as_ref().is_none_or(|q| q["question"] != question) {
            return Err(failure(FAILED, "that question isn't waiting for an answer"));
        }
        let Some(answer) = p.get("answer") else {
            return Err(failure(PARAMS, "answer is missing (null for none)"));
        };
        let line = format!("{}\n", json!({ "question": question, "answer": answer }));
        job.answers
            .as_mut()
            .ok_or_else(|| failure(FAILED, "the job is over"))?
            .write_all(line.as_bytes())
            .map_err(|e| failure(FAILED, e.to_string()))?;
        job.question = None;
        drop(jobs);
        // For the other clients, which show it too.
        self.tell("job.answered", json!({ "job": id, "question": question }));
        Ok(json!({}))
    }

    fn cancel(&self, p: &Value) -> Result<Value, Failure> {
        let mut jobs = self.jobs.lock().unwrap();
        let (_, job) = find(&mut jobs, p)?;
        job.cancelled = true;
        // As ctrl-c in a terminal: to everything the job started.
        // SAFETY: the job is in the list, so its process hasn't been waited
        // for and the number is still its own.
        unsafe { libc::kill(-job.pid, libc::SIGINT) };
        Ok(json!({}))
    }
}

/// Copies the new photos of devices `bt photos auto` was set for, once each
/// time they're connected, as jobs everyone sees. `bt watch` does the same
/// when no front end is open.
#[derive(Default)]
struct Photos {
    /// By device: the job, and how many tries there were.
    tried: BTreeMap<String, (u64, u32, std::time::Instant)>,
}

impl Photos {
    /// A locked phone fails, so it's tried a few times, not for ever.
    const TRIES: u32 = 3;
    const PAUSE: Duration = Duration::from_secs(60);

    fn copy_new(
        &mut self,
        server: &Arc<Server>,
        devices: &Value,
        folders: &BTreeMap<String, PathBuf>,
    ) {
        let here: Vec<(&str, &str)> = devices
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["paired"] == true && d["kind"] == "ios")
            .filter_map(|d| Some((d["id"].as_str()?, d["name"].as_str().unwrap_or("the device"))))
            .collect();
        self.tried.retain(|id, _| here.iter().any(|(h, _)| h == id));
        for (id, name) in here {
            let Some(dir) = folders.get(id) else {
                self.tried.remove(id);
                continue;
            };
            let tries = match self.tried.get(id) {
                None => 0,
                Some((job, tries, when)) => {
                    let failed = server.failed.lock().unwrap().contains(job);
                    if !failed || *tries >= Self::TRIES || when.elapsed() < Self::PAUSE {
                        continue;
                    }
                    *tries
                }
            };
            let started = server.start(&json!({
                "args": ["photos", "--device", id, "export", "--", dir],
                "devices": [id], "title": format!("New photos from {name}"),
            }));
            if let Some(job) = started.ok().and_then(|j| j["job"].as_u64()) {
                self.tried.insert(id.to_owned(), (job, tries + 1, std::time::Instant::now()));
            }
        }
    }
}

fn find<'a>(jobs: &'a mut BTreeMap<u64, Job>, p: &Value) -> Result<(u64, &'a mut Job), Failure> {
    let id = p
        .get("job")
        .and_then(Value::as_u64)
        .ok_or_else(|| failure(PARAMS, "job is missing"))?;
    jobs.get_mut(&id)
        .map(|j| (id, j))
        .ok_or_else(|| failure(FAILED, "no such job is running"))
}

impl Job {
    fn uses(&self, device: &str) -> bool {
        self.devices.iter().any(|d| d == device)
    }
}

fn about(id: u64, j: &Job) -> Value {
    json!({
        "job": id, "args": j.args, "title": j.title, "devices": j.devices, "question": j.question,
    })
}

/// A command with its options and subcommands, as JSON, so that a front
/// end can offer commands it wasn't written for.
pub fn describe(cmd: &clap::Command) -> Value {
    let text = |s: Option<&clap::builder::StyledStr>| s.map(|s| s.to_string());
    let args: Vec<Value> = cmd
        .get_arguments()
        .filter(|a| !a.is_hide_set() && a.get_id() != "help" && a.get_id() != "version")
        .map(|a| {
            let takes_value = a.get_action().takes_values();
            let many = matches!(a.get_action(), clap::ArgAction::Append)
                || a.get_num_args().is_some_and(|n| n.max_values() > 1);
            json!({
                "name": a.get_id().as_str(),
                "option": a.get_long().map(|l| format!("--{l}")),
                "takes_value": takes_value,
                "many": takes_value && many,
                "required": a.is_required_set(),
                "values": if takes_value {
                    a.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect()
                } else {
                    Vec::<String>::new()
                },
                "help": text(a.get_long_help().or(a.get_help())),
            })
        })
        .collect();
    json!({
        "name": cmd.get_name(),
        "help": text(cmd.get_long_about().or(cmd.get_about())),
        "args": args,
        "commands": cmd
            .get_subcommands()
            .filter(|c| !c.is_hide_set() && c.get_name() != "help" && c.get_name() != "serve")
            .map(describe)
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Arc<Server> {
        Arc::new(Server {
            api: Api::new(None),
            library: None,
            remap: Vec::new(),
            commands: Value::Null,
            clients: Mutex::default(),
            jobs: Mutex::default(),
            device: Mutex::default(),
            seen: Mutex::default(),
            watching: AtomicBool::new(false),
            photos: AtomicBool::new(true),
            failed: Mutex::default(),
            next: AtomicU64::new(1),
            pending: AtomicU64::new(0),
        })
    }

    /// The jobs are this test program with a command it doesn't know, so
    /// they fail, as they do for a locked phone.
    #[test]
    fn new_photos_once_for_each_connection() {
        let (server, mut photos) = (server(), Photos::default());
        let folders = BTreeMap::from([("a".to_owned(), PathBuf::from("/nowhere"))]);
        let one = |id: &str, paired| json!({"id": id, "kind": "ios", "name": "x", "paired": paired});
        let wait = || {
            while !server.jobs.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        // Not paired, or no folder set: nothing.
        photos.copy_new(&server, &json!([one("a", false), one("b", true)]), &folders);
        assert!(photos.tried.is_empty());
        let here = json!([one("a", true), one("b", true)]);
        photos.copy_new(&server, &here, &folders);
        wait();
        let first = photos.tried["a"];
        assert_eq!(first.1, 1);
        assert!(server.failed.lock().unwrap().contains(&first.0));
        // It failed, but not long ago.
        photos.copy_new(&server, &here, &folders);
        assert_eq!(photos.tried["a"].0, first.0);
        // Gone and back: again.
        photos.copy_new(&server, &json!([]), &folders);
        photos.copy_new(&server, &here, &folders);
        assert_ne!(photos.tried["a"].0, first.0);
        wait();
    }
}
