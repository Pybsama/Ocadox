#!/bin/sh
# Sets up a second copy of Lobe for Lobe to work on (macOS and Linux).
#
#   sh scripts/self-host.sh            # copy goes next to this one, as Lobe-dev
#   sh scripts/self-host.sh ~/src/Lobe-dev
#
# Lobe edits the copy, never the folder the running app was built from. When
# you're happy with its changes: cd <main copy>; git pull ../Lobe-dev main
set -eu
main="$(cd "$(dirname "$0")/.." && pwd)"
dev="${1:-$(dirname "$main")/Lobe-dev}"
lobe="$main/target/release/lobe"

if [ ! -x "$lobe" ]; then
  echo "Building lobe first (cargo build --release -p lobe-cli)..."
  (cd "$main" && cargo build --release -p lobe-cli)
fi

if [ ! -d "$dev/.git" ]; then
  echo "Making the copy Lobe will work on: $dev"
  git clone -q "$main" "$dev"
  git -C "$dev" remote set-url origin "$(git -C "$main" remote get-url origin)"
  git -C "$dev" remote add main "$main"
else
  echo "Updating the copy at $dev"
  git -C "$dev" pull -q "$main" main
fi

cd "$dev"
if [ ! -f lobe.config.json ]; then
  if [ -f "$main/lobe.config.json" ]; then
    cp "$main/lobe.config.json" lobe.config.json
    echo "Using the models from $main/lobe.config.json"
  else
    "$lobe" setup --yes
  fi
fi

# Fast checks: the full suite takes minutes, too slow after every attempt.
python3 - <<'PY' 2>/dev/null || node -e '
const fs = require("fs"); const c = JSON.parse(fs.readFileSync("lobe.config.json", "utf8"));
c.checker = Object.assign(c.checker || {}, { commands: ["cargo check -p lobe-core", "cargo test -p lobe-core --lib"] });
fs.writeFileSync("lobe.config.json", JSON.stringify(c, null, 2) + "\n");'
import json
c = json.load(open("lobe.config.json"))
c.setdefault("checker", {})["commands"] = ["cargo check -p lobe-core", "cargo test -p lobe-core --lib"]
json.dump(c, open("lobe.config.json", "w"), indent=2)
PY

echo
echo "Ready. Lobe works on: $dev"
echo "Checks after each attempt: cargo check -p lobe-core, cargo test -p lobe-core --lib"
echo
echo "Try a first task:"
echo "  cd $dev"
echo "  $lobe run \"Add a --quiet flag to 'lobe agents' that prints only the agent names\""
echo "Or open the app on that folder: $lobe serve"
