#!/usr/bin/env bash
# Sets up a second copy of Lobe for Lobe to work on.
# Works on Linux, macOS, and Windows (Git Bash).
#
#   bash scripts/self-host.bash                 # copy goes next to this one, as Lobe-dev
#   bash scripts/self-host.bash ~/src/Lobe-dev  # or wherever you like
#
# Lobe edits the copy, never the folder the running app was built from. When
# you're happy with its changes: cd <main copy> && git pull ../Lobe-dev main
set -euo pipefail

main="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dev="${1:-$(dirname "$main")/Lobe-dev}"
checks='["cargo check -p lobe-core", "cargo test -p lobe-core --lib"]'

# lobe.exe on Windows, lobe everywhere else.
lobe="$main/target/release/lobe"
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) lobe="$lobe.exe" ;; esac

need() { command -v "$1" >/dev/null 2>&1 || { echo "Lobe needs $1 for this. Install it, then run this script again." >&2; exit 1; }; }
need git
need cargo

if [[ ! -x "$lobe" ]]; then
  echo "Building lobe first (cargo build --release -p lobe-cli)..."
  (cd "$main" && cargo build --release -p lobe-cli)
fi

if [[ ! -d "$dev/.git" ]]; then
  echo "Making the copy Lobe will work on: $dev"
  git clone -q "$main" "$dev"
  # Pushes from the copy go to GitHub, like your main copy's do.
  git -C "$dev" remote set-url origin "$(git -C "$main" remote get-url origin)"
  git -C "$dev" remote add main "$main"
else
  echo "Updating the copy at $dev"
  git -C "$dev" pull -q "$main" main
fi

cd "$dev"
if [[ ! -f lobe.config.json ]]; then
  if [[ -f "$main/lobe.config.json" ]]; then
    cp "$main/lobe.config.json" lobe.config.json
    echo "Using the models from $main/lobe.config.json"
  else
    "$lobe" setup --yes
  fi
fi

# Quick checks: the full test suite takes minutes, too slow after every attempt.
# Try python, then node; on Windows "python3" can be the Store shortcut, which fails.
set_checks_py='import json,sys
c=json.load(open("lobe.config.json",encoding="utf-8"))
c.setdefault("checker",{})["commands"]=json.loads(sys.argv[1])
json.dump(c,open("lobe.config.json","w",encoding="utf-8"),indent=2)'
set_checks_js='const fs=require("fs");const c=JSON.parse(fs.readFileSync("lobe.config.json","utf8"));
c.checker=Object.assign(c.checker||{},{commands:JSON.parse(process.argv[1])});
fs.writeFileSync("lobe.config.json",JSON.stringify(c,null,2)+"\n");'
if ! { python3 -c "$set_checks_py" "$checks" || python -c "$set_checks_py" "$checks" || node -e "$set_checks_js" "$checks"; } 2>/dev/null; then
  echo "Couldn't set the quick checks (needs python or node)." >&2
  echo "Add this to $dev/lobe.config.json by hand:  \"checker\": {\"commands\": $checks}" >&2
  exit 1
fi

if [[ "$(uname -s)" != MINGW* && "$(uname -s)" != MSYS* ]]; then
  echo "Tip: run \"$lobe tune\" once. It writes the Ollama settings (flash attention, 8-bit context memory)"
  echo "that Lobe's model sizes assume, with the commands to apply them."
fi

cat <<MSG

Ready. Lobe works on: $dev
Checks after each attempt: cargo check -p lobe-core, cargo test -p lobe-core --lib

Try a first task:
  cd "$dev"
  "$lobe" run "Add a --quiet flag to 'lobe agents' that prints only the agent names"
Or open the app on that folder:
  "$lobe" serve
MSG
