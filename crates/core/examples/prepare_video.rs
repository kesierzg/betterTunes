//! Makes the device copy of a video, as a sync would:
//! `cargo run --example prepare_video -p bettertunes-core -- VIDEO OUT.m4v [sd|720p|1080p]`
use bettertunes_core::transcode::{prepare_video, VideoTarget};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [source, dest, rest @ ..] = &args[..] else {
        eprintln!("usage: prepare_video VIDEO OUT.m4v [sd|720p|1080p]");
        std::process::exit(2);
    };
    let target = match rest.first().map(String::as_str) {
        Some("720p") => VideoTarget::HD720,
        Some("1080p") => VideoTarget::HD1080,
        _ => VideoTarget::SD,
    };
    if let Err(e) = prepare_video(source.as_ref(), dest.as_ref(), target) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
