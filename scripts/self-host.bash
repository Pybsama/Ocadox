#!/usr/bin/env bash
# Sets up a second copy of Ocadox for Ocadox to work on.
# Works on Linux, macOS, and Windows (Git Bash).
#
#   bash scripts/self-host.bash                 # copy goes next to this one, as Ocadox-dev
#   bash scripts/self-host.bash ~/src/Ocadox-dev  # or wherever you like
#
# Ocadox edits the copy, never the folder the running app was built from. When
# you're happy with its changes: cd <main copy> && git pull ../Ocadox-dev main
set -euo pipefail

main="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dev="${1:-$(dirname "$main")/Ocadox-dev}"
checks='["cargo check -p ocadox-core", "cargo test -p ocadox-core --lib"]'

# ocadox.exe on Windows, ocadox everywhere else.
ocadox="$main/target/release/ocadox"
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) ocadox="$ocadox.exe" ;; esac

need() { command -v "$1" >/dev/null 2>&1 || { echo "Ocadox needs $1 for this. Install it, then run this script again." >&2; exit 1; }; }
need git
need cargo

if [[ ! -x "$ocadox" ]]; then
  echo "Building ocadox first (cargo build --release -p ocadox-cli)..."
  (cd "$main" && cargo build --release -p ocadox-cli)
fi

if [[ ! -d "$dev/.git" ]]; then
  echo "Making the copy Ocadox will work on: $dev"
  git clone -q "$main" "$dev"
  # Pushes from the copy go to GitHub, like your main copy's do.
  git -C "$dev" remote set-url origin "$(git -C "$main" remote get-url origin)"
  git -C "$dev" remote add main "$main"
else
  echo "Updating the copy at $dev"
  git -C "$dev" pull -q "$main" main
fi

cd "$dev"
if [[ ! -f ocadox.config.json ]]; then
  if [[ -f "$main/ocadox.config.json" ]]; then
    cp "$main/ocadox.config.json" ocadox.config.json
    echo "Using the models from $main/ocadox.config.json"
  else
    "$ocadox" setup --yes
  fi
fi

# Quick checks: the full test suite takes minutes, too slow after every attempt.
# Try python, then node; on Windows "python3" can be the Store shortcut, which fails.
set_checks_py='import json,sys
c=json.load(open("ocadox.config.json",encoding="utf-8"))
c.setdefault("checker",{})["commands"]=json.loads(sys.argv[1])
json.dump(c,open("ocadox.config.json","w",encoding="utf-8"),indent=2)'
set_checks_js='const fs=require("fs");const c=JSON.parse(fs.readFileSync("ocadox.config.json","utf8"));
c.checker=Object.assign(c.checker||{},{commands:JSON.parse(process.argv[1])});
fs.writeFileSync("ocadox.config.json",JSON.stringify(c,null,2)+"\n");'
if ! { python3 -c "$set_checks_py" "$checks" || python -c "$set_checks_py" "$checks" || node -e "$set_checks_js" "$checks"; } 2>/dev/null; then
  echo "Couldn't set the quick checks (needs python or node)." >&2
  echo "Add this to $dev/ocadox.config.json by hand:  \"checker\": {\"commands\": $checks}" >&2
  exit 1
fi

if [[ "$(uname -s)" != MINGW* && "$(uname -s)" != MSYS* ]]; then
  echo "Tip: run \"$ocadox tune\" once. It writes the Ollama settings (flash attention, 8-bit context memory)"
  echo "that Ocadox's model sizes assume, with the commands to apply them."
fi

cat <<MSG

Ready. Ocadox works on: $dev
Checks after each attempt: cargo check -p ocadox-core, cargo test -p ocadox-core --lib

Try a first task:
  cd "$dev"
  "$ocadox" run "Add a --quiet flag to 'ocadox agents' that prints only the agent names"
Or open the app on that folder:
  "$ocadox" serve
MSG
