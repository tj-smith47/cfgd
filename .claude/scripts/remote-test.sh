#!/usr/bin/env bash
# Run a test script against this checkout's HEAD on a real macOS or Windows
# host, and leave nothing behind on it.
#
#   remote-test.sh mbp       <body.sh>   [log]
#   remote-test.sh winserver <body.ps1>  [log]
#
# The body runs with the remote checkout (at this repo's HEAD) as its working
# directory. Whatever the body does, the remote build output and the shipped
# bundle are deleted afterwards, and the host's free space is printed before
# and after. The run is refused when the host has less than MIN_FREE_GB free.
set -uo pipefail

host=${1:?host: mbp or winserver}
body=${2:?path to the script to run on the host}
log=${3:-/dev/stdout}
min_free=${MIN_FREE_GB:-30}
repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
head=$(git -C "$repo" rev-parse --short HEAD)
bundle=$(mktemp -u "${TMPDIR:-$HOME/.cache}/cfgd-remote-XXXXXX.bundle")
ssh_opts=(-o ConnectTimeout=15 -o ServerAliveInterval=60 -o ServerAliveCountMax=40 -o BatchMode=yes)

[ -f "$body" ] || { echo "remote-test: no such body script: $body" >&2; exit 2; }
git -C "$repo" bundle create "$bundle" HEAD >/dev/null 2>&1 || { echo "remote-test: git bundle failed" >&2; exit 2; }
trap 'rm -f "$bundle"' EXIT

case $host in
mbp)
  scp -q "${ssh_opts[@]}" "$bundle" mbp:cfgd-remote.bundle || exit 2
  {
    cat <<EOF
set -u
export PATH="\$HOME/.cargo/bin:/opt/homebrew/bin:\$PATH"
free_gb() { df -g /System/Volumes/Data | awk 'NR==2{print \$4}'; }
# The cleanup is a trap so a failing or killed body still leaves no build output.
cleanup() { rm -rf "\$HOME/cfgd/target" "\$HOME/cfgd-remote.bundle"; echo "FREE GB after: \$(free_gb)"; }
trap cleanup EXIT
echo "FREE GB before: \$(free_gb)"
[ "\$(free_gb)" -ge $min_free ] || { echo "remote-test: under $min_free GB free on mbp; nothing run" >&2; exit 3; }
cd "\$HOME/cfgd" || exit 2
git fetch -q "\$HOME/cfgd-remote.bundle" HEAD && git -c advice.detachedHead=false switch -q --detach --force FETCH_HEAD || exit 2
echo "HEAD \$(git rev-parse --short HEAD) (want $head)"
EOF
    cat "$body"
  } | ssh "${ssh_opts[@]}" mbp bash -s >"$log" 2>&1
  ;;
winserver)
  scp -q "${ssh_opts[@]}" "$bundle" winserver:cfgd-remote.bundle || exit 2
  {
    cat <<EOF
\$env:PATH = "\$HOME\\.cargo\\bin;C:\\Program Files\\Git\\usr\\bin;C:\\Program Files\\Git\\bin;C:\\wintest-shims;" + \$env:PATH
\$env:OPENSSL_DIR = 'C:/Program Files/OpenSSL'; \$env:RUSTFLAGS = '-D warnings'; \$env:CARGO_BUILD_JOBS = '1'
\$env:CARGO_TERM_COLOR = 'never'; \$env:CARGO_INCREMENTAL = '0'
Remove-Item env:SHELL -ErrorAction SilentlyContinue
function FreeGb { [math]::Round((Get-PSDrive C).Free/1GB,1) }
"FREE GB before: \$(FreeGb)"
if ((FreeGb) -lt $min_free) { "remote-test: under $min_free GB free on winserver; nothing run"; exit 3 }
try {
  Set-Location C:\\cfgd
  cmd /c "git fetch -q \$HOME\\cfgd-remote.bundle HEAD 2>&1" | Out-Null
  cmd /c "git -c advice.detachedHead=false switch -q --detach --force FETCH_HEAD 2>&1" | Out-Null
  "HEAD " + (cmd /c "git rev-parse --short HEAD") + " (want $head)"
EOF
    cat "$body"
    cat <<'EOF'
} finally {
  # Runs on a failing body too, so no build output outlives the run.
  Remove-Item -Recurse -Force C:\cfgd\target -ErrorAction SilentlyContinue
  Remove-Item -Force $HOME\cfgd-remote.bundle -ErrorAction SilentlyContinue
  "FREE GB after: $(FreeGb)"
}
EOF
  } | ssh "${ssh_opts[@]}" winserver powershell -NoProfile -NonInteractive -Command - >"$log" 2>&1
  ;;
*)
  echo "remote-test: unknown host $host" >&2
  exit 2
  ;;
esac
rc=$?
# A dropped ssh session skips neither cleanup on the host side by itself, so
# it is run again here; both forms are safe to repeat.
case $host in
mbp) ssh "${ssh_opts[@]}" mbp 'rm -rf "$HOME/cfgd/target" "$HOME/cfgd-remote.bundle"' >/dev/null 2>&1 ;;
winserver) [ "$rc" -eq 255 ] && echo "remote-test: ssh dropped; the build may still be running on winserver, so its output is left for the next run to clear" >&2 ;;
esac
exit "$rc"
