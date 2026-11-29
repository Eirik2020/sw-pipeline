#!/usr/bin/env bash
# Builds what is missing or out of date, then starts the editor.
#   ./run.sh [pipeline.toml]            desktop program: own window, system file dialogs
#   ./run.sh --browser [pipeline.toml]  server plus a tab in your browser
set -euo pipefail
start=$PWD
cd "$(dirname "$0")"

mode=desktop
if [ "${1:-}" = "--browser" ]; then
  mode=browser
  shift
fi
# Without a file, the programs open the default pipeline: the factory's, else the shipped one.
file=${1:-}
case $file in ""|/*) ;; *) file=$start/$file ;; esac

if [ "$mode" = desktop ] && ! pkg-config --exists webkit2gtk-4.1; then
  echo "The desktop program needs WebKitGTK. Install it with:" >&2
  echo "  sudo apt install libwebkit2gtk-4.1-dev" >&2
  echo "Or start the editor in your browser instead: ./run.sh --browser" >&2
  exit 1
fi

if [ ! -f web/dist/index.html ] || [ -n "$(find web/src web/index.html web/package.json -newer web/dist/index.html -print -quit)" ]; then
  (cd web && npm install && npm run build)
fi
cargo build --release
if [ "$mode" = desktop ]; then
  cargo build --release -p sw-desktop
  exec ./target/release/sw-pipeline ${file:+"$file"}
fi
exec ./target/release/sw-server ${file:+--pipeline "$file"} --open
