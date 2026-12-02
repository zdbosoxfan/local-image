#!/bin/bash
# Double-click in Finder to open the upstream updater window (docs/DEVELOPMENT.md, "Upstream
# updater"). Finder starts it without the shell profile, so cargo's own bin folder is added.
set -euo pipefail
cd "$(dirname "$0")/.."
PATH="$HOME/.cargo/bin:$PATH" exec cargo updater
