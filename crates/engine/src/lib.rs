//! The betterTunes engine: everything `bt` does (syncing, backups, apps,
//! the jailbreak, files, device information), for any front end.
//!
//! A front end sets its [`host::Host`] first: that's how the engine asks
//! questions, reports progress and prints messages. Without one it asks
//! nothing and prints to standard error and output.

pub mod api;
pub mod apps;
pub mod afc2;
pub mod archived;
pub mod backupall;
pub mod books;
pub mod classic;
pub mod decrypt;
pub mod device;
pub mod deviceinfo;
pub mod devicelibrary;
pub mod devicemusic;
pub mod dump;
pub mod files;
pub mod fullbackup;
pub mod host;
pub mod identifiers;
pub mod iphone3;
pub mod itlp;
pub mod jailbreak;
pub mod keychain;
pub mod library;
pub mod media;
pub mod applebackup;
pub mod mediacopy;
pub mod navidrome;
pub mod phone;
pub mod photodb;
pub mod pim;
pub mod progress;
pub mod pull;
pub mod push;
pub mod settings;
pub mod ssh;
pub mod ipas;
pub mod ondevice;
pub mod store;
pub mod sync;
pub mod tones;
pub mod transfer;
pub mod watch;
