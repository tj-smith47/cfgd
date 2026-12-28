#!/usr/bin/env bash
# Run a test script against this checkout's HEAD on a real macOS or Windows
# host, and leave nothing behind on it.
#
#   remote-test.sh mbp       <body.sh>   [log]
#   remote-test.sh winserver <body.ps1>  [log]
#
# The body runs with the remote checkout (at this repo's HEAD) as its working
# directory. Whatever the body does, the remote build output and the shipped
# files are deleted afterwards, and the host's free space is printed before
# and after. The run is refused when the host has less than MIN_FREE_GB free.
set -uo pipefail

host=${1:?host: mbp or winserver}
body=${2:?path to the script to run on the host}
log=${3:-/dev/stdout}
min_free=${MIN_FREE_GB:-30}
repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
head=$(git -C "$repo" rev-parse --short HEAD)
scratch=$(mktemp -d "${TMPDIR:-$HOME/.cache}/cfgd-remote-XXXXXX")
trap 'rm -rf "$scratch"' EXIT
bundle=$scratch/cfgd.bundle
ssh_opts=(-o ConnectTimeout=15 -o ServerAliveInterval=60 -o ServerAliveCountMax=40 -o BatchMode=yes)

[ -f "$body" ] || { echo "remote-test: no such body script: $body" >&2; exit 2; }
git -C "$repo" bundle create "$bundle" HEAD >/dev/null 2>&1 || { echo "remote-test: git bundle failed" >&2; exit 2; }

case $host in
mbp)
  scp -q "${ssh_opts[@]}" "$bundle" mbp:cfgd-remote.bundle || exit 2
  {
    cat <<EOF
set -u
export PATH="\$HOME/.cargo/bin:/opt/homebrew/bin:\$PATH"
free_gb() { df -g /System/Volumes/Data | awk 'NR==2{print \$4}'; }
# The cleanup is a trap so a failing or killed body still leaves no build output.
# The test homes are named by test_helpers; cargo test leaves one per test binary in the user temp folder.
cleanup() { rm -rf "\$HOME/cfgd/target" "\$HOME/cfgd-remote.bundle" "\$(getconf DARWIN_USER_TEMP_DIR)"cfgd-unguarded-test-home-*; echo "FREE GB after: \$(free_gb)"; }
trap cleanup EXIT
echo "FREE GB before: \$(free_gb)"
[ "\$(free_gb)" -ge $min_free ] || { echo "remote-test: under $min_free GB free on mbp; nothing run" >&2; exit 3; }
cd "\$HOME/cfgd" || exit 2
git fetch -q "\$HOME/cfgd-remote.bundle" HEAD && git -c advice.detachedHead=false switch -q --detach --force FETCH_HEAD || exit 2
echo "HEAD \$(git rev-parse --short HEAD) (want $head)"
EOF
    cat "$body"
  } | ssh "${ssh_opts[@]}" mbp bash -s >"$log" 2>&1
  rc=$?
  # A dropped ssh session can kill the remote shell before its trap runs.
  # shellcheck disable=SC2016  # $HOME is the Mac's, expanded there
  ssh "${ssh_opts[@]}" mbp 'rm -rf "$HOME/cfgd/target" "$HOME/cfgd-remote.bundle"' >/dev/null 2>&1
  ;;
winserver)
  # PowerShell reading a script on stdin runs it a line at a time and drops a
  # multi-line block, so the script goes over as a file.
  run=$scratch/run.ps1
  {
    cat <<EOF
\$env:PATH = "\$HOME\\.cargo\\bin;C:\\Program Files\\Git\\usr\\bin;C:\\Program Files\\Git\\bin;C:\\wintest-shims;" + \$env:PATH
\$env:OPENSSL_DIR = 'C:/Program Files/OpenSSL'; \$env:RUSTFLAGS = '-D warnings'; \$env:CARGO_BUILD_JOBS = '1'
\$env:CARGO_TERM_COLOR = 'never'; \$env:CARGO_INCREMENTAL = '0'
Remove-Item env:SHELL -ErrorAction SilentlyContinue
function FreeGb { [math]::Round((Get-PSDrive C).Free/1GB,1) }
"FREE GB before: \$(FreeGb)"
try {
  # Inside the try, so a refusal still removes the shipped bundle and script.
  if ((FreeGb) -lt $min_free) { "remote-test: under $min_free GB free on winserver; nothing run"; exit 3 }
  Set-Location C:\\cfgd
  cmd /c "git fetch -q \$HOME\\cfgd-remote.bundle HEAD 2>&1" | Out-Null
  if (\$LASTEXITCODE -ne 0) { "remote-test: git fetch of the bundle failed on winserver; nothing run"; exit 2 }
  cmd /c "git -c advice.detachedHead=false switch -q --detach --force FETCH_HEAD 2>&1" | Out-Null
  if (\$LASTEXITCODE -ne 0) { "remote-test: git switch failed on winserver; nothing run"; exit 2 }
  \$at = cmd /c "git rev-parse --short HEAD"
  "HEAD \$at (want $head)"
  # A stale checkout would test another commit and could still exit 0.
  if (\$at -ne '$head') { "remote-test: winserver is at \$at; nothing run"; exit 2 }
EOF
    cat "$body"
    cat <<'EOF'
} finally {
  # Runs on a failing body too, so no build output outlives the run.
  Remove-Item -Recurse -Force C:\cfgd\target -ErrorAction SilentlyContinue
  Remove-Item -Force $HOME\cfgd-remote.bundle, $HOME\cfgd-remote-run.ps1 -ErrorAction SilentlyContinue
  Remove-Item -Recurse -Force "$env:TEMP\cfgd-unguarded-test-home-*" -ErrorAction SilentlyContinue
  "FREE GB after: $(FreeGb)"
}
EOF
  } >"$run"
  scp -q "${ssh_opts[@]}" "$bundle" winserver:cfgd-remote.bundle || exit 2
  if ! scp -q "${ssh_opts[@]}" "$run" winserver:cfgd-remote-run.ps1; then
    # shellcheck disable=SC2016  # $HOME is PowerShell's, expanded on the Windows host
    ssh "${ssh_opts[@]}" winserver 'Remove-Item -Force $HOME\cfgd-remote.bundle -ErrorAction SilentlyContinue'
    exit 2
  fi
  # shellcheck disable=SC2016  # $HOME is PowerShell's, expanded on the Windows host
  ssh "${ssh_opts[@]}" winserver 'powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $HOME\cfgd-remote-run.ps1' >"$log" 2>&1
  rc=$?
  # The VM starves for memory during a link and ssh can drop while cargo keeps
  # running; deleting under a live build would break it, so say so and stop.
  [ "$rc" -eq 255 ] && echo "remote-test: ssh dropped; a build may still be running on winserver and its output is still there" >&2
  ;;
*)
  echo "remote-test: unknown host $host" >&2
  exit 2
  ;;
esac
exit "$rc"
