# Steamless Co-op

Play Elden Ring with [Seamless Co-op](https://www.nexusmods.com/eldenring/mods/510) together with up to two friends, without the Steam client. Exchange a code once, then just press Play. Works on Windows and Linux, including Asahi Linux.

It is a launcher for the original Seamless Co-op, not a fork or a new version of it.

## Install

Open a terminal **in the game's `Game` folder**, the one with `eldenring.exe`, and run one line. It installs the newest release, and running it again updates it.

**Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/lpuq/steamless-coop-eldenring/main/install.sh | bash
```

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/lpuq/steamless-coop-eldenring/main/install.ps1 | iex
```

**By hand:** download the ZIP for your system from the [newest release](https://github.com/lpuq/steamless-coop-eldenring/releases/latest) and extract it into the `Game` folder.

## Play

1. Open `steamless_launcher` in the `Game` folder. If Steam is running, close it first.
2. One of you presses **Copy** and sends the code. The others paste it under **Friend's code**. You only do this once.
3. Everyone presses **Play**.
4. In the game, the host uses the **Tiny Great Pot** to open the world. Friends use the **Effigy of Malenia** to join it.

Anyone can leave and come back while the others keep playing. Once the game runs, you can close the launcher window.

## What you need

- Your own copy of Elden Ring. Everyone needs the same game version and the same Steamless Co-op release.
- Steam isn't needed, but it can be installed.
- The DLC works if Steam's record of it is on that PC. Without Steam, copy `steamapps/appmanifest_1245620.acf` from the PC where you installed the game with Steam, and put it next to the `Game` folder.

## What it changes

Your normal game is not changed. The first start creates a separate co-op copy in `Game-ERSC`, next to the `Game` folder. The large files are shared, so it needs little space on NTFS drives and on Linux file systems such as Btrfs. It also downloads Seamless Co-op and GBE fork from their authors.

The co-op copy uses GBE fork's `steam_api64.dll` in place of the game's own. The file in your `Game` folder is never replaced, so there is nothing to restore after playing. Start the game the way you always did to play without co-op. Deleting `Game-ERSC` removes GBE's file too.

## Windows

The program is not signed, so Windows may ask before opening it. On first start Windows also asks for permission to add firewall rules. They keep the co-op copy of the game off the internet. You can play without them.

## Linux

Open `steamless_launcher` itself, not through Lutris. It finds out how to run the game:

| Found | What it uses |
| --- | --- |
| Lutris | Its Wine, in the version you already use for Elden Ring there. Works with the Flatpak and normal packages. Your library is not changed, and Lutris can stay open. |
| Proton | The one Steam has installed, if Lutris isn't there. |
| Neither | GE-Proton, which it downloads once (570 MB). |

Lutris's Wine runs Elden Ring much better with the kernel's ntsync. If the game is slow, turn it on for now and for every start:

```sh
sudo modprobe ntsync
echo ntsync | sudo tee /etc/modules-load.d/ntsync.conf
```

On Asahi you also need `muvm`, and Lutris isn't used.

If double-clicking does nothing, allow the file to run in its properties, then use **More > Add to app menu**.

"Linux didn't allow a private network" means that your system blocks user namespaces. Ubuntu 24.04 and later do this for unknown programs.

## Problems

| Message | What to do |
| --- | --- |
| Waiting for your friend | Your friend has to press Play too. Compare codes. |
| Can't reach the service | Check your internet connection or firewall. |
| The game doesn't start | Close Steam. Check if your antivirus removed files. |
| Frame rate unsuitable | The game runs too slowly for co-op. Lower the graphics settings and keep its window visible. With Lutris, see ntsync above. |

**More > Session logs** shows what happened. Logs contain no codes or addresses.

## Saves and removal

Co-op saves end in `.co2`.

| System | Folder |
| --- | --- |
| Windows | `%APPDATA%\EldenRing` |
| Linux | `~/.local/share/steamless-coop` |
| Lutris, if set up with R5 | `~/.var/app/net.lutris.Lutris/data/steamless-coop` |
| Asahi | `Proton-ERSC`, next to the `Game` folder |

To remove everything, use **More > Remove firewall rules** (Windows), then delete `steamless_launcher`, the `SteamlessCoop` folder and `Game-ERSC`. If you want to keep playing with your saves later, first back up `Game-ERSC/steam_settings/configs.user.ini`. The saves belong to the ID in it.

**Coming from R5:** extract the new release into the same `Game` folder. Your codes, saves and mod settings are kept, also with Lutris. Old one-time invites (SC2...) no longer work.

## Privacy

Only share your code with people you trust. Anyone who has it can join. Use **More > New code** to lock them out.

Traffic between players is encrypted. It goes directly between your PCs if possible, otherwise through public relays run by [n0](https://iroh.computer). Players can see each other's IP address.

## Credits

- **[Seamless Co-op](https://github.com/yuiamoroll/EldenRingSeamlessCoopRelease)** is made by Yui. It provides the co-op itself.
- **[GBE fork](https://github.com/Detanup01/gbe_fork)**, by Detanup01 and contributors, is based on Mr. Goldberg's emulator. It replaces the Steam networking in the co-op copy.

Both are downloaded from their authors and are not part of this project's files. Seamless Co-op's program files are not modified. Only the password in its settings file is filled in for you.

This is an independent tool, not made or endorsed by them. Players using normal Seamless Co-op through Steam can't join, and you can't join them.

## License

Copyright (C) 2026 lpuq. Steamless Co-op is free software under the [GNU General Public License, version 3](https://www.gnu.org/licenses/gpl-3.0.html). It comes without any warranty. The source code is at [GitHub](https://github.com/lpuq/steamless-coop-eldenring). Seamless Co-op, GBE fork and Elden Ring are not covered by this license.

## Build

You need Podman and `zip`. `build/package.sh` runs the tests and writes the three ZIPs to `dist`.
