//! Saved settings: the server people use, the servers already trusted, the
//! host's nick tokens and the Wayland screen-share permission.

use crate::link::{with_port, Link, DEFAULT_PORT};
use crate::tls;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Server compiled into the app (`SHOULDER_DEFAULT_SERVER=host:port cargo build`),
/// so friends only ever type a nick.
pub const BUILT_IN_SERVER: Option<&str> = option_env!("SHOULDER_DEFAULT_SERVER");

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Config {
    /// Server address or link used when none is given.
    #[serde(default)]
    pub server: Option<String>,
    /// Certificate fingerprints of servers seen before (address -> hex).
    #[serde(default)]
    pub known_servers: BTreeMap<String, String>,
    /// Proves ownership of a nick on a server between sessions (nick -> token).
    #[serde(default)]
    pub host_tokens: BTreeMap<String, String>,
    /// The one nick: what friends type to watch you, and what a host sees
    /// when you watch. Set with `set_nick`; read with `nick()`.
    #[serde(default)]
    pub nick: Option<String>,
    /// Before 0.6 there were two nicks. Still read when `nick` isn't set, and
    /// still written, so an older version keeps working.
    #[serde(default)]
    pub host_nick: Option<String>,
    #[serde(default)]
    pub viewer_nick: Option<String>,
    #[serde(default)]
    pub last_watched: Option<String>,
    /// Hosts watched lately, newest first (at most `RECENT_MAX`), for the
    /// Watch tab's one-click list.
    #[serde(default)]
    pub recent_watched: Vec<String>,
    /// Lets the Wayland portal skip its dialog next time.
    #[serde(default)]
    pub portal_restore_token: Option<String>,
    /// The app's Host screen: stream password, server passwords (server -> password)
    /// and the quality picked last time.
    #[serde(default)]
    pub host_password: Option<String>,
    #[serde(default)]
    pub server_passwords: BTreeMap<String, String>,
    #[serde(default)]
    pub host_quality: Option<Quality>,
    /// The monitor picked last time (Windows; ddagrab's output index).
    #[serde(default)]
    pub host_monitor: Option<u32>,
    #[serde(default)]
    pub host_sound: Option<SoundChoice>,
    /// "Everything except voice chat": known voice chats the host lets friends
    /// hear anyway, and other apps the host counts as voice chat (exe names).
    #[serde(default)]
    pub host_voice_kept: Vec<String>,
    #[serde(default)]
    pub host_voice_added: Vec<String>,
    /// Register global Ctrl+Shift+P pause hotkey on Windows while live (opt-in).
    #[serde(default)]
    pub host_pause_hotkey: bool,
    /// Watching: sound volume 0..=1, and whether it is muted.
    #[serde(default)]
    pub watch_volume: Option<f32>,
    #[serde(default)]
    pub watch_muted: bool,
    /// The camera sent beside the screen (its name), if any.
    #[serde(default)]
    pub host_camera: Option<String>,
    /// The device last sent instead of the screen (its name).
    #[serde(default)]
    pub host_device: Option<String>,
    /// Watching: the host's camera is hidden; which corner it sits in
    /// (0 bottom right, 1 bottom left, 2 top left, 3 top right).
    #[serde(default)]
    pub watch_cam_hidden: bool,
    #[serde(default)]
    pub watch_cam_corner: u8,
    /// Watching: the title bar and the controls stay up instead of hiding.
    #[serde(default)]
    pub watch_bars_pinned: bool,
    /// The first-run screen (server address, password) was answered or skipped.
    #[serde(default)]
    pub setup_done: bool,
    /// The app's language (see `lang.rs`); none follows the system. Text, not an
    /// enum: one from a newer version must not make all the settings unreadable.
    #[serde(default)]
    pub language: Option<String>,
}

/// What sound the Host tab sends.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SoundChoice {
    pub mode: SoundMode,
    /// The apps left out in `Except` mode (executable names, e.g. `Discord.exe`).
    #[serde(default, deserialize_with = "one_or_many")]
    pub except: Vec<String>,
    /// The apps sent in `Only` mode.
    #[serde(default)]
    pub only: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum SoundMode {
    Off,
    /// Everything the computer plays.
    #[default]
    All,
    /// Everything except some apps.
    Except,
    /// Only the chosen apps.
    Only,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Quality {
    /// None: the screen's own resolution.
    pub height: Option<u32>,
    pub fps: u32,
    pub mbps: u32,
}

impl Default for Quality {
    fn default() -> Self {
        Quality { height: Some(1080), fps: 60, mbps: 10 }
    }
}

fn path() -> PathBuf {
    tls::data_dir().join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let p = path();
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    /// Read-modify-write, so concurrent saves of different fields don't clobber each other.
    pub fn update(f: impl FnOnce(&mut Config)) -> Result<()> {
        let mut c = Config::load();
        f(&mut c);
        c.save()
    }

    /// The nick, from before 0.6 too: the hosting nick wins over the watching
    /// one, since it is the one with a claim on the server (`host_tokens`).
    pub fn nick(&self) -> Option<String> {
        self.nick.clone().or_else(|| self.host_nick.clone()).or_else(|| self.viewer_nick.clone())
    }

    pub fn set_nick(&mut self, nick: Option<String>) {
        self.nick = nick.clone();
        self.host_nick = nick.clone();
        self.viewer_nick = nick;
    }

    pub fn default_server(&self) -> Option<String> {
        self.server.clone().or(BUILT_IN_SERVER.map(String::from))
    }

    /// Hosts watched lately, newest first; from before this list, the last one.
    pub fn recent(&self) -> Vec<String> {
        if self.recent_watched.is_empty() {
            self.last_watched.iter().cloned().collect()
        } else {
            self.recent_watched.clone()
        }
    }

    /// `nick` was just watched: first in the list, once, the oldest dropped.
    pub fn watched(&mut self, nick: &str) {
        let mut list = self.recent();
        list.retain(|n| n != nick);
        list.insert(0, nick.to_string());
        list.truncate(RECENT_MAX);
        self.recent_watched = list;
        self.last_watched = Some(nick.to_string());
    }

    /// Takes `nick` off the recent list.
    pub fn forget_watched(&mut self, nick: &str) {
        let mut list = self.recent();
        list.retain(|n| n != nick);
        self.recent_watched = list;
        // Or it would come back from there when the list is empty.
        if self.last_watched.as_deref() == Some(nick) {
            self.last_watched = None;
        }
    }
}

/// How many recent hosts the Watch tab offers.
pub const RECENT_MAX: usize = 5;

/// A server as typed: `host`, `host:port`, or a `shoulder://host:port/#fp=…` link.
#[derive(Clone, Debug)]
pub struct Server {
    pub addr: String,
    pub fp: Option<[u8; 32]>,
}

impl Server {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.is_empty() {
            bail!(tr!(
                "no server set: type the server address (ask whoever runs it)",
                "nenhum servidor definido: digite o endereço (peça a quem cuida dele)",
            ));
        }
        if s.starts_with(crate::link::SCHEME) {
            let l = Link::parse(s)?;
            return Ok(Server { addr: l.addr, fp: Some(l.fp) });
        }
        if s.contains('/') || s.contains(' ') {
            bail!(trf!(
                "{s:?} doesn't look like a server address (expected host or host:port)",
                "{s:?} não parece um endereço de servidor (o esperado é host ou host:porta)",
            ));
        }
        Ok(Server { addr: with_port(s, DEFAULT_PORT), fp: None })
    }

    /// The address as people should type it.
    pub fn display(&self) -> String {
        self.addr
            .strip_suffix(&format!(":{DEFAULT_PORT}"))
            .unwrap_or(&self.addr)
            .to_string()
    }

    /// The server a watch link names, pinned to the link's certificate. With
    /// no server set yet, it becomes this computer's server, so next time the
    /// nick is enough; one already set stays.
    pub fn from_link(l: &crate::link::WatchLink) -> Server {
        let srv = Server { addr: l.addr.clone(), fp: Some(l.fp) };
        let shown = srv.display();
        let _ = Config::update(|c| {
            if c.default_server().is_none() {
                c.server = Some(shown);
                c.known_servers.insert(l.addr.clone(), hex::encode(l.fp));
            }
        });
        srv
    }

    /// Connects, trusting the server's certificate the first time it is seen
    /// (like SSH) and insisting on the same certificate afterwards.
    pub async fn connect(&self) -> Result<(quinn::Endpoint, quinn::Connection)> {
        let known = Config::load()
            .known_servers
            .get(&self.addr)
            .and_then(|h| hex::decode(h).ok())
            .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok());
        let pin = self.fp.or(known);
        let (ep, conn, seen) = tls::connect(&self.addr, pin)
            .await
            .map_err(|e| {
                if format!("{e:#}").contains("does not match") && self.fp.is_none() {
                    e.context(trf!(
                        "the server at {} is not the one this computer met before. If it was \
                         reinstalled, remove it from \"known_servers\" in {}",
                        "o servidor em {} não é o mesmo que este computador conhecia. Se ele foi \
                         reinstalado, remova-o de \"known_servers\" em {}",
                        self.addr,
                        path().display()
                    ))
                } else {
                    e
                }
            })?;
        if known != Some(seen) {
            let (addr, fp) = (self.addr.clone(), hex::encode(seen));
            Config::update(|c| {
                c.known_servers.insert(addr, fp);
            })
            .context(tr!("saving the server's fingerprint", "salvando a impressão digital do servidor"))?;
        }
        Ok((ep, conn))
    }
}

/// Reads a list that older versions saved as a single value (or null).
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::One(s)) => vec![s],
        Some(OneOrMany::Many(v)) => v,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn except_reads_old_and_new() {
        let old: SoundChoice = serde_json::from_str(r#"{"mode":"Except","except":"Discord.exe"}"#).unwrap();
        assert_eq!(old.except, vec!["Discord.exe"]);
        let none: SoundChoice = serde_json::from_str(r#"{"mode":"All","except":null}"#).unwrap();
        assert!(none.except.is_empty());
        let new: SoundChoice = serde_json::from_str(r#"{"mode":"Except","except":["a.exe","b.exe"]}"#).unwrap();
        assert_eq!(new.except.len(), 2);
    }

    #[test]
    fn one_nick_from_the_two_old_ones() {
        let both: Config = serde_json::from_str(r#"{"host_nick":"ivens","viewer_nick":"benchy"}"#).unwrap();
        assert_eq!(both.nick().as_deref(), Some("ivens"));
        let watched_only: Config = serde_json::from_str(r#"{"viewer_nick":"benchy"}"#).unwrap();
        assert_eq!(watched_only.nick().as_deref(), Some("benchy"));
        let mut c: Config = serde_json::from_str(r#"{"nick":"new","host_nick":"ivens"}"#).unwrap();
        assert_eq!(c.nick().as_deref(), Some("new"));
        c.set_nick(Some("x".into()));
        assert_eq!((c.host_nick.as_deref(), c.viewer_nick.as_deref()), (Some("x"), Some("x")));
    }

    #[test]
    fn recent_hosts() {
        let mut c: Config = serde_json::from_str(r#"{"last_watched":"ana"}"#).unwrap();
        assert_eq!(c.recent(), vec!["ana"]);
        for n in ["bob", "cy", "ana", "dee", "eve", "fay"] {
            c.watched(n);
        }
        assert_eq!(c.recent(), vec!["fay", "eve", "dee", "ana", "cy"]);
        c.forget_watched("dee");
        assert_eq!(c.recent(), vec!["fay", "eve", "ana", "cy"]);
        assert_eq!(c.last_watched.as_deref(), Some("fay"));
        for n in ["fay", "eve", "ana", "cy"] {
            c.forget_watched(n);
        }
        assert!(c.recent().is_empty());
    }
}
