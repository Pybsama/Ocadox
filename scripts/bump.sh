#!/usr/bin/env bash
# Set Ocadox's version everywhere and make a release:
#   scripts/bump.sh 0.4.0          set the version, commit and tag v0.4.0
#   scripts/bump.sh 0.4.0 --push   also push, which starts the release build
# The version lives in Cargo.toml, src-tauri/tauri.conf.json and the VS Code
# extension's package.json; CI checks they match.
set -euo pipefail
v="${1:-}"
if ! [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Give a version like 0.4.0 (numbers only: Windows installers need that)." >&2
  exit 1
fi
cd "$(dirname "$0")/.."
if [ -n "$(git status --porcelain)" ]; then
  echo "Commit or stash your changes first." >&2
  exit 1
fi
python3 - "$v" <<'PY'
import json, re, sys
v = sys.argv[1]
s = open("Cargo.toml").read()
s = re.sub(r'(?m)^version = "[^"]*"', f'version = "{v}"', s, count=1)
open("Cargo.toml", "w").write(s)
for p in ["src-tauri/tauri.conf.json", "editors/vscode/package.json"]:
    j = json.load(open(p))
    j["version"] = v
    open(p, "w").write(json.dumps(j, indent=2) + "\n")
PY
cargo update -w -q 2>/dev/null || cargo check -q -p ocadox-core
git add Cargo.toml Cargo.lock src-tauri/tauri.conf.json editors/vscode/package.json
git commit -qm "Ocadox $v"
git tag "v$v"
echo "Committed and tagged v$v."
if [ "${2:-}" = "--push" ]; then
  git push -q origin HEAD "v$v"
  echo "Pushed. The release build is running: https://github.com/$(git remote get-url origin | sed -E 's#.*github.com[:/]##; s#\.git$##')/actions"
else
  echo "Push when ready: git push origin HEAD v$v"
fi
