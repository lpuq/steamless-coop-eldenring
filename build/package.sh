#!/usr/bin/env bash
# Tests, builds and packs all three downloads into dist/.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
build/run.sh bash -c 'cargo test --release && cargo build --release --target x86_64-pc-windows-gnu &&
    cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.28 && cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.28 &&
    cargo metadata --format-version 1 --locked > target/metadata.json'
python3 -I - <<'P'
import json
rows = sorted({(p["name"], p["version"], p["license"] or "see repository", p["repository"] or "") for p in json.load(open("target/metadata.json"))["packages"] if p["name"] != "steamless_launcher"})
open("target/licenses.txt", "w").write("Open source libraries in steamless_launcher\n\n" + "".join(f"{n} {v}  |  {l}  |  {r}\n" for n, v, l, r in rows))
P
python3 -I build/readme.py "STEAMLESS CO-OP 2.0.3-R6.1" > target/README.txt
mkdir -p dist
pack() { # name, target, program
    local dir=target/pack/$1 zip="$PWD/dist/Steamless-Coop-2.0.3-R6.1-$1.zip"
    rm -rf -- "$dir" "$zip"; mkdir -p "$dir/SteamlessCoop"
    cp "target/$2/release/$3" "$dir/"; cp target/README.txt target/licenses.txt "$dir/SteamlessCoop/"; cp LICENSE "$dir/SteamlessCoop/LICENSE.txt"
    [[ $1 == Windows ]] && sed -i 's/$/\r/' "$dir"/SteamlessCoop/*.txt
    (cd "$dir" && zip -qr9 "$zip" .)
}
pack Windows x86_64-pc-windows-gnu steamless_launcher.exe
pack Linux-x86_64 x86_64-unknown-linux-gnu steamless_launcher
pack Linux-Asahi aarch64-unknown-linux-gnu steamless_launcher
(cd dist && sha256sum -- *.zip > SHA256SUMS)
