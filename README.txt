STEAMLESS CO-OP 2.0.3-R6
Elden Ring with Seamless Co-op, for you and up to two friends.

PLAY

1  Extract this ZIP into the game's "Game" folder, next to eldenring.exe.
2  Open steamless_launcher. If Steam is running, close it first.
3  One of you presses Copy and sends the code. The others paste it under
   "Friend's code". You only do this once.
4  Everyone presses Play.

In the game, the host uses the Tiny Great Pot to open the world. Friends use
the Effigy of Malenia to join it. Anyone can leave and come back while the
others keep playing.

The first start creates a separate co-op copy of the game in Game-ERSC, next
to the Game folder. The large files are shared, so it needs little space on
NTFS drives and Linux. It also downloads Seamless Co-op from its author and
GBE fork, which stands in for Steam's networking. Your normal game is not
changed.

Everyone needs R6, the same game version and their own copy of Elden Ring.
Steam isn't needed, but it can be installed.

DLC works if Steam's record of it is on that PC. Without Steam, copy the file
steamapps/appmanifest_1245620.acf from the PC where you installed the game
with Steam, and put it next to the Game folder.

WINDOWS

The program is not signed, so Windows may ask before opening it. On first
start Windows also asks for permission to add firewall rules. They keep the
co-op copy of the game off the internet. You can play without them.

LINUX

Open steamless_launcher itself, not through Lutris. It finds out how to run
the game:

  Lutris    Used if installed, as a Flatpak or a normal package, with the
            Wine version you already use for Elden Ring there. You don't need
            to add anything to Lutris, and your library is not changed.
            Lutris can stay open.
  Proton    Used if Steam has it installed and Lutris isn't there.
  Neither   It downloads GE-Proton once (570 MB). No Steam needed.

Lutris's Wine runs Elden Ring much better with the kernel's ntsync. If the
game is slow, turn it on for now and for every start:
  sudo modprobe ntsync
  echo ntsync | sudo tee /etc/modules-load.d/ntsync.conf

On Asahi you also need muvm, and Lutris isn't used. If double-clicking does
nothing, allow the file to run in its properties, then use More > Add to app
menu.

"Linux didn't allow a private network" means that your system blocks user
namespaces. Ubuntu 24.04 and later do this for unknown programs.

COMING FROM R5

Extract R6 into the same Game folder that you used before. Your codes, saves
and mod settings are kept. Old one-time invites (SC2...) no longer work.
If you used Lutris with R5, R6 keeps using the same saves and Wine version.

SAVES AND REMOVAL

Co-op saves end in .co2.
  Windows   %APPDATA%\EldenRing
  Asahi     Proton-ERSC, next to the Game folder
  Linux     ~/.local/share/steamless-coop
  Lutris    the same, or the folder that R5 made:
            ~/.var/app/net.lutris.Lutris/data/steamless-coop
To remove everything: More > Remove firewall rules (Windows), then delete
steamless_launcher, the SteamlessCoop folder and Game-ERSC. If you want to
keep playing with your saves later, first back up
Game-ERSC/steam_settings/configs.user.ini. The saves belong to the ID in it.

PROBLEMS

Waiting for your friend   Your friend has to press Play too. Compare codes.
Can't reach the service   Check your internet connection or firewall.
The game doesn't start    Close Steam. Check if your antivirus removed files.
Frame rate unsuitable     The game runs too slowly for co-op. Lower the
                          graphics settings and keep its window visible.
                          With Lutris, see ntsync above.
More > Session logs shows what happened. Logs contain no codes or addresses.

PRIVACY

Only share your code with people you trust. Anyone who has it can join. Use
More > New code to lock them out. Traffic between players is encrypted. It
goes directly between your PCs if possible, otherwise through public relays
run by n0 (iroh.computer). Players can see each other's IP address.

CREDITS

Seamless Co-op is made by Yui. It provides the co-op itself.
  github.com/yuiamoroll/EldenRingSeamlessCoopRelease
GBE fork, by Detanup01 and contributors, based on Mr. Goldberg's emulator,
replaces the Steam networking in the co-op copy.
  github.com/Detanup01/gbe_fork
Both are downloaded from their authors and are not part of this ZIP. Seamless
Co-op's program files are not modified. Only the password in its settings
file is filled in for you.

This is an independent tool, not made or endorsed by them. Players using
normal Seamless Co-op through Steam can't join, and you can't join them.
