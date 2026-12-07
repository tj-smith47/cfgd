#!/usr/bin/env bash
# Flag every demo GIF whose render inputs changed since the commit its take was
# recorded at (its line in demo/recorded.txt, copied by stamp.sh from the take),
# and every GIF whose stamp no take wrote: the GIF must have been committed
# after its stamped commit.
#
# The inputs are deliberately broad: the tape, the demo image and scripts, the
# chart and release images the cluster takes install, the workspace manifests
# and lockfile, and every file under crates/ except test code, changelogs and
# the test-fixtures crate (fixtures and snapshots a crate embeds count; a crate
# added later joins by existing). A dependency or chart change therefore flags
# every GIF. A change that moves nothing is flagged too, and the answer to either
# is the same: re-record the GIF, which rewrites its stamp. There is no other way
# to clear a flag.
#
# Two exceptions. The release bump commit (`BUMP_SUBJECT`, the subject prefix
# release.yml skips on) rewrites version numbers and image tags only, and the
# demo builds every binary and image from source, so a file counts as changed
# only when a commit other than a bump touched it. Counting the bump would turn
# master CI red after every release until all eight GIFs were re-recorded. And a
# Rust source whose every added or removed line is blank or a plain `//` or
# `//!` comment compiles to the same binary, so it does not count either. A
# `///` doc comment counts only in a file clap or schemars reads doc comments
# from (one naming `Parser`, `Args`, `Subcommand`, `ValueEnum` or `JsonSchema`,
# or carrying a `#[command(`, `#[arg(`, `#[clap(` or `#[schemars(` attribute, at
# the stamp or at HEAD): clap renders such a comment as help text and schemars as the
# `cfgd explain` descriptions, both of which the takes print. Anywhere else a
# `///` line is rustdoc, which no take prints. The line test is textual, so a
# `//` line inside a multi-line string literal is taken for a comment; no demo
# prints such a string.
set -euo pipefail

cd "$(dirname "$0")/../.."

FILE=demo/recorded.txt
if [ ! -f "$FILE" ]; then
    echo "$FILE does not exist, so no GIF can be checked." >&2
    exit 1
fi

COMMON=(
    demo/Dockerfile demo/scripts .dockerignore crates Cargo.toml Cargo.lock
    chart Dockerfile.operator.release Dockerfile.csi.release
)
# The checker and the stamp writer run after a take and render nothing, so a
# change to either leaves every GIF as it was.
EXCLUDED=(
    ':(exclude)demo/scripts/check-sync.sh'
    ':(exclude)demo/scripts/stamp.sh'
    ':(exclude)crates/cfgd-test-fixtures'
    ':(exclude,glob)**/CHANGELOG.md'
    ':(exclude,glob)**/tests.rs'
    ':(exclude,glob)**/tests/**/*.rs'
    ':(exclude,glob)**/test_helpers*'
    ':(exclude,glob)**/test_helpers*/**'
)
BUMP_SUBJECT='^chore(release): bump'
export LC_ALL=C

# Print the paths on stdin except each `.rs` under crates/ whose diff from the
# stamp to HEAD adds or removes only blank lines, `//` comments and `//!` module
# docs, and `///` docs too in a file no clap or schemars derive reads (see the
# header). The hunk lines are judged with awk, which reads its whole input, so a
# long diff cannot fail the pipeline through SIGPIPE under pipefail.
# A token test over the whole file: a derive list often spans lines, and a
# token that also names something else only makes the file count.
DOC_READERS='Parser|Args|Subcommand|ValueEnum|JsonSchema|#\[(command|arg|clap|schemars)\('

# True when either side of the diff may hand its `///` comments to clap or
# schemars. A side that does not exist (an added or deleted file) is skipped;
# a file missing at both ends cannot be judged, so it counts.
reads_doc_comments() {
    local since="$1" path="$2" side seen=0 body
    for side in "$since" HEAD; do
        body="$(git show "$side:$path" 2>/dev/null)" || continue
        seen=1
        grep -Eq "$DOC_READERS" <<<"$body" && return 0
    done
    [ "$seen" -eq 0 ]
}

drop_comment_only_rust() {
    local since="$1" path noncomment docs
    while IFS= read -r path; do
        case "$path" in
            crates/*.rs)
                docs=1
                reads_doc_comments "$since" "$path" || docs=0
                noncomment="$(git diff -U0 "$since" HEAD -- "$path" \
                    | awk -v docs="$docs" '
                           /^(\+\+\+|---) [ab]\// { next }
                           /^[-+]/ {
                               line = substr($0, 2)
                               sub(/^[[:space:]]+/, "", line)
                               if (line == "") next
                               if (line ~ /^\/\/([^\/]|!|$)/) next
                               if (!docs && line ~ /^\/\/\//) next
                               n++
                           }
                           END { print n + 0 }')"
                [ "$noncomment" -eq 0 ] && continue
                ;;
        esac
        printf '%s\n' "$path"
    done
}

failed=0
checked=0
# `read` fails on a last line with no newline after filling the fields, so the
# second test is what keeps that line from being dropped unchecked.
while read -r gif tape sha extra || [ -n "$gif" ]; do
    case "$gif" in '' | '#'*) continue ;; esac
    checked=$((checked + 1))
    if [ -z "$sha" ] || [ -n "$extra" ] || ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]]; then
        echo "$FILE: the line for $gif is not \`<gif> <tape> <40-hex commit>\`."
        failed=1
        continue
    fi
    if [ ! -f "demo/$gif" ] || [ ! -f "demo/$tape" ]; then
        echo "$FILE: the line for $gif names a file demo/ does not hold (demo/$gif, demo/$tape)."
        failed=1
        continue
    fi
    # Nothing can be said about a GIF whose commit is gone, so it fails.
    if ! git cat-file -e "${sha}^{commit}" 2>/dev/null; then
        echo "demo/$gif: recorded at $sha, a commit this clone does not have: a shallow clone, or the stamped commit was rewritten (rebase, reword, rebase-merge or squash-merge) after the take. Re-record the GIF."
        failed=1
        continue
    fi
    # A take commits its GIF after the commit it recorded, so a stamp that is not
    # a strict ancestor of the GIF's last commit was written by hand.
    gif_at="$(git log -1 --format=%H -- "demo/$gif")"
    if [ -z "$gif_at" ] || [ "$gif_at" = "$sha" ] || ! git merge-base --is-ancestor "$sha" "$gif_at"; then
        echo "demo/$gif: stamped at $sha, but the GIF was last committed at ${gif_at:-nowhere}, which is no later commit, so no take wrote the stamp. Re-record the GIF."
        failed=1
        continue
    fi
    inputs=("demo/$tape" "${COMMON[@]}" "${EXCLUDED[@]}")
    # A path counts when it differs from the stamp and a non-bump commit since
    # touched it. `git log` lists no files for a merge, but the commits a merge
    # brings in are in the range and list their own.
    changed="$(comm -12 \
        <(git diff --name-only "$sha" HEAD -- "${inputs[@]}" | sort -u) \
        <(git log --format= --name-only --invert-grep \
            --grep="$BUMP_SUBJECT" "$sha..HEAD" -- "${inputs[@]}" | sed '/^$/d' | sort -u))"
    if [ -n "$changed" ]; then
        changed="$(drop_comment_only_rust "$sha" <<<"$changed")"
    fi
    if [ -n "$changed" ]; then
        count="$(grep -c '' <<<"$changed")"
        echo "demo/$gif: recorded at $sha, $count render inputs changed since:"
        sed -n '1,10s/^/  /p' <<<"$changed"
        failed=1
    fi
done < "$FILE"

if [ "$checked" -eq 0 ]; then
    echo "$FILE holds no GIF line, so nothing was checked." >&2
    exit 1
fi
if [ "$failed" -ne 0 ]; then
    echo "Re-record each GIF named above with its \`task demo*\` target; the take rewrites its line in $FILE."
    exit 1
fi
echo "All $checked demo GIFs were recorded after their last render-input change."
