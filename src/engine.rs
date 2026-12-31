//! One co-op session, run as a background process so that it outlives the window.
//! Reports through the session log only.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::codes::Keys;
use crate::events::{Event, Log};
use crate::room::{self, Room};
use crate::setup::{self, Settings};

pub const RELEASE: &str = "2.0.3-R6.1";

#[derive(Serialize, Deserialize, Clone)]
pub struct Plan {
    pub data: PathBuf,
    pub game: PathBuf,
    pub profile: PathBuf,
    pub log: PathBuf,
    #[cfg(unix)]
    pub runner: crate::linux::Runner,
}

impl Plan {
    /// Creating this file asks a session that hasn't started the game to stop.
    pub fn stop_file(&self) -> PathBuf {
        self.log.with_extension("stop")
    }
}

/// The running session touches this file. It also works across the Asahi VM boundary.
pub fn running_plan(data: &Path) -> Option<Plan> {
    let file = data.join("running.json");
    let age = SystemTime::now().duration_since(fs::metadata(&file).ok()?.modified().ok()?).unwrap_or_default();
    if age > Duration::from_secs(12) {
        return None;
    }
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

pub fn run(plan: Plan) -> Result<()> {
    let log = Arc::new(Log::open(&plan.log)?);
    if running_plan(&plan.data).is_some() {
        log.write(Event::Error { text: "Co-op is already running.".into() });
        log.write(Event::End);
        return Ok(());
    }
    let file = plan.data.join("running.json");
    let raw = serde_json::to_vec(&plan)?;
    setup::write(&file, &raw)?;
    let beat = file.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(4));
        let _ = fs::write(&beat, &raw);
    });
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    let result = runtime.block_on(session(&plan, log.clone()));
    let _ = fs::remove_file(plan.stop_file());
    if let Err(e) = &result {
        log.write(Event::Error { text: format!("{e:#}") });
    }
    log.write(Event::End);
    let _ = fs::remove_file(&file);
    // The heartbeat thread ends with the process.
    std::process::exit(result.is_err() as i32);
}

async fn session(plan: &Plan, log: Arc<Log>) -> Result<()> {
    let settings = Settings::load(&plan.data);
    let info = setup::game_info(&plan.game, &plan.profile)?;
    log.write(Event::Start {
        release: RELEASE.into(),
        system: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        dlc: info.dlc,
        regulation: hex::encode(info.regulation),
    });
    let me = Keys::derive(&settings.my_code)?;
    let friend = match settings.friend_code.as_str() {
        "" => None,
        code => Some(Keys::derive(code)?),
    };
    let ep = room::builder(&me)?.bind().await.map_err(|e| anyhow::anyhow!("Can't open a network connection. {e}"))?;
    if tokio::time::timeout(Duration::from_secs(30), ep.online()).await.is_err() {
        bail!("Can't reach the connection service. Check your internet connection and try again.");
    }
    log.write(Event::Online);
    let sink = log.clone();
    let room = Room::open(ep, me, friend, info, move |e| sink.write(e));
    let slot = tokio::select! {
        slot = room.ready() => slot?,
        _ = stopped(plan.stop_file()) => {
            room.close().await;
            return Ok(());
        }
    };
    log.write(Event::Ready { slot });
    setup::set_session(&plan.profile, slot, &room.token())?;
    log.write(Event::GameStarting);
    let result = play(plan, slot, &room, log.clone()).await;
    // Don't leave the room's password in the mod's settings.
    let _ = setup::set_password(&plan.profile, &hex::encode(rand::rng().random::<[u8; 8]>()));
    room.close().await;
    log.write(Event::GameExit { code: result? });
    Ok(())
}

async fn stopped(file: PathBuf) {
    while !file.exists() {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[cfg(windows)]
async fn play(plan: &Plan, slot: u8, room: &Arc<Room>, log: Arc<Log>) -> Result<i64> {
    room.connect_game(room::Local::direct(slot, room::PORTS).await?)?;
    let profile = plan.profile.clone();
    tokio::task::spawn_blocking(move || {
        crate::windows::run_game(&profile, || log.write(Event::GameRunning))
    })
    .await
    .context("game watcher stopped")?
}

#[cfg(unix)]
async fn play(plan: &Plan, slot: u8, room: &Arc<Room>, log: Arc<Log>) -> Result<i64> {
    let mut game = crate::linux::start_game(plan, slot).await?;
    room.connect_game(game.local.take().context("no game sockets")?)?;
    let profile = plan.profile.clone();
    tokio::task::spawn_blocking(move || {
        crate::linux::wait_for_game(game, &profile, || log.write(Event::GameRunning))
    })
    .await
    .context("game watcher stopped")?
}
