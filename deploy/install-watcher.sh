#!/usr/bin/env bash
# Install the fullbase continuous-deployment watcher as a systemd user timer on this machine.
# Usage: deploy/install-watcher.sh [--mark-deployed]
#   --mark-deployed  record the current heads of dev and main as already deployed.
set -euo pipefail

src=$(cd "$(dirname "$0")" && pwd)
base=$HOME/.local/share/fullbase-deploy
units=$HOME/.config/systemd/user
mkdir -p "$base/state" "$base/logs" "$units"
install -m 0755 "$src/watch.sh" "$base/watch.sh"

cat >"$units/fullbase-deploy.service" <<EOF
[Unit]
Description=fullbase continuous deployment (dev -> Mabza, main -> Vocostar and FullApp)
After=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/bin/bash $base/watch.sh
TimeoutStartSec=90min
Nice=5
EOF

cat >"$units/fullbase-deploy.timer" <<EOF
[Unit]
Description=Check fullappio/fullbase for new commits on dev and main every two minutes

[Timer]
OnBootSec=2min
OnUnitInactiveSec=2min
Persistent=true

[Install]
WantedBy=timers.target
EOF

if [[ "${1:-}" == "--mark-deployed" ]]; then
  for branch in dev main; do
    git ls-remote https://github.com/fullappio/fullbase.git "refs/heads/$branch" | cut -f1 >"$base/state/$branch.deployed"
  done
fi

systemctl --user daemon-reload
systemctl --user enable --now fullbase-deploy.timer
systemctl --user list-timers fullbase-deploy.timer --no-pager
