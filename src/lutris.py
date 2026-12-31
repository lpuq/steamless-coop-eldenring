# Runs inside Lutris's own Python. Argument: JSON with the co-op copy, the original
# game folder and a private folder. Prints one JSON line starting with "steamless:".
#
# The co-op game gets a Lutris profile of its own that borrows the player's Wine
# versions and Direct3D components. The player's library is only read.
import copy, json, os, shutil, subprocess, sys

job = json.loads(sys.argv[-1])
sys.argv = [shutil.which("lutris") or "/app/bin/lutris"]
# Lutris finds its files from these, as set up by its own start script.
bin_dir = os.path.dirname(os.path.realpath(sys.argv[0]))
sys.path.insert(0, os.path.normpath(os.path.join(bin_dir, "../lib/lutris")))
if os.path.isdir(os.path.join(bin_dir, "../lutris")):
    sys.path.insert(0, os.path.dirname(bin_dir))


def answer(**values):
    print("\nsteamless:" + json.dumps(values), flush=True)
    sys.exit()


from lutris import settings

SLUG = "steamless-coop"
if job.get("register"):  # second step, already in the private profile
    from lutris.startup import init_dirs
    from lutris.database.schema import syncdb
    from lutris.database.games import add_or_update
    init_dirs()
    syncdb()
    answer(id=add_or_update(name="Elden Ring Co-op", slug=SLUG, runner="wine", platform="Windows",
                            installed=1, directory=job["base"], configpath=SLUG))

import yaml


def read(path):
    try:
        with open(path, encoding="utf-8") as f:
            data = yaml.safe_load(f)
        return data if isinstance(data, dict) else {}
    except (OSError, yaml.YAMLError):
        return {}


def section(config, name):
    value = config.get(name)
    return copy.deepcopy(value) if isinstance(value, dict) else {}


# Wine. Leave out Proton: Lutris runs that through Steam's runtime.
wine_dir = os.path.join(settings.RUNNER_DIR, "wine")
versions = [n for n in sorted(os.listdir(wine_dir) if os.path.isdir(wine_dir) else [], reverse=True)
            if "proton" not in n.lower().replace("ge-proton8", "") and os.access(os.path.join(wine_dir, n, "bin/wine"), os.X_OK)
            and not os.path.exists(os.path.join(wine_dir, n, "proton"))]
if shutil.which("wine"):
    versions.append("system")
if not versions:
    answer(error="Lutris has no Wine version installed. In Lutris, open Wine's version manager and install one.")

# What the player already uses: R5's entry for this co-op copy, then their own Elden Ring entry.
r5, own = {}, {}
try:
    from lutris.database.games import get_games
    games = get_games(filters={"installed": 1})
except Exception:
    games = []
for game in games:
    if not game.get("configpath"):
        continue
    config = {}
    for folder in (settings.CONFIG_DIR, settings.DATA_DIR):
        config = config or read(os.path.join(folder, "games", game["configpath"] + ".yml"))
    exe = os.path.realpath(os.path.join(section(config, "game").get("working_dir") or "/", str(section(config, "game").get("exe") or "")))
    if exe.startswith(os.path.realpath(job["profile"]) + "/") and os.path.isdir(section(config, "game").get("prefix") or ""):
        r5 = config
    elif game.get("slug") == "elden-ring" or exe.startswith(os.path.realpath(job["game"]) + "/"):
        own = own or config
wanted = [section(c, "wine").get("version") for c in (r5, own, read(os.path.join(settings.CONFIG_DIR, "runners/wine.yml")))]
version = next((v for v in wanted if v in versions), versions[0])

# Direct3D. Lutris normally fetches this the first time its window opens.
def missing():
    from glob import glob
    return [n for n in ("dxvk", "vkd3d", "dxvk-nvapi", "d3d_extras")
            if not glob(os.path.join(glob_escape(settings.RUNTIME_DIR), n, "*/x64/*.dll"))]


from glob import escape as glob_escape
if missing():
    print("steamless-say:Downloading Lutris's Direct3D components\u2026", flush=True)
    problem = ""
    try:
        os.makedirs(settings.RUNTIME_DIR, exist_ok=True)
        os.makedirs(settings.CACHE_DIR, exist_ok=True)
        from lutris.runtime import RuntimeUpdater
        needed = missing()
        for part in RuntimeUpdater(force=True).create_component_updaters():
            if part.name in needed:
                part.install_update(None)
                part.join()
    except Exception as ex:
        problem = " (%s)" % ex
    if missing():
        answer(error="Lutris couldn't download " + ", ".join(missing()) + ". Check your internet connection. "
                     "You can also open Lutris, wait for its updates and try again." + problem[:200])

base = job["base"]
home = {"XDG_CONFIG_HOME": base + "/config", "XDG_DATA_HOME": base + "/data", "XDG_CACHE_HOME": base + "/cache"}
config_dir = home["XDG_CONFIG_HOME"] + "/lutris"
for folder in ("games", "runners"):
    os.makedirs(os.path.join(config_dir, folder), exist_ok=True)
for name in ("system.yml", "runners/wine.yml"):  # the player's general preferences
    source, target = os.path.join(settings.CONFIG_DIR, name), os.path.join(config_dir, name)
    if os.path.isfile(source):
        shutil.copyfile(source, target)
    elif os.path.exists(target):
        os.remove(target)
with open(config_dir + "/lutris.conf", "w", encoding="utf-8") as f:
    f.write("[lutris]\nrunner_dir = %s\nruntime_dir = %s\nauto_update_runtime = False\n" % (settings.RUNNER_DIR, settings.RUNTIME_DIR))

prefix = section(r5, "game").get("prefix") or base + "/prefix"
wine = section(r5 or own, "wine")
wine["version"] = version
overrides = wine.get("overrides")
wine["overrides"] = {**(overrides if isinstance(overrides, dict) else {}), "steam_api64": "n"}
system = section(r5 or own, "system")
for key in ("prelaunch_command", "postexit_command"):
    system.pop(key, None)
env = section(system, "env")
env.pop("WINEDLLOVERRIDES", None)  # would replace the ones for DXVK
system.update(gamemode=False, env={**env, "SC_R3_COMPARE": "0"})
with open(config_dir + "/games/" + SLUG + ".yml", "w", encoding="utf-8") as f:
    yaml.safe_dump({"game_slug": SLUG, "wine": wine, "system": system,
                    "game": {"exe": job["profile"] + "/SteamlessWait.exe", "working_dir": job["profile"],
                             "arch": section(r5, "game").get("arch") or "win64", "prefix": prefix}}, f)

out = subprocess.run([sys.executable, "-c", job["script"], json.dumps({"register": True, "base": base})],
                     env={**os.environ, **home}, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
line = next((l for l in out.stdout.splitlines() if l.startswith("steamless:")), None)
if not line:
    answer(error="Lutris couldn't prepare the co-op game. " + out.stderr.strip()[-300:])
wine_bin = os.path.join(wine_dir, version, "bin") if version != "system" else os.path.dirname(shutil.which("wine"))
answer(id=str(json.loads(line[10:])["id"]), prefix=prefix, version=version, server=wine_bin + "/wineserver", lutris=sys.argv[0])
