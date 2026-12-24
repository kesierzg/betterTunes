//! `bt serve` as a front end sees it: a process spoken to in JSON lines.
//! No device is needed; the home folder is a new, empty one with a small
//! library.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const LIBRARY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Tracks</key><dict><key>1</key><dict>
<key>Track ID</key><integer>1</integer>
<key>Name</key><string>Some Song</string>
<key>Artist</key><string>Some Artist</string>
<key>Album</key><string>Some Album</string>
<key>Genre</key><string>Pop</string>
<key>Size</key><integer>4000000</integer>
<key>Total Time</key><integer>200000</integer>
<key>Persistent ID</key><string>00000000000000A1</string>
<key>Location</key><string>file:///nowhere/song.mp3</string>
</dict></dict>
<key>Playlists</key><array><dict>
<key>Name</key><string>Some List</string>
<key>Playlist Persistent ID</key><string>00000000000000B1</string>
<key>Playlist Items</key><array><dict><key>Track ID</key><integer>1</integer></dict></array>
</dict></array>
</dict></plist>"#;

const PROFILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>id</key><string>TESTDEVICE</string>
<key>name</key><string>Some iPod</string>
<key>model</key><string>iPod</string>
<key>storage</key><dict><key>total</key><integer>16000000000</integer>
<key>free</key><integer>8000000000</integer><key>music</key><integer>0</integer></dict>
</dict></plist>"#;

struct Client {
    home: PathBuf,
    child: Child,
    to: Option<ChildStdin>,
    from: Receiver<Value>,
    /// Events that came while waiting for a reply.
    events: Vec<Value>,
    next: u64,
}

impl Client {
    fn start(name: &str) -> Client {
        let home = std::env::temp_dir().join(format!("bt-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for data in ["Library/Application Support/betterTunes/devices", "data/bettertunes/devices"] {
            std::fs::create_dir_all(home.join(data)).unwrap();
            std::fs::write(home.join(data).join("TESTDEVICE.plist"), PROFILE).unwrap();
        }
        std::fs::write(home.join("library.xml"), LIBRARY).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_bt"))
            .args(["serve", "--library"])
            .arg(home.join("library.xml"))
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let (send, from) = channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let v = serde_json::from_str(&line).expect("only JSON on standard output");
                if send.send(v).is_err() {
                    break;
                }
            }
        });
        Client { home, to: child.stdin.take(), child, from, events: Vec::new(), next: 0 }
    }

    fn receive(&self) -> Value {
        self.from.recv_timeout(Duration::from_secs(20)).expect("an answer")
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params });
        writeln!(self.to.as_mut().unwrap(), "{msg}").unwrap();
        loop {
            let v = self.receive();
            if v["id"] == json!(self.next) {
                return match v.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(v["result"].clone()),
                };
            }
            self.events.push(v);
        }
    }

    /// The next event with this name; those before it are dropped.
    fn event(&mut self, name: &str) -> Value {
        loop {
            let v = if self.events.is_empty() { self.receive() } else { self.events.remove(0) };
            if v["method"] == name {
                return v["params"].clone();
            }
            assert!(v["method"] != "job.finished", "finished before {name}: {v}");
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.to.take());
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[test]
fn answers_about_the_library_and_plans() {
    let mut c = Client::start("library");
    assert_eq!(c.call("server.info", json!({})).unwrap()["protocol"], 1);
    let tracks = c.call("library.tracks", json!({})).unwrap();
    assert_eq!(tracks["tracks"][0]["id"], "00000000000000A1");
    let lists = c.call("library.playlists", Value::Null).unwrap();
    assert_eq!(lists["playlists"][0]["tracks"], json!(["00000000000000A1"]));
    assert_eq!(c.call("library.artwork", json!({ "track": "00000000000000A1" })), Ok(Value::Null));

    // Trying a selection out saves nothing; setting it does.
    let choice = json!({ "device": "TESTDEVICE", "selection": { "genres": ["Pop"] } });
    let plan = c.call("plan.get", choice.clone()).unwrap();
    assert_eq!((&plan["songs"], &plan["fits"]), (&json!(1), &json!(true)));
    let me = json!({ "device": "TESTDEVICE" });
    assert_eq!(c.call("profile.get", me.clone()).unwrap()["selection"]["genres"], json!([]));
    c.call("profile.set", choice).unwrap();
    assert_eq!(c.call("profile.get", me).unwrap()["selection"]["genres"], json!(["Pop"]));

    assert_eq!(c.call("no.such", json!({})).unwrap_err()["code"], -32601);
    assert_eq!(c.call("plan.get", json!({})).unwrap_err()["code"], -32602);
    let commands = c.call("commands.list", json!({})).unwrap();
    let all = commands["commands"].as_array().unwrap();
    assert!(all.iter().any(|x| x["name"] == "sync"));
    assert!(all.iter().all(|x| x["name"] != "serve"));
}

#[test]
fn runs_jobs_with_questions() {
    let mut c = Client::start("jobs");
    let job = c.call("job.start", json!({ "args": ["playlists"], "devices": [] })).unwrap();
    assert!(c.event("job.output")["text"].as_str().unwrap().contains("Some List"));
    let end = c.event("job.finished");
    assert_eq!((&end["job"], &end["ok"]), (&job["job"], &json!(true)));

    // Mistakes in the command come back as messages, not as broken JSON.
    c.call("job.start", json!({ "args": ["sync", "nonsense"], "devices": [] })).unwrap();
    assert!(c.event("job.message")["text"].as_str().unwrap().contains("nonsense"));
    assert_eq!(c.event("job.finished")["code"], 2);

    // Without a device connected, `sync select` works on the saved one.
    let args = json!({
        "args": ["sync", "--device", "TESTDEVICE", "select"], "devices": ["TESTDEVICE"],
    });
    c.call("job.start", args.clone()).unwrap();
    let q = c.event("job.question");
    assert_eq!(q["kind"], "choose_one");
    // One job a device.
    assert_eq!(c.call("job.start", args.clone()).unwrap_err()["code"], 2);
    let listed = c.call("job.list", json!({})).unwrap();
    assert_eq!(listed["jobs"][0]["question"]["question"], q["question"]);
    c.call("job.answer", json!({ "job": q["job"], "question": q["question"], "answer": 0 })).unwrap();
    let q = c.event("job.question");
    assert_eq!(q["kind"], "choose_many");
    c.call("job.answer", json!({ "job": q["job"], "question": q["question"], "answer": [1] })).unwrap();
    assert_eq!(c.event("job.finished")["job"], q["job"]);
    let p = c.call("profile.get", json!({ "device": "TESTDEVICE" })).unwrap();
    assert_eq!(p["selection"]["playlists"][0]["name"], "Some List");

    // Stopped while it waits.
    c.call("job.start", args).unwrap();
    let q = c.event("job.question");
    c.call("job.cancel", json!({ "job": q["job"] })).unwrap();
    assert_eq!(c.event("job.finished")["cancelled"], true);
}
