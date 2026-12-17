#!/usr/bin/env bash
# Set Ocadox's version everywhere and ship it:
#   scripts/bump.sh 0.4.0          set the version and commit
#   scripts/bump.sh 0.4.0 --push   also push to main
# Once that commit passes CI on main, the Release workflow tags v0.4.0, builds
# everything (desktop app, ocadox command, VS Code extension, phone app),
# checks the builds and publishes the release. No tag to push by hand.
# The version lives in Cargo.toml, the desktop and phone apps and the VS Code
# extension; CI checks they match.
set -euo pipefail
v="${1:-}"
if ! [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Give a version like 0.4.0 (numbers only: Windows installers need that)." >&2
  exit 1
fi
cd "$(dirname "$0")/.."
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "Commit or stash your changes first." >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$v" >/dev/null; then
  echo "v$v is already released. Pick a higher version." >&2
  exit 1
fi
perl -0pi -e 's/^version = "[^"]*"/version = "'"$v"'"/m' Cargo.toml apps/phone/src-tauri/Cargo.toml
perl -0pi -e 's/^(\s*"version":\s*)"[^"]*"/$1"'"$v"'"/m' src-tauri/tauri.conf.json apps/phone/src-tauri/tauri.conf.json editors/vscode/package.json
perl -pi -e 's/ocadox-\d+\.\d+\.\d+(\.vsix|`)/ocadox-'"$v"'$1/g' editors/vscode/README.md
cargo update -w -q
(cd apps/phone/src-tauri && cargo update -w -q 2>/dev/null) || true
git add Cargo.toml Cargo.lock src-tauri/tauri.conf.json editors/vscode/package.json editors/vscode/README.md apps/phone/src-tauri/Cargo.toml apps/phone/src-tauri/Cargo.lock apps/phone/src-tauri/tauri.conf.json
git commit -qm "Ocadox $v"
echo "Committed Ocadox $v."
if [ "${2:-}" = "--push" ]; then
  git push -q origin HEAD:main
  echo "Pushed. When CI passes, v$v is built and published: https://github.com/$(git remote get-url origin | sed -E 's#.*github.com[:/]##; s#\.git$##')/actions"
else
  echo "Push when ready: git push origin HEAD:main"
fi
