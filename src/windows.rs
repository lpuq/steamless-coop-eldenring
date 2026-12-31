//! Windows: start the game, wait for it, and keep it off the internet with firewall rules.
use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};

use crate::engine::Plan;

const NO_WINDOW: u32 = 0x0800_0000;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned, valid handle.
        unsafe { CloseHandle(self.0) };
    }
}

pub fn steam_folders() -> Vec<PathBuf> {
    let mut folders = vec![];
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer and its size in bytes match.
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(r"Software\Valve\Steam").as_ptr(), wide("SteamPath").as_ptr(),
            RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    if status == 0 {
        let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
        folders.push(std::ffi::OsString::from_wide(&buf[..len]).into());
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        folders.extend(std::env::var_os(var).map(|p| PathBuf::from(p).join("Steam")));
    }
    folders
}

/// Process IDs of running programs with this file name.
fn processes(name: &str) -> Vec<u32> {
    let mut found = vec![];
    // SAFETY: standard ToolHelp enumeration with an initialized entry.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let snapshot = Handle(snapshot);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.0, &mut entry);
        while more != 0 {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(name) {
                found.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot.0, &mut entry);
        }
    }
    found
}

pub fn steam_running() -> bool {
    // Wine and Proton have a small stand-in of the same name in the system folder.
    processes("steam.exe").into_iter().filter_map(process_path)
        .any(|p| !p.to_string_lossy().to_lowercase().contains(r"\windows\system32\"))
}

fn open_process(pid: u32) -> Option<Handle> {
    // SAFETY: plain call, the handle is checked and owned.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    (!handle.is_null()).then_some(Handle(handle))
}

fn path_of(process: &Handle) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer length is passed along and updated by the call.
    let ok = unsafe { QueryFullProcessImageNameW(process.0, 0, buf.as_mut_ptr(), &mut len) };
    (ok != 0).then(|| std::ffi::OsString::from_wide(&buf[..len as usize]).into())
}

fn process_path(pid: u32) -> Option<PathBuf> {
    path_of(&open_process(pid)?)
}

fn open_game(exe: &Path) -> Option<Handle> {
    let expected = std::fs::canonicalize(exe).ok()?;
    processes("eldenring.exe").into_iter().filter_map(open_process)
        .find(|p| path_of(p).and_then(|path| std::fs::canonicalize(path).ok()).as_ref() == Some(&expected))
}

pub fn run_game(profile: &Path, running: impl Fn()) -> Result<i64> {
    let exe = profile.join("eldenring.exe");
    ensure!(open_game(&exe).is_none(), "The co-op game is already running. Close it first.");
    let mut launcher = Command::new(profile.join("ersc_launcher.exe"))
        .current_dir(profile)
        .spawn()
        .context("Windows couldn't start the mod. Check whether your antivirus blocked a file in Game-ERSC")?;
    // The mod's launcher exits early while the game keeps running.
    let started = Instant::now();
    let mut ended: Option<Instant> = None;
    let game = loop {
        if let Some(game) = open_game(&exe) {
            break game;
        }
        if ended.is_none() && launcher.try_wait()?.is_some() {
            ended = Some(Instant::now());
        }
        if ended.is_some_and(|t| t.elapsed() > Duration::from_secs(20)) || started.elapsed() > Duration::from_secs(120) {
            bail!("The game didn't start. Close Steam and try again.");
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    running();
    let mut code = 0u32;
    // SAFETY: valid process handle opened with the needed rights.
    unsafe {
        ensure!(WaitForSingleObject(game.0, INFINITE) == WAIT_OBJECT_0, "Lost track of the game.");
        GetExitCodeProcess(game.0, &mut code);
    }
    Ok(code as i64)
}

pub fn start_session(plan: &Plan) -> Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("session").arg(serde_json::to_string(plan)?)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()
        .context("Can't start the co-op session")
}

pub fn open(path: &Path) {
    let _ = Command::new("explorer.exe").arg(path).spawn();
}

// ---- firewall ----------------------------------------------------------------------

/// Asks Windows for administrator rights once and changes only our own rules.
/// Blocks until the player has answered.
pub fn change_firewall(profile: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let args = match profile {
        Some(p) => format!("firewall-add \"{}\"", p.display()),
        None => "firewall-remove".to_string(),
    };
    let (verb, file, args) = (wide("runas"), wide(&exe), wide(args));
    // SAFETY: all strings outlive the call, and the returned handle is closed.
    let code = unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = args.as_ptr();
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            bail!("The firewall rules weren't added because Windows didn't get permission.");
        }
        let process = Handle(info.hProcess);
        WaitForSingleObject(process.0, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(process.0, &mut code);
        code
    };
    ensure!(code == 0, "Windows couldn't change the firewall rules. Check that Windows Firewall is turned on.");
    Ok(())
}

const GROUP: &str = "Steamless Coop R6";

/// Runs with administrator rights.
pub fn firewall_worker(profile: Option<&Path>) -> Result<()> {
    let quoted = |p: &Path| format!("'{}'", p.display().to_string().replace(['\'', '\u{2019}', '\u{2018}'], "''"));
    let mut script = format!(
        "$ErrorActionPreference='Stop'; $g='{GROUP}'; \
         Get-NetFirewallRule -PolicyStore PersistentStore -Group $g -ErrorAction SilentlyContinue | Remove-NetFirewallRule; ");
    if let Some(profile) = profile {
        ensure!(profile.join(".ersc-profile.json").is_file(), "not a co-op copy");
        script += "if (Get-NetFirewallProfile | Where-Object { $_.Enabled -eq $false }) { exit 3 }; \
            $away=@('0.0.0.0-126.255.255.255','128.0.0.0-255.255.255.255','::/0'); ";
        for file in ["eldenring.exe", "ersc_launcher.exe", r"SeamlessCoop\crashpad\crashpad_handler.exe"] {
            for direction in ["Outbound", "Inbound"] {
                script += &format!("New-NetFirewallRule -Group $g -DisplayName 'Steamless Coop: {direction} local only' \
                    -Profile Any -Direction {direction} -Action Block -Program {} -RemoteAddress $away | Out-Null; ",
                    quoted(&profile.join(file)));
            }
        }
        // Spares the player a second question when a friend connects directly.
        script += &format!("New-NetFirewallRule -Group $g -DisplayName 'Steamless Coop: friends' -Profile Any \
            -Direction Inbound -Action Allow -Protocol UDP -Program {} | Out-Null; ", quoted(&std::env::current_exe()?));
        script += "$n=@(Get-NetFirewallRule -Group $g -PolicyStore ActiveStore | Where-Object { $_.Enabled -eq 'True' }).Count; \
            if ($n -lt 7) { exit 4 }; ";
    }
    script += "exit 0";
    let root = std::env::var_os("SystemRoot").context("SystemRoot")?;
    let status = Command::new(PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command"]).arg(script)
        .creation_flags(NO_WINDOW)
        .status()?;
    ensure!(status.success(), "PowerShell reported {status}");
    Ok(())
}
