//! Linux: run the game through Lutris or Proton, in a network namespace of its own.
//! Steam is never required.
//!
//! The game only sees a private loopback. The room's local sockets are created in
//! there and handed to the session process outside, which has internet access.
//! No administrator rights or firewall rules are needed.
use std::fs;
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};
use nix::sys::socket::{ControlMessage, ControlMessageOwned, MsgFlags, recvmsg, sendmsg};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::Plan;
use crate::room::{Local, PORTS};
use crate::setup;

const WAIT: &[u8] = include_bytes!("../assets/SteamlessWait.exe");
const WAIT_NAME: &str = "SteamlessWait.exe";
const WAIT_LOG: &str = "SteamlessWait.log";

const LUTRIS_APP: &str = "net.lutris.Lutris";
const LUTRIS_SCRIPT: &str = include_str!("lutris.py");

// For players without Lutris and Steam. Works on its own, without a Steam account.
const GE_NAME: &str = "GE-Proton11-20";
const GE_URL: &str = "https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-20/GE-Proton11-20-x86_64.tar.gz";
const GE_SHA: &str = "7a5212a5ef8329daebd726afa45db6281f8e9d7d7b1f9da17db3020f8c22bff1";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Runner {
    pub prefix: PathBuf,
    pub with: With,
    /// Asahi: the game needs a small VM with 4K pages.
    pub vm: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum With {
    Proton { proton: PathBuf, steam: PathBuf, runtime: Option<PathBuf> },
    Lutris { flatpak: bool, id: String, base: PathBuf, program: PathBuf, server: PathBuf },
}

pub fn clone_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let from = fs::File::open(src)?;
    let to = fs::File::create_new(dst)?;
    // SAFETY: both descriptors are open files.
    if unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) } != 0 {
        let error = std::io::Error::last_os_error();
        let _ = fs::remove_file(dst);
        return Err(error);
    }
    to.set_modified(from.metadata()?.modified()?)
}

pub fn steam_running() -> bool {
    fs::read_dir("/proc").into_iter().flatten().flatten()
        .any(|p| fs::read_to_string(p.path().join("comm")).is_ok_and(|n| n.trim() == "steam"))
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Decide how to run the game: whatever the player's co-op saves already use, then
/// Lutris, then a Proton that is already here, then a downloaded one.
pub fn find_runner(game: &Path, say: &dyn Fn(&str), cancel: &AtomicBool) -> Result<Runner> {
    let vm = cfg!(target_arch = "aarch64");
    ensure!(!vm || on_path("muvm"), "Install muvm to play on this computer. On Fedora: sudo dnf install muvm");
    let id = &hex::encode(Sha256::digest(game.as_os_str().as_encoded_bytes()))[..16];
    let home = std::env::home_dir().context("no home folder")?;
    let xdg = |var, or: &str| std::env::var_os(var).map_or(home.join(or), PathBuf::from).join("steamless-coop");
    let data = xdg("XDG_DATA_HOME", ".local/share");
    let beside = game.with_file_name("Proton-ERSC");
    let prefix = if vm || beside.is_dir() { beside } else { data.join(format!("compatdata/runner-{id}")) };
    // Written by R5: "lutris", or the path of a Proton.
    let before = fs::read_to_string(xdg("XDG_CONFIG_HOME", ".config").join(format!("runner-{id}.txt"))).unwrap_or_default();
    let before = before.trim();

    let base = data.join(format!("lutris/{id}"));
    let used_lutris = before == "lutris" || base.join("prefix").is_dir();
    // Lutris has no build for Asahi.
    if (used_lutris || !prefix.join("pfx").is_dir()) && (!vm || std::env::var_os("STEAMLESS_TEST_LUTRIS").is_some()) {
        if let Some(flatpak) = find_lutris(&home) {
            say("Getting Lutris ready…");
            match prepare_lutris(flatpak, game, &base, say) {
                Ok(runner) => return Ok(runner),
                // Don't start with a different set of saves.
                Err(error) if used_lutris => return Err(error),
                Err(error) => eprintln!("Not using Lutris: {error:#}"),
            }
        }
    }

    let (proton, runtime) = match installed_proton(before, vm) {
        Some(found) => found,
        None => (download_proton(&data, say, cancel)?, None),
    };
    // Proton wants a Steam folder but does without its contents.
    let steam = match setup::steam_roots().into_iter().next() {
        Some(steam) => steam,
        None => {
            let empty = data.join("no-steam");
            fs::create_dir_all(&empty)?;
            empty
        }
    };
    Ok(Runner { prefix, with: With::Proton { proton, steam, runtime }, vm })
}

/// Whether Lutris is here, and if so whether as a Flatpak.
fn find_lutris(home: &Path) -> Option<bool> {
    let user = std::env::var_os("FLATPAK_USER_DIR").map_or(home.join(".local/share/flatpak"), PathBuf::from);
    let app = |root: &Path| root.join("app").join(LUTRIS_APP).join("current").exists();
    if on_path("flatpak") && (app(&user) || app(Path::new("/var/lib/flatpak"))) {
        return Some(true);
    }
    on_path("lutris").then_some(false)
}

fn prepare_lutris(flatpak: bool, game: &Path, base: &Path, say: &dyn Fn(&str)) -> Result<Runner> {
    fs::create_dir_all(base)?;
    let job = serde_json::json!({ "game": game, "profile": setup::profile(game), "base": base, "script": LUTRIS_SCRIPT });
    let mut c = if flatpak {
        let mut c = Command::new("flatpak");
        c.args(["run", "--die-with-parent", "--command=python3"])
            .arg(share(game, ":ro")?).arg(share(base, "")?).arg(LUTRIS_APP);
        c
    } else {
        Command::new("python3")
    };
    let errors = base.join("prepare.log");
    let mut child = c.arg("-c").arg(LUTRIS_SCRIPT).arg(job.to_string())
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(fs::File::create(&errors)?)
        .spawn().context("Can't start Lutris")?;
    let mut result = None;
    for line in std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().context("no output")?)) {
        let line = line?;
        if let Some(text) = line.strip_prefix("steamless-say:") {
            say(text);
        } else if let Some(json) = line.strip_prefix("steamless:") {
            result = Some(serde_json::from_str::<serde_json::Value>(json)?);
        }
    }
    child.wait()?;
    let Some(result) = result else {
        let log = fs::read_to_string(&errors).unwrap_or_default();
        bail!("Lutris didn't answer. {}", log.lines().last().unwrap_or_default());
    };
    if let Some(error) = result["error"].as_str() {
        bail!("{error}");
    }
    let text = |key: &str| result[key].as_str().map(String::from).with_context(|| format!("Lutris gave no {key}"));
    Ok(Runner {
        prefix: text("prefix")?.into(),
        with: With::Lutris { flatpak, id: text("id")?, base: base.into(), program: text("lutris")?.into(), server: text("server")?.into() },
        vm: false,
    })
}

/// Give the Flatpak access to a folder, wherever it is.
fn share(path: &Path, mode: &str) -> Result<String> {
    let path = path.to_str().context("Use a simpler folder name for the game.")?;
    Ok(format!("--filesystem={}{mode}", path.replace('\\', "\\\\").replace(':', "\\:")))
}

/// The best Proton that Steam has installed, with the runtime it needs.
fn installed_proton(before: &str, vm: bool) -> Option<(PathBuf, Option<PathBuf>)> {
    let libraries = setup::steam_libraries();
    let runtime = |app: &str| -> Option<PathBuf> {
        let folders: &[&str] = match app {
            "1628350" => &["SteamLinuxRuntime_sniper"],
            "1391110" => &["SteamLinuxRuntime_soldier"],
            "4183110" => &["SteamLinuxRuntime_4", "SteamLinuxRuntime_steamrt4"],
            _ => &[],
        };
        libraries.iter().find_map(|l| {
            let manifest = fs::read_to_string(l.join(format!("steamapps/appmanifest_{app}.acf"))).unwrap_or_default();
            let mut names: Vec<&str> = setup::vdf_values(&manifest, "installdir").collect();
            names.extend(folders);
            names.iter().map(|n| l.join("steamapps/common").join(n).join("_v2-entry-point")).find(|p| p.is_file())
        })
    };
    let mut found = vec![];
    for library in &libraries {
        for folder in [library.join("steamapps/common"), library.join("compatibilitytools.d")] {
            for tool in fs::read_dir(folder).into_iter().flatten().flatten() {
                let proton = tool.path().join("proton");
                let wine = tool.path().join("files/bin");
                if !proton.is_file() || !(wine.join("wine").is_file() || wine.join("wine64").is_file()) {
                    continue;
                }
                let name = tool.file_name().to_string_lossy().to_lowercase();
                let manifest = fs::read_to_string(tool.path().join("toolmanifest.vdf")).unwrap_or_default();
                let needs = setup::vdf_values(&manifest, "require_tool_appid").next().unwrap_or("1628350").to_string();
                let runtime = if vm { None } else { runtime(&needs) };
                let rank = (
                    proton.to_string_lossy() == before,
                    name.contains("experimental"),
                    fs::metadata(&proton).and_then(|m| m.modified()).ok(),
                );
                if vm || runtime.is_some() {
                    found.push((rank, proton, runtime));
                }
            }
        }
    }
    found.into_iter().max_by(|a, b| a.0.cmp(&b.0)).map(|(_, proton, runtime)| (proton, runtime))
}

fn download_proton(data: &Path, say: &dyn Fn(&str), cancel: &AtomicBool) -> Result<PathBuf> {
    let folder = data.join(GE_NAME);
    let proton = folder.join("proton");
    if proton.is_file() {
        return Ok(proton);
    }
    let temp = data.join(format!(".{GE_NAME}.part"));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp)?;
    let result = (|| {
        let archive = temp.join("proton.tar.gz");
        setup::download_file(GE_URL, GE_SHA, GE_NAME, &archive, cancel, &|percent| {
            say(&format!("Downloading {GE_NAME} (once)… {percent}%"));
        })?;
        say(&format!("Unpacking {GE_NAME}…"));
        let done = Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&temp).status().context("Can't run tar")?;
        // The folder inside is named after the version and, lately, the architecture.
        let inner = fs::read_dir(&temp)?.flatten().map(|e| e.path()).find(|p| p.join("proton").is_file());
        ensure!(done.success(), "Couldn't unpack {GE_NAME}. Check the free space in your home folder.");
        fs::rename(inner.context("GE-Proton is incomplete")?, &folder)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temp);
    result.map(|()| proton)
}

/// R5 could keep the player's identity inside the prefix.
pub fn old_identity(runner: &Runner) -> Option<PathBuf> {
    let users = match runner.with {
        With::Proton { .. } => runner.prefix.join("pfx/drive_c/users"),
        With::Lutris { .. } => runner.prefix.join("drive_c/users"),
    };
    fs::read_dir(users).ok()?.flatten()
        .map(|u| u.path().join("AppData/Roaming/GSE Saves/settings/configs.user.ini"))
        .find(|p| p.is_file())
}

/// MiB of system and graphics memory for the VM. R5 used 8192 and 4608 everywhere, which
/// leaves the game almost nothing spare. The VM only takes what it uses.
fn vm_memory(meminfo: &str) -> (u64, u64) {
    let total = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|l| l.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map_or(16384, |kb| kb / 1024);
    ((total * 65 / 100).clamp(8192, 16384), (total * 30 / 100).clamp(4608, 8192))
}

pub fn start_session(plan: &Plan) -> Result<Child> {
    let exe = std::env::current_exe()?;
    let mut command = if plan.runner.vm {
        let mut c = Command::new("muvm");
        let (mem, vram) = vm_memory(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
        c.arg(format!("--mem={mem}")).arg(format!("--vram={vram}")).arg("--").arg(exe);
        c
    } else {
        Command::new(exe)
    };
    command.arg("session").arg(serde_json::to_string(plan)?)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0);
    command.spawn().context("Can't start the co-op session")
}

pub struct Game {
    child: Child,
    /// Ends whatever Wine leaves behind in the co-op prefix, and nothing else.
    cleanup: Command,
    pub local: Option<Local>,
    lutris_log: Option<PathBuf>,
}

/// Why Lutris gave up, in its own words.
fn lutris_reason(log: &str) -> Option<&str> {
    log.lines().rev().find_map(|l| l.split_once("Unable to launch game: ")).map(|(_, reason)| reason.trim())
}

pub async fn start_game(plan: &Plan, slot: u8) -> Result<Game> {
    let (r, dir) = (&plan.runner, &plan.profile);
    let helper = dir.join(WAIT_NAME);
    if fs::read(&helper).ok().as_deref() != Some(WAIT) {
        setup::write(&helper, WAIT)?;
    }
    let _ = fs::remove_file(dir.join(WAIT_LOG));
    fs::create_dir_all(&r.prefix)?;

    let (ours, theirs) = UnixStream::pair()?;
    let fd = theirs.as_raw_fd();
    let mut c = Command::new(std::env::current_exe()?);
    c.arg("sandbox").arg(fd.to_string()).arg(slot.to_string()).arg(&plan.game);
    c.current_dir(dir).env_remove("WINEPREFIX").env("SC_R3_COMPARE", "0");
    let mut cleanup;
    let mut lutris_log = None;
    match &r.with {
        With::Proton { proton, steam, runtime } => {
            if let Some(runtime) = runtime {
                c.arg(runtime).args(["--verb=waitforexitandrun", "--"]);
            }
            c.arg(proton).arg("waitforexitandrun").arg(&helper);
            let mounts = [&plan.game, dir, &proton.parent().context("proton")?.to_path_buf(), &r.prefix, steam];
            c.env("STEAM_COMPAT_DATA_PATH", &r.prefix)
                .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam)
                .env("STEAM_COMPAT_INSTALL_PATH", dir)
                .env("STEAM_COMPAT_MOUNTS", std::env::join_paths(mounts).context("Folder names can't contain a colon.")?)
                .env("STEAM_COMPAT_APP_ID", "1245620")
                .env("SteamAppId", "1245620")
                .env("SteamGameId", "1245620")
                .env("WINEDLLOVERRIDES", "steam_api64=n")
                .env("PROTON_USE_XALIA", "0")
                // GE-Proton's fixes for this game are about anti-cheat, and go online.
                .env("PROTONFIXES_DISABLE", "1");
            if let Ok(more) = std::env::var("STEAMLESS_TEST_OVERRIDES") {
                c.env("WINEDLLOVERRIDES", format!("steam_api64=n;{more}"));
            }
            cleanup = Command::new(proton.with_file_name("files/bin/wineserver"));
            cleanup.env("WINEPREFIX", r.prefix.join("pfx"));
        }
        With::Lutris { flatpak, id, base, program, server } => {
            // Without the desktop's message bus this Lutris is independent of one that is
            // already open. Otherwise it would hand the game over to that one, outside
            // the private network.
            if *flatpak {
                c.args(["flatpak", "run", "--die-with-parent", "--no-session-bus", "--command=env"])
                    .arg(share(&plan.game, ":ro")?).arg(share(dir, "")?).arg(share(&r.prefix, "")?).arg(share(base, "")?)
                    .arg(LUTRIS_APP);
            } else {
                c.arg("env").arg("DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent");
            }
            for (name, folder) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache")] {
                let mut value = std::ffi::OsString::from(format!("{name}="));
                value.push(base.join(folder));
                c.arg(value);
            }
            c.args(["LUTRIS_SKIP_INIT=1", "SC_R3_COMPARE=0"]).arg(program).arg("-d").arg(format!("lutris:rungameid/{id}"));
            let path = base.join("lutris.log");
            let log = fs::File::create(&path)?;
            lutris_log = Some(path);
            c.stdout(log.try_clone()?).stderr(log);
            // Ending the Flatpak ends everything in it.
            cleanup = Command::new(if *flatpak { Path::new("true") } else { server });
            cleanup.env("WINEPREFIX", &r.prefix);
        }
    }
    cleanup.arg("-k").stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: fcntl is async-signal-safe. Only this one socket is passed on.
    unsafe {
        c.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        });
    }
    let mut child = c.spawn().context("Can't start the game")?;
    drop(theirs);
    ours.set_read_timeout(Some(Duration::from_secs(20)))?;
    let received = receive(&ours, 4);
    let mut fds = match received {
        Ok(fds) if fds.len() == 4 => fds.into_iter(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Linux didn't allow a private network for the game. Your system may restrict user namespaces. See README.txt.");
        }
    };
    let peers: Vec<u8> = (0..3).filter(|p| *p != slot).collect();
    let (mut udp, mut tcp) = (vec![], vec![]);
    for peer in &peers {
        let socket = UdpSocket::from(fds.next().unwrap());
        socket.set_nonblocking(true)?;
        udp.push((*peer, tokio::net::UdpSocket::from_std(socket)?));
    }
    for peer in &peers {
        let socket = TcpListener::from(fds.next().unwrap());
        socket.set_nonblocking(true)?;
        tcp.push((*peer, tokio::net::TcpListener::from_std(socket)?));
    }
    let broker = Mutex::new(ours);
    let dial = Box::new(move || {
        let mut socket = broker.lock().unwrap();
        socket.write_all(b"T")?;
        receive(&socket, 1)?.pop().map(TcpStream::from).ok_or(std::io::ErrorKind::ConnectionRefused.into())
    });
    Ok(Game { child, cleanup, local: Some(Local { ports: PORTS, udp, tcp, dial }), lutris_log })
}

pub fn wait_for_game(mut game: Game, profile: &Path, running: impl Fn()) -> Result<i64> {
    let mut seen = false;
    let mut left: Option<Instant> = None;
    let begin = Instant::now();
    let status = loop {
        let log = fs::read_to_string(profile.join(WAIT_LOG)).unwrap_or_default();
        if !seen && log.contains("game detected") {
            seen = true;
            running();
        }
        if let Some(status) = game.child.try_wait()? {
            break status;
        }
        // Background programs in the prefix can outlive the game and keep Proton waiting.
        if left.is_none() && log.contains("game exit") {
            left = Some(Instant::now());
        }
        // Creating the Windows folder on first start can take a few minutes.
        if !seen && !log.contains("co-op start") && begin.elapsed() > Duration::from_secs(300) {
            let _ = game.child.kill();
            let _ = game.child.wait();
            bail!("The game didn't start within five minutes. See README.txt.");
        }
        match left.map(|t| t.elapsed().as_secs()) {
            Some(8) => drop(game.cleanup.status()),
            Some(20..) => drop(game.child.kill()),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let log = fs::read_to_string(profile.join(WAIT_LOG)).unwrap_or_default();
    if !log.contains("game detected")
        && let Some(reason) = game.lutris_log.and_then(|p| fs::read(p).ok())
            .and_then(|l| lutris_reason(&String::from_utf8_lossy(&l)).map(String::from))
    {
        bail!("Lutris couldn't start the game. {reason}");
    }
    ensure!(log.contains("game detected"), "The game didn't start ({status}). See README.txt.");
    let code = log.lines().find(|l| l.contains("game exit")).and_then(|l| l.rsplit("0x").next())
        .and_then(|h| i64::from_str_radix(h.trim(), 16).ok());
    Ok(code.unwrap_or(-1))
}

// ---- inside the namespace ----------------------------------------------------------

/// `sandbox <socket> <slot> <game folder> <command…>`. Must run before any thread starts.
pub fn sandbox(args: &[std::ffi::OsString]) -> Result<i32> {
    let number = |i: usize| -> Result<i32> { Ok(args[i].to_str().context("argument")?.parse()?) };
    ensure!(args.len() > 3, "missing arguments");
    let (fd, slot) = (number(0)?, number(1)? as usize);
    // SAFETY: the parent passed us this descriptor and nothing else uses it.
    let mut link = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: as above. The game must not inherit it.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };

    let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
    unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNET | CloneFlags::CLONE_NEWNS)?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1"))?;
    fs::write("/proc/self/gid_map", format!("{gid} {gid} 1"))?;
    network().context("private network")?;
    let _ = protect(Path::new(&args[2]));

    let at = |p: u16| SocketAddr::from((Ipv4Addr::LOCALHOST, p));
    let peers: Vec<u16> = PORTS.iter().enumerate().filter(|(i, _)| *i != slot).map(|(_, p)| *p).collect();
    let udp = peers.iter().map(|p| UdpSocket::bind(at(*p))).collect::<std::io::Result<Vec<_>>>()?;
    let tcp = peers.iter().map(|p| TcpListener::bind(at(*p))).collect::<std::io::Result<Vec<_>>>()?;
    let fds: Vec<RawFd> = udp.iter().map(|s| s.as_raw_fd()).chain(tcp.iter().map(|s| s.as_raw_fd())).collect();
    send(&link, &fds)?;
    drop((udp, tcp));

    let mut command = Command::new(&args[3]);
    command.args(&args[4..]);
    // SAFETY: prctl is async-signal-safe.
    unsafe {
        command.pre_exec(|| match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        });
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        // Connections to the game have to start in here.
        let mut request = [0u8; 1];
        while link.read_exact(&mut request).is_ok() {
            let game = TcpStream::connect_timeout(&at(PORTS[slot]), Duration::from_secs(3));
            let fds: Vec<RawFd> = game.iter().map(|s| s.as_raw_fd()).collect();
            if send(&link, &fds).is_err() {
                break;
            }
        }
    });
    Ok(child.wait()?.code().unwrap_or(1))
}

fn send(link: &UnixStream, fds: &[RawFd]) -> std::io::Result<()> {
    let rights = [ControlMessage::ScmRights(fds)];
    let control: &[ControlMessage] = if fds.is_empty() { &[] } else { &rights };
    sendmsg::<()>(link.as_raw_fd(), &[IoSlice::new(b"S")], control, MsgFlags::empty(), None)?;
    Ok(())
}

fn receive(link: &UnixStream, max: usize) -> std::io::Result<Vec<OwnedFd>> {
    let mut byte = [0u8; 1];
    let mut control = nix::cmsg_space!([RawFd; 4]);
    let mut iov = [IoSliceMut::new(&mut byte)];
    let message = recvmsg::<()>(link.as_raw_fd(), &mut iov, Some(&mut control), MsgFlags::MSG_CMSG_CLOEXEC)?;
    if message.bytes == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    let mut fds = vec![];
    for item in message.cmsgs()? {
        if let ControlMessageOwned::ScmRights(raw) = item {
            // SAFETY: the kernel just created these descriptors for us.
            fds.extend(raw.into_iter().map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }));
        }
    }
    fds.truncate(max);
    Ok(fds)
}

/// The game can read its original files but not change them.
fn protect(game: &Path) -> nix::Result<()> {
    mount(None::<&str>, "/", None::<&str>, MsFlags::MS_REC | MsFlags::MS_PRIVATE, None::<&str>)?;
    mount(Some(game), game, None::<&str>, MsFlags::MS_BIND, None::<&str>)?;
    // Flags of the underlying mount are locked and have to be repeated.
    let old = nix::sys::statvfs::statvfs(game)?.flags().bits();
    let mut flags = MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY;
    for (have, add) in [(libc::ST_NOSUID, MsFlags::MS_NOSUID), (libc::ST_NODEV, MsFlags::MS_NODEV),
        (libc::ST_NOEXEC, MsFlags::MS_NOEXEC), (libc::ST_NOATIME, MsFlags::MS_NOATIME), (libc::ST_RELATIME, MsFlags::MS_RELATIME)] {
        if old & have != 0 {
            flags |= add;
        }
    }
    mount(None::<&str>, game, None::<&str>, flags, None::<&str>)
}

/// Loopback, plus a dummy adapter without any uplink. The game's local discovery
/// needs one that can broadcast.
fn network() -> std::io::Result<()> {
    // SAFETY: plain socket calls with correctly sized, fully initialized structures.
    unsafe {
        let check = |r: libc::c_int| if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r) };
        let request = |name: &str| {
            let mut r: libc::ifreq = std::mem::zeroed();
            for (to, from) in r.ifr_name.iter_mut().zip(name.bytes()) {
                *to = from as libc::c_char;
            }
            r
        };
        let s = OwnedFd::from_raw_fd(check(libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0))?);
        let up = |name: &str| {
            let mut r = request(name);
            r.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            check(libc::ioctl(s.as_raw_fd(), libc::SIOCSIFFLAGS as _, &r)).map(drop)
        };
        up("lo")?;

        // RTM_NEWLINK { IFLA_IFNAME "ersc0", IFLA_LINKINFO { IFLA_INFO_KIND "dummy" } }
        let attr = |kind: u16, data: &[u8]| {
            let mut out = ((data.len() + 4) as u16).to_ne_bytes().to_vec();
            out.extend(kind.to_ne_bytes());
            out.extend(data);
            out.resize(out.len().next_multiple_of(4), 0);
            out
        };
        let mut body = vec![0u8; 16];
        body.extend(attr(libc::IFLA_IFNAME, b"ersc0\0"));
        body.extend(attr(libc::IFLA_LINKINFO, &attr(1, b"dummy\0")));
        let mut msg = ((body.len() + 16) as u32).to_ne_bytes().to_vec();
        msg.extend(libc::RTM_NEWLINK.to_ne_bytes());
        msg.extend(((libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL) as u16).to_ne_bytes());
        msg.extend([1, 0, 0, 0, 0, 0, 0, 0]);
        msg.extend(body);
        let n = OwnedFd::from_raw_fd(check(libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE))?);
        if libc::send(n.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut answer = [0u8; 512];
        let len = libc::recv(n.as_raw_fd(), answer.as_mut_ptr().cast(), answer.len(), 0);
        if len < 20 {
            return Err(std::io::Error::other("no netlink answer"));
        }
        let error = i32::from_ne_bytes(answer[16..20].try_into().unwrap());
        if error != 0 {
            return Err(std::io::Error::from_raw_os_error(-error));
        }
        let address = |ip: [u8; 4]| {
            let mut a: libc::sockaddr_in = std::mem::zeroed();
            a.sin_family = libc::AF_INET as _;
            a.sin_addr.s_addr = u32::from_ne_bytes(ip);
            *(&raw const a).cast::<libc::sockaddr>()
        };
        for (call, ip) in [(libc::SIOCSIFADDR, [192, 0, 2, 1]), (libc::SIOCSIFNETMASK, [255, 255, 255, 0]), (libc::SIOCSIFBRDADDR, [192, 0, 2, 255])] {
            let mut r = request("ersc0");
            r.ifr_ifru.ifru_addr = address(ip);
            check(libc::ioctl(s.as_raw_fd(), call as _, &r))?;
        }
        up("ersc0")
    }
}

/// Add the launcher to the application menu.
pub fn add_to_menu() -> Result<()> {
    let exe = std::env::current_exe()?;
    let path = exe.to_str().context("Use a simpler folder name.")?;
    ensure!(!path.contains(['\n', '"', '\\', '`', '$']), "Use a simpler folder name.");
    let home = std::env::home_dir().context("no home folder")?;
    let base = std::env::var_os("XDG_DATA_HOME").map_or(home.join(".local/share"), PathBuf::from);
    let entry = format!("[Desktop Entry]\nType=Application\nName=Elden Ring Co-op (Steamless)\nIcon=input-gaming\n\
        Exec=\"{}\"\nTerminal=false\nCategories=Game;\n", path.replace('%', "%%"));
    setup::write(&base.join("applications/steamless-coop.desktop"), entry.as_bytes())
}

#[cfg(test)]
mod tests {
    /// Prints how the game in STEAMLESS_TEST_GAME would be run.
    #[test]
    #[ignore]
    fn runner_for_game() {
        let game = std::path::PathBuf::from(std::env::var_os("STEAMLESS_TEST_GAME").unwrap());
        let runner = super::find_runner(&game, &|t| eprintln!("say: {t}"), &Default::default());
        match runner {
            Ok(r) => println!("RUNNER {}", serde_json::to_string(&r).unwrap()),
            Err(e) => println!("ERROR {e:#}"),
        }
    }

    #[test]
    fn lutris_reason() {
        let log = "INFO x\nERROR 2026 [application.on_error:775]:Unable to launch game: No wineboot here\nNoneType: None\n";
        assert_eq!(super::lutris_reason(log), Some("No wineboot here"));
        assert_eq!(super::lutris_reason("INFO x"), None);
    }

    #[test]
    fn vm_memory() {
        assert_eq!(super::vm_memory("MemTotal:       15810560 kB\nMemFree: 1 kB"), (10036, 4632));
        assert_eq!(super::vm_memory(""), (10649, 4915));
        assert_eq!(super::vm_memory("MemTotal: 67108864 kB"), (16384, 8192));
    }
}
