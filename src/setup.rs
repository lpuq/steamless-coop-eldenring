//! Finds the game and keeps a separate co-op copy of it next to the original.
//! The original game folder is only ever read.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codes;
use crate::room::{GameInfo, PORTS};

pub const PROFILE: &str = "Game-ERSC";
pub const INI: &str = "SeamlessCoop/ersc_settings.ini";
const API: &str = "steam_api64.dll";
const APP_ID: &str = "1245620";
const DLC_ID: &str = "2778580";

// Seamless Co-op 2.0.3 by Yui. Downloaded from the author, never bundled.
const MOD_NAMES: [&str; 2] = ["_ersc_release_2_0_3.zip", "seamless-coop_ersc_release_2_0_3.zip"];
const MOD_URL: &str = "https://github.com/yuiamoroll/EldenRingSeamlessCoopRelease/releases/download/v2.0.3/_ersc_release_2_0_3.zip";
const MOD_SHA: &str = "dd784f4fd1ccfb387e6bc4adf85c6192b4becca47b85414f7275f3a489e773fa";
const MOD_FILES: [(&str, &str); 2] = [
    ("ersc_launcher.exe", "e005b67d0d1d594e1e0571243c3f94acc4e1bb7bfc48af76bad1d1a85b43368b"),
    ("SeamlessCoop/ersc.dll", "2ebde62be864ba3d759728aac44c459f0f813e8b6d7a342304ce68f6513f280c"),
];
// GBE fork, the local Steamworks replacement for private sessions.
const GBE_NAME: &str = "emu-win-release-vs22.7z";
const GBE_URL: &str = "https://github.com/Detanup01/gbe_fork/releases/download/release-2026_09_27/emu-win-release-vs22.7z";
const GBE_SHA: &str = "300186c34f49a9ea75b33ce2af299267cc1dad0225cf45e81a229578d4e11c85";
const GBE_FILE: &str = "release/regular/x64/steam_api64.dll";
const API_SHA: &str = "70d9826a402d3a78b0c07e9f7ea7c6832468a1113013f31ea570fccaa5445ea9";

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub my_code: String,
    pub friend_code: String,
    pub game: Option<PathBuf>,
    /// Windows: the player chose to play without the firewall rules.
    pub skip_firewall: bool,
    /// Windows: rules were added for this co-op copy.
    pub firewall_for: Option<PathBuf>,
}

/// The launcher's own folder for settings and logs, beside the program.
pub fn data_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.parent().context("no program folder")?.join("SteamlessCoop"))
}

impl Settings {
    pub fn load(data: &Path) -> Self {
        fs::read(data.join("settings.json")).ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        fs::create_dir_all(data)?;
        write(&data.join("settings.json"), &serde_json::to_vec_pretty(self)?)
            .context("Can't save settings. Move the launcher to a folder you can write to.")
    }

    /// Fill in missing codes, taking over those from an R5 installation.
    pub fn complete(&mut self) {
        if self.my_code.is_empty() {
            let (mine, friend) = self.game.as_ref()
                .and_then(|g| fs::read_to_string(profile(g).join("steamless-room.conf")).ok())
                .map(|t| r5_codes(&t))
                .unwrap_or_default();
            self.my_code = codes::check(&mine).unwrap_or_else(|_| codes::generate());
            if self.friend_code.is_empty() && friend != self.my_code {
                self.friend_code = codes::check(&friend).unwrap_or_default();
            }
        }
    }
}

fn r5_codes(text: &str) -> (String, String) {
    let field = |name: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string())
            .unwrap_or_default()
    };
    match (field("password"), field("role").to_lowercase().as_str()) {
        (p, "join") if !p.is_empty() => (String::new(), p),
        (p, _) if !p.is_empty() => (p, String::new()),
        _ => (field("host_code"), field("join_code")),
    }
}

// ---- finding the game --------------------------------------------------------------

pub fn profile(game: &Path) -> PathBuf {
    game.with_file_name(PROFILE)
}

/// Accepts the Game folder, its parent, or eldenring.exe. Never the co-op copy.
pub fn game_at(path: &Path) -> Option<PathBuf> {
    let mut dir = path.to_path_buf();
    if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("eldenring.exe")) {
        dir.pop();
    }
    if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(PROFILE)) {
        dir.set_file_name("Game");
    }
    [dir.clone(), dir.join("Game")].into_iter().find(|d| d.join("eldenring.exe").is_file())
}

pub fn find_game(saved: Option<&Path>) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let here = exe.parent()?;
    // The normal case: the ZIP was extracted into the game folder.
    game_at(here)
        .or_else(|| here.parent().and_then(game_at))
        .or_else(|| saved.and_then(game_at))
        .or_else(|| {
            steam_libraries().iter().find_map(|l| game_at(&l.join("steamapps/common/ELDEN RING")))
        })
}

pub fn steam_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    let roots = crate::windows::steam_folders();
    #[cfg(unix)]
    let roots: Vec<PathBuf> = std::env::home_dir().map_or(vec![], |home| {
        [".local/share/Steam", ".steam/steam", ".steam/root", ".var/app/com.valvesoftware.Steam/.local/share/Steam"]
            .map(|p| home.join(p)).to_vec()
    });
    let mut seen = vec![];
    for root in roots.iter().filter_map(|r| fs::canonicalize(r).ok()) {
        if !seen.contains(&root) {
            seen.push(root);
        }
    }
    seen
}

pub fn steam_libraries() -> Vec<PathBuf> {
    let mut libraries = vec![];
    for root in steam_roots() {
        let list = fs::read_to_string(root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
        libraries.push(root);
        libraries.extend(vdf_values(&list, "path").map(|p| PathBuf::from(p.replace("\\\\", "\\"))));
    }
    libraries
}

/// All values of a key in Valve's text format: `"key"  "value"`.
pub fn vdf_values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    text.lines().filter_map(move |line| {
        let mut parts = line.split('"');
        let (_, k, _, v) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        k.eq_ignore_ascii_case(key).then_some(v)
    })
}

/// DLC app IDs named in an app ownership ticket, which Steam signs and keeps on this PC.
/// Only read here. Never stored, logged or sent anywhere.
fn ticket_dlc(ticket: &[u8]) -> Option<Vec<u32>> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(ticket.get(i..i + 4)?.try_into().ok()?));
    let u16_at = |i: usize| Some(u16::from_le_bytes(ticket.get(i..i + 2)?.try_into().ok()?) as usize);
    // Length, version, account, app, two addresses, flags, issue and expiry dates.
    let end = u32_at(0)? as usize;
    if u32_at(4)? != 4 || u32_at(16)?.to_string() != APP_ID || end > ticket.len() {
        return None;
    }
    let mut at = 42 + 4 * u16_at(40)?;
    let count = u16_at(at)?;
    at += 2;
    let mut found = vec![];
    for _ in 0..count {
        found.push(u32_at(at)?);
        at += 6 + 4 * u16_at(at + 4)?;
    }
    (at <= end).then_some(found)
}

/// Every Elden Ring DLC that Steam has on record as owned on this PC.
fn owned_dlc(game: &Path, steam: &[PathBuf]) -> BTreeMap<u32, String> {
    let name = |id: u32| match id {
        1799420 => "ELDEN RING Bonus Gesture".into(),
        2778580 => "ELDEN RING Shadow of the Erdtree".into(),
        2855530 => "ELDEN RING Shadow of the Erdtree Bonus Gesture".into(),
        3655690 => "ELDEN RING Tarnished Pack".into(),
        _ => format!("ELDEN RING DLC {id}"),
    };
    let expansion: u32 = DLC_ID.parse().expect("constant");
    let mut owned = BTreeMap::new();
    for user in steam.iter().filter_map(|r| fs::read_dir(r.join("userdata")).ok()).flatten().flatten() {
        let text = fs::read(user.path().join("config/localconfig.vdf")).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        for id in vdf_values(&text, APP_ID).filter_map(|t| hex::decode(t).ok()).filter_map(|t| ticket_dlc(&t)).flatten() {
            owned.insert(id, name(id));
        }
    }
    // The expansion also needs its files.
    if !game.join("DLC.bdt").is_file() {
        owned.remove(&expansion);
    } else if has_dlc(game) {
        owned.insert(expansion, name(expansion));
    }
    owned
}

/// Steam lists DLC here only once it is owned and installed.
fn has_dlc(game: &Path) -> bool {
    let near = game.ancestors().skip(1).take(3).flat_map(|d| [d.to_path_buf(), d.join("steamapps")]);
    let manifest = format!("appmanifest_{APP_ID}.acf");
    let text = near.map(|d| d.join(&manifest)).find_map(|f| fs::read_to_string(f).ok()).unwrap_or_default();
    vdf_values(&text, "dlcappid").any(|id| id == DLC_ID) && game.join("DLC.bdt").is_file()
}

// ---- files -------------------------------------------------------------------------

pub fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn sha_file(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|d| sha(&d))
}

/// Replaces a file in one step. Other links to the old file keep their contents.
pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    let folder = path.parent().context("no folder")?;
    fs::create_dir_all(folder)?;
    let temp = folder.join(format!(".steamless-{:08x}.tmp", rand::rng().random::<u32>()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&temp)?, data)?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.with_context(|| format!("Can't write {}", path.display()))
}

/// Things that belong to Steam, anti-cheat, co-op mods or this launcher.
fn skipped(name: &str) -> bool {
    let name = name.to_lowercase();
    ["steam", "ersc", "seamlesscoop", "seamless-coop", "_ersc", "easyanticheat", "start_protected_game",
        "onlinefix", "gse saves", "gse_settings", "coldclientloader.ini", GBE_NAME]
        .iter().any(|p| name.starts_with(p))
}

/// Bring the co-op copy in line with the game, including after a game update.
fn sync(from: &Path, to: &Path, top: bool) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if top && skipped(&entry.file_name().to_string_lossy()) {
            continue;
        }
        // R5 linked whole folders. Those are always current.
        if fs::symlink_metadata(&dst).is_ok_and(|m| m.is_symlink()) && dst.exists() {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync(&src, &dst, false)?;
        } else if kind.is_file() {
            let bulky = src.extension().is_some_and(|e| ["bdt", "bk2"].iter().any(|b| e.eq_ignore_ascii_case(b)));
            let new = entry.metadata()?;
            if fs::metadata(&dst).is_ok_and(|old| old.len() == new.len() && same_time(&old, &new)) {
                continue;
            }
            let temp = dst.with_file_name(format!(".steamless-{}.tmp", entry.file_name().to_string_lossy()));
            let _ = fs::remove_file(&temp);
            if bulky {
                share(&src, &temp)?;
            } else {
                fs::copy(&src, &temp).with_context(|| format!("Can't copy {}", src.display()))?;
                let _ = fs::OpenOptions::new().write(true).open(&temp).and_then(|f| f.set_modified(new.modified()?));
            }
            fs::rename(&temp, &dst).with_context(|| format!("Can't update {}. Is the co-op game still running?", dst.display()))?;
        }
    }
    Ok(())
}

fn same_time(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    let (Ok(a), Ok(b)) = (a.modified(), b.modified()) else { return false };
    a.duration_since(b).unwrap_or_else(|e| e.duration()) < Duration::from_secs(2)
}

/// Game archives take tens of gigabytes, so they are linked, not copied.
fn share(src: &Path, dst: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    if crate::linux::clone_file(src, dst).is_ok() {
        return Ok(());
    }
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    return Ok(std::os::unix::fs::symlink(src, dst)?);
    #[cfg(windows)]
    anyhow::bail!("This drive can't share game files between folders. Elden Ring has to be on an NTFS drive.");
}

fn download(url: &str, expected: &str, name: &str) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(180)))
        .build().into();
    let data = agent.get(url).header("User-Agent", "Steamless-Coop/6").call()
        .and_then(|mut r| r.body_mut().with_config().limit(64 << 20).read_to_vec())
        .map_err(|e| anyhow!("Couldn't download {name}. Check your internet connection. ({e})"))?;
    ensure!(sha(&data) == expected, "The download of {name} was changed or damaged. Nothing was installed.");
    Ok(data)
}

/// For downloads too large for memory.
#[cfg(unix)]
pub fn download_file(url: &str, expected: &str, name: &str, to: &Path, cancel: &std::sync::atomic::AtomicBool, progress: &dyn Fn(u64)) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(Some(Duration::from_secs(3 * 3600)))
        .build().into();
    let failed = |e: &dyn std::fmt::Display| anyhow!("Couldn't download {name}. Check your internet connection. ({e})");
    let response = agent.get(url).header("User-Agent", "Steamless-Coop/6").call().map_err(|e| failed(&e))?;
    let total = response.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(600 << 20).max(1);
    let mut from = response.into_body().into_reader();
    let (mut file, mut hash) = (fs::File::create(to)?, Sha256::new());
    let (mut buffer, mut done, mut shown) = (vec![0u8; 1 << 18], 0u64, None);
    loop {
        ensure!(!cancel.load(std::sync::atomic::Ordering::Relaxed), "");
        let n = from.read(&mut buffer).map_err(|e| failed(&e))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut file, &buffer[..n]).context("Can't save the download. Check the free space in your home folder.")?;
        hash.update(&buffer[..n]);
        done += n as u64;
        let percent = (done * 100 / total).min(100);
        if shown.replace(percent) != Some(percent) {
            progress(percent);
        }
    }
    ensure!(hex::encode(hash.finalize()) == expected, "The download of {name} was changed or damaged. Nothing was installed.");
    Ok(())
}

/// A matching file the player already has.
fn local_archive(game: &Path, names: &[&str], expected: &str) -> Option<Vec<u8>> {
    let mut folders = vec![game.to_path_buf()];
    if let Some(home) = std::env::home_dir() {
        folders.push(home.join("Downloads"));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        folders.push(dir.join("SteamlessCoop"));
        folders.push(dir);
    }
    folders.iter().flat_map(|f| names.iter().map(move |n| f.join(n)))
        .filter_map(|p| fs::read(p).ok())
        .find(|d| sha(d) == expected)
}

type Files = BTreeMap<String, Vec<u8>>;

fn mod_complete(dir: &Path) -> bool {
    dir.join(INI).is_file()
        && MOD_FILES.iter().all(|(f, h)| sha_file(&dir.join(f)).as_deref() == Some(h))
}

fn mod_files(game: &Path, say: &dyn Fn(&str)) -> Result<Files> {
    // The mod may already be installed for normal use. Then keep its settings too.
    if mod_complete(game) {
        let mut files = Files::new();
        files.insert("ersc_launcher.exe".into(), fs::read(game.join("ersc_launcher.exe"))?);
        let mut folders = vec![PathBuf::from("SeamlessCoop")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(game.join(&folder))?.flatten() {
                let path = folder.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    if entry.file_name() != "crashdumps" {
                        folders.push(path);
                    }
                } else {
                    files.insert(path.to_string_lossy().replace('\\', "/"), fs::read(entry.path())?);
                }
            }
        }
        return Ok(files);
    }
    let data = match local_archive(game, &MOD_NAMES, MOD_SHA) {
        Some(data) => data,
        None => {
            say("Downloading Seamless Co-op 2.0.3 …");
            download(MOD_URL, MOD_SHA, "Seamless Co-op")?
        }
    };
    let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
    let mut files = Files::new();
    for i in 0..zip.len() {
        let mut item = zip.by_index(i)?;
        if item.is_file() {
            let name = item.enclosed_name().context("Unexpected file in the mod")?;
            let mut raw = vec![];
            item.read_to_end(&mut raw)?;
            files.insert(name.to_string_lossy().replace('\\', "/"), raw);
        }
    }
    Ok(files)
}

fn local_api(game: &Path, say: &dyn Fn(&str)) -> Result<Vec<u8>> {
    let archive = match local_archive(game, &[GBE_NAME], GBE_SHA) {
        Some(data) => data,
        None => {
            say("Downloading the private network component …");
            download(GBE_URL, GBE_SHA, "the private network component")?
        }
    };
    say("Unpacking …");
    let mut reader = sevenz_rust2::ArchiveReader::new(Cursor::new(archive), sevenz_rust2::Password::empty())?;
    let dll = reader.read_file(GBE_FILE)?;
    ensure!(sha(&dll) == API_SHA, "Unexpected private network component.");
    Ok(dll)
}

/// Steamworks interface versions the game was built with. Skips ambiguous ones.
fn interfaces(dll: &[u8]) -> String {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut found: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for text in dll.split(|b| *b == 0) {
        let start = text.iter().rposition(|b| !word(*b)).map_or(0, |i| i + 1);
        let Ok(text) = std::str::from_utf8(&text[start..]) else { continue };
        if text.len() < 9 || !text.bytes().rev().take(3).all(|b| b.is_ascii_digit()) {
            continue;
        }
        let name = &text[..text.len() - 3];
        let steam = name.strip_prefix("Steam").is_some_and(|r| r.bytes().all(|b| b.is_ascii_alphabetic()))
            || name.strip_prefix("STEAM").is_some_and(|r| r.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
        let versions = found.entry(name).or_default();
        if steam && !versions.contains(&text) {
            versions.push(text);
        }
    }
    found.values().filter(|v| v.len() == 1).map(|v| format!("{}\n", v[0])).collect()
}

// ---- the co-op copy ----------------------------------------------------------------

/// Create, repair or update the co-op copy. Quick when nothing changed.
pub fn prepare(game: &Path, old_identity: Option<&Path>, say: &dyn Fn(&str)) -> Result<PathBuf> {
    let done = profile(game);
    let exists = fs::symlink_metadata(&done).is_ok();
    ensure!(
        !exists || (done.join("eldenring.exe").is_file() && done.join("SeamlessCoop").is_dir()),
        "{} exists but isn't a co-op copy of the game. Rename it and try again.", done.display()
    );
    let dir = if exists { done.clone() } else { game.with_file_name("Game-ERSC.partial") };
    if !exists && dir.exists() {
        fs::remove_dir_all(&dir).context("Can't clear an unfinished setup")?;
    }
    say(if exists { "Checking the co-op copy …" } else { "Creating the co-op copy …" });
    // Get everything that can fail for lack of internet before touching the disk.
    let files = if mod_complete(&dir) { Files::new() } else { mod_files(game, say)? };
    let api = match sha_file(&dir.join(API)).as_deref() == Some(API_SHA) && !dir.join(API).is_symlink() {
        true => None,
        false => Some(local_api(game, say)?),
    };
    say(if exists { "Checking the co-op copy …" } else { "Creating the co-op copy …" });
    sync(game, &dir, true)?;
    for (name, data) in files {
        // Never undo the player's own mod settings.
        if name != INI || !dir.join(INI).is_file() {
            write(&dir.join(name), &data)?;
        }
    }
    if let Some(api) = api {
        write(&dir.join(API), &api)?;
    }
    configure(game, &dir, old_identity)?;
    if !exists {
        fs::rename(&dir, &done).context("Can't finish creating the co-op copy")?;
    }
    Ok(done)
}

fn configure(game: &Path, dir: &Path, old_identity: Option<&Path>) -> Result<()> {
    let cfg = dir.join("steam_settings");
    write(&cfg.join("steam_appid.txt"), format!("{APP_ID}\n").as_bytes())?;
    write(&dir.join("steam_appid.txt"), format!("{APP_ID}\n").as_bytes())?;
    // Saves belong to this ID. It must never change once created.
    let user = cfg.join("configs.user.ini");
    if !user.is_file() {
        let data = match old_identity.and_then(|p| fs::read(p).ok()) {
            Some(data) => data,
            None => {
                let id = 76561197960265729u64 + rand::rng().random_range(0..(1u64 << 31) - 1);
                format!("[user::general]\naccount_name=Tarnished{:05}\naccount_steamid={id}\n\
                         [user::saves]\nlocal_save_path=./ERSC-Local\n", id % 100000).into_bytes()
            }
        };
        write(&user, &data)?;
    }
    let dlc: String = owned_dlc(game, &steam_roots()).iter().map(|(id, name)| format!("{id}={name}\n")).collect();
    write(&cfg.join("configs.app.ini"), format!("[app::dlcs]\nunlock_all=0\n{dlc}").as_bytes())?;
    let list = cfg.join("steam_interfaces.txt");
    if !list.is_file() {
        let original = fs::read(game.join(API)).unwrap_or_default();
        let emulator = original.windows(14).any(|w| w == b"steam_settings");
        let versions = interfaces(&original);
        if !emulator && !versions.is_empty() {
            write(&list, versions.as_bytes())?;
        }
    }
    write(&dir.join(".ersc-profile.json"), b"{\"release\": \"R6\"}\n")
}

pub fn game_info(game: &Path, profile: &Path) -> Result<GameInfo> {
    let data = fs::read(profile.join("regulation.bin")).context("The game is missing regulation.bin")?;
    Ok(GameInfo { dlc: owned_dlc(game, &steam_roots()).contains_key(&DLC_ID.parse()?), regulation: Sha256::digest(&data)[..8].try_into()? })
}

/// Point this copy at its slot and the bridge at the other two.
pub fn set_session(profile: &Path, slot: u8, token: &[u8; 16]) -> Result<()> {
    let cfg = profile.join("steam_settings");
    let port = PORTS[slot as usize];
    write(&cfg.join("configs.main.ini"), format!(
        "[main::connectivity]\nlisten_port={port}\ndisable_networking=0\noffline=0\ndisable_lobby_creation=0\n").as_bytes())?;
    let peers: String = PORTS.iter().filter(|p| **p != port).map(|p| format!("127.0.0.1:{p}\n")).collect();
    write(&cfg.join("custom_broadcasts.txt"), peers.as_bytes())?;
    set_password(profile, &codes::game_password(token))
}

/// Changes only the mod's password line.
pub fn set_password(profile: &Path, password: &str) -> Result<()> {
    let path = profile.join(INI);
    let text = fs::read(&path).context("The mod's settings file is missing")?;
    let mut count = 0;
    let lines: Vec<Vec<u8>> = text.split(|b| *b == b'\n').map(|line| {
        let key = line.split(|b| *b == b'=').next().unwrap_or_default().trim_ascii();
        if key == b"cooppassword" && line.contains(&b'=') {
            count += 1;
            let end = if line.ends_with(b"\r") { "\r" } else { "" };
            format!("cooppassword = {password}{end}").into_bytes()
        } else {
            line.to_vec()
        }
    }).collect();
    ensure!(count == 1, "The mod's settings file has no single cooppassword line.");
    write(&path, &lines.join(&b'\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    fn temp() -> Temp {
        let dir = std::env::temp_dir().join(format!("steamless-{:x}", rand::rng().random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }
    fn put(path: PathBuf, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    #[test]
    fn copies_updates_and_leaves_the_original_alone() {
        let t = temp();
        let (game, copy) = (t.0.join("Game"), t.0.join(PROFILE));
        for f in ["eldenring.exe", "regulation.bin", "Data0.bdt", "sd/sd.bdt", "menu/a.txt"] {
            put(game.join(f), b"one");
        }
        for f in ["steam_api64.dll", "steamless_launcher.exe", "SteamlessCoop/settings.json", "EasyAntiCheat/x",
            "SeamlessCoop/ersc.dll", "ersc_launcher.exe", "seamless-coop_ersc_release_2_0_3.zip"] {
            put(game.join(f), b"never copied");
        }
        sync(&game, &copy, true).unwrap();
        let mut names: Vec<_> = fs::read_dir(&copy).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["Data0.bdt", "eldenring.exe", "menu", "regulation.bin", "sd"]);
        // A game update reaches the copy. Files the player added there stay.
        put(copy.join("own.txt"), b"mine");
        put(game.join("eldenring.exe"), b"two!");
        put(game.join("sd/new.bdt"), b"new");
        sync(&game, &copy, true).unwrap();
        assert_eq!(fs::read(copy.join("eldenring.exe")).unwrap(), b"two!");
        assert_eq!(fs::read(copy.join("sd/new.bdt")).unwrap(), b"new");
        assert_eq!(fs::read(copy.join("own.txt")).unwrap(), b"mine");
        // Writing to the copy must not reach the original.
        write(&copy.join("regulation.bin"), b"changed").unwrap();
        assert_eq!(fs::read(game.join("regulation.bin")).unwrap(), b"one");
    }

    #[test]
    fn dlc_needs_steams_record() {
        let t = temp();
        let game = t.0.join("steamapps/common/ELDEN RING/Game");
        put(game.join("DLC.bdt"), b"x");
        assert!(!has_dlc(&game));
        let manifest = t.0.join("steamapps/appmanifest_1245620.acf");
        put(manifest.clone(), b"\"InstalledDepots\"\n\t\"1245621\"\n");
        assert!(!has_dlc(&game));
        put(manifest, b"\t\t\t\"dlcappid\"\t\t\"2778580\"\n");
        assert!(has_dlc(&game));
    }

    #[test]
    fn dlc_from_steams_ticket() {
        let ticket = |app: u32, dlc: &[u32]| {
            let mut t = [0u32, 4, 1, 2, app, 0, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
            t.extend([1, 0, 9, 9, 9, 9]); // one licence
            t.extend((dlc.len() as u16).to_le_bytes());
            for id in dlc {
                t.extend(id.to_le_bytes());
                t.extend([1, 0, 8, 8, 8, 8]);
            }
            t.extend([0, 0]);
            let len = t.len() as u32;
            t[..4].copy_from_slice(&len.to_le_bytes());
            t.extend([7; 128]); // signature
            t
        };
        assert_eq!(ticket_dlc(&ticket(1245620, &[2778580, 3655690])).unwrap(), [2778580, 3655690]);
        assert!(ticket_dlc(&ticket(1245620, &[])).unwrap().is_empty());
        assert!(ticket_dlc(&ticket(440, &[2778580])).is_none());
        let whole = ticket(1245620, &[2778580]);
        for cut in 0..60 {
            assert!(ticket_dlc(&whole[..cut]).is_none());
        }
        let t = temp();
        let (game, steam) = (t.0.join("Game"), t.0.join("Steam"));
        let text = format!("\"apptickets\"\n{{\n\"1245620\"\t\t\"{}\"\n}}\n", hex::encode(ticket(1245620, &[2778580, 3655690])));
        put(steam.join("userdata/1/config/localconfig.vdf"), text.as_bytes());
        let ids = |g: &Path| owned_dlc(g, &[steam.clone()]).into_keys().collect::<Vec<_>>();
        assert_eq!(ids(&game), [3655690]); // expansion owned, not installed
        put(game.join("DLC.bdt"), b"x");
        assert_eq!(ids(&game), [2778580, 3655690]);
    }

    #[test]
    fn sessions_and_passwords() {
        let t = temp();
        put(t.0.join(INI), b"[PASSWORD]\r\n; cooppassword\r\ncooppassword = \r\nallow_invaders = 1\r\n");
        set_session(&t.0, 1, &[1; 16]).unwrap();
        let ini = fs::read_to_string(t.0.join(INI)).unwrap();
        let expected = codes::game_password(&[1; 16]);
        assert_eq!(ini, format!("[PASSWORD]\r\n; cooppassword\r\ncooppassword = {expected}\r\nallow_invaders = 1\r\n"));
        let peers = fs::read_to_string(t.0.join("steam_settings/custom_broadcasts.txt")).unwrap();
        assert_eq!(peers, "127.0.0.1:47584\n127.0.0.1:47586\n");
    }

    #[test]
    fn old_codes_and_interfaces() {
        assert_eq!(r5_codes("# x\nhost_code = abc\njoin_code =\n"), ("abc".into(), "".into()));
        assert_eq!(r5_codes("password = 'pw'\nrole = join"), ("".into(), "pw".into()));
        assert_eq!(r5_codes("password = pw\nrole = ask"), ("pw".into(), "".into()));
        let dll = b"junk\0SteamUser021\0STEAMAPPS_INTERFACE_VERSION008\0SteamUtils009\0SteamUtils010\0Steam12\0";
        assert_eq!(interfaces(dll), "STEAMAPPS_INTERFACE_VERSION008\nSteamUser021\n");
    }

    /// Uses the real downloads. Run with: cargo test -- --ignored
    #[test]
    #[ignore]
    fn full_setup_with_real_downloads() {
        let t = temp();
        let game = t.0.join("Game");
        put(game.join("eldenring.exe"), b"exe");
        put(game.join("regulation.bin"), b"reg");
        let copy = prepare(&game, None, &|s| println!("{s}")).unwrap();
        assert!(mod_complete(&copy));
        assert_eq!(sha_file(&copy.join(API)).unwrap(), API_SHA);
        let id = fs::read(copy.join("steam_settings/configs.user.ini")).unwrap();
        prepare(&game, None, &|s| assert!(!s.contains("Download"))).unwrap();
        assert_eq!(fs::read(copy.join("steam_settings/configs.user.ini")).unwrap(), id);
        assert!(!t.0.join("Game-ERSC.partial").exists());
    }
}
