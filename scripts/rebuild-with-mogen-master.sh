#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GODOT_MOG_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
MOGEN_DIR="$(cd "$GODOT_MOG_DIR/.." && pwd)/mogen"

JOBS="${CARGO_JOBS:-4}"

if [[ ! -d "$MOGEN_DIR/.git" ]]; then
    echo "error: expected sibling mogen checkout at $MOGEN_DIR" >&2
    exit 1
fi

echo "==> Updating $MOGEN_DIR to latest origin/master"
cd "$MOGEN_DIR"
git fetch origin master
git checkout master
git pull --ff-only origin master

echo "==> Building godot_mog (release, -j$JOBS)"
cd "$GODOT_MOG_DIR"
exec cargo build --release -j "$JOBS" "$@"
