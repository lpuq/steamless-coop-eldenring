//! Session events. The launcher window reads them from the session log, so one file
//! serves both. Never add codes, identities, addresses or file paths to an event.
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Start { release: String, system: String, dlc: bool, regulation: String },
    Online,
    Searching,
    Reconnecting,
    /// The slot of this PC. The host has slot 0.
    Ready { slot: u8 },
    Joined { slot: u8 },
    Left { slot: u8 },
    Route { slot: u8, direct: bool },
    Mismatch { slot: u8, dlc: bool, game: bool },
    Hint { text: String },
    GameStarting,
    GameRunning,
    LocalTraffic,
    RemoteTraffic,
    GameExit { code: i64 },
    Error { text: String },
    End,
}

#[derive(Serialize, Deserialize)]
struct Line {
    ms: u64,
    #[serde(flatten)]
    event: Event,
}

pub struct Log(Mutex<File>);

const KEEP: usize = 20;

impl Log {
    /// Creates the file for a new session and removes the oldest ones.
    pub fn create(folder: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(folder)?;
        let mut old: Vec<_> = std::fs::read_dir(folder)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with("session-") && n.ends_with(".log")
            }))
            .collect();
        old.sort();
        for path in old.iter().take((old.len() + 1).saturating_sub(KEEP)) {
            let _ = std::fs::remove_file(path);
        }
        let path = folder.join(format!("session-{:013}.log", now()));
        File::create_new(&path)?;
        Ok(path)
    }

    pub fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self(Mutex::new(OpenOptions::new().append(true).open(path)?)))
    }

    pub fn write(&self, event: Event) {
        if let Ok(mut line) = serde_json::to_vec(&Line { ms: now(), event }) {
            line.push(b'\n');
            let _ = self.0.lock().unwrap().write_all(&line);
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Reads events that were added since the last call.
pub struct Tail {
    path: PathBuf,
    at: u64,
}

impl Tail {
    pub fn new(path: PathBuf) -> Self {
        Self { path, at: 0 }
    }

    pub fn read(&mut self) -> Vec<Event> {
        let mut raw = vec![];
        let read = File::open(&self.path).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.at))?;
            f.read_to_end(&mut raw)
        });
        let Some(end) = raw.iter().rposition(|b| *b == b'\n').filter(|_| read.is_ok()) else {
            return vec![];
        };
        self.at += end as u64 + 1;
        raw[..end].split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Line>(l).ok())
            .map(|l| l.event)
            .collect()
    }
}
