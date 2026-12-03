#!/usr/bin/env bash
# cfgd code quality audit
# Uses block-aware test filtering: an awk pass strips #[cfg(test)] blocks
# by tracking brace depth, so violations inside test modules are correctly ignored.
#
# Workspace layout: crates/<crate>/src/, one per crate: cfgd-schema, cfgd-crd, cfgd-core,
# cfgd, cfgd-csi, cfgd-operator, cfgd-test-fixtures.
set -euo pipefail
cd "$(dirname "$0")/../.."

# The workspace files built only for tests although their names do not say so.
# cfgd-core's `test_only_files_below` derives the set, and the test
# `test_only_files_list_matches_the_derivation` fails when this copy is stale.
TEST_ONLY_LIST=.claude/scripts/test-only-files.txt
if [[ ! -s "$TEST_ONLY_LIST" ]]; then
    echo "audit: $TEST_ONLY_LIST is missing or empty; run: task test-only-files:bless" >&2
    exit 2
fi
declare -A TEST_ONLY_FILES=()
TEST_ONLY_GLOBS=()
while IFS= read -r f; do
    [[ -n "$f" ]] || continue
    TEST_ONLY_FILES["$f"]=1
    TEST_ONLY_GLOBS+=(--glob "!$f")
done < "$TEST_ONLY_LIST"
# One `<path>:` alternative per listed file, for filters over `file:line:` hits.
TEST_ONLY_RE="$(sed -e 's/[.]/\\./g' -e 's/$/:/' "$TEST_ONLY_LIST" | paste -sd'|')"

# Whether a scanned file holds tests alone: named as a test module (the rule
# cfgd-core's `is_test_source` states) or listed above.
is_test_file() {
    case "$1" in
        */tests.rs|*/tests_*.rs|*/tests/*) return 0 ;;
    esac
    [[ -n "${TEST_ONLY_FILES["crates/${1#*crates/}"]-}" ]]
}

ERRORS=0
WARNINGS=0

# SRC_ROOTS names production code only. crates/cfgd-test-fixtures/src is the
# code crates/cfgd/tests/ shares, so the lib-code rules (no unwrap, no raw
# Command) leave it out the same way they leave out every tests/ directory.
SRC_ROOTS=(crates/cfgd-schema/src crates/cfgd-crd/src crates/cfgd-core/src crates/cfgd/src crates/cfgd-csi/src crates/cfgd-operator/src)

# --- Formatting helpers ---

_color()  { printf '\033[%sm' "$1"; }
_reset()  { printf '\033[0m'; }
_red()    { _color "0;31"; }
_yellow() { _color "0;33"; }
_green()  { _color "0;32"; }
_bold()   { _color "1"; }

log_error()   { _red;    printf "ERROR"; _reset; printf ": %s\n" "$1"; ERRORS=$((ERRORS + 1)); }
log_warn()    { _yellow; printf "WARN";  _reset; printf ":  %s\n" "$1"; WARNINGS=$((WARNINGS + 1)); }
log_ok()      { _green;  printf "OK";    _reset; printf ":    %s\n" "$1"; }
log_section() { printf "\n--- %s ---\n" "$1"; }

# Bound a report to its first `n` lines. `head` closes the pipe as soon as it
# has them, and the SIGPIPE that follows fails the pipeline under `set -o
# pipefail` — aborting the audit precisely on the runs with the most to say.
# awk drains its input instead, so the producer always finishes writing.
first_lines() { awk -v n="$1" 'NR <= n'; }

# --- Shared awk library ---
# Prepend to any awk program that counts braces or honours an `<x>-ok:` marker,
# so every gate answers "is this code?" and "is this exempt?" the same way. A
# brace inside a string literal, a `'{'` char literal or a `//` comment is not
# code structure: counted raw, one `let closer = "}";` ends a span early and
# everything after it stops being scanned. A marker inside a message string is
# not an annotation either — that would let a call exempt itself by naming the
# escape hatch in its own text.
# shellcheck disable=SC2016  # an awk program; the $ fields belong to awk
AWK_LIB='
BEGIN { RAW_HASHES = -1; IN_STR = 0 }
function hashes_str(n,   s) { s = ""; while (n-- > 0) s = s "#"; return s }
# `n` bytes of a placeholder that is never real Rust syntax (no caller matches
# `\001` in a bracket count or a token regex), standing in for stripped literal
# content so `code_only`s output stays the same LENGTH as its input. Every
# deletion site below pads with this instead of dropping bytes, so an index
# found by scanning `code` still names the same offset in the raw line — the
# property `strip_attr_lines` relies on to recover a declaration trailing an
# attributes closing bracket on the same physical line.
function placeholder(n,   s) { s = ""; while (n-- > 0) s = s "\001"; return s }
# The code half of one line, with every literal and comment replaced by
# `placeholder()` (never deleted — see above) and the comment half in
# LAST_COMMENT. Raw-string state carries across calls, so a caller must invoke
# this exactly ONCE per line and feed the lines of a file in order — twice on
# one line double-advances the state machine.
function code_only(line,   q, out, i, j, n, c, h, closer, p) {
    LAST_COMMENT = ""
    # Fast path: nothing on this line can open a literal or a comment.
    if (RAW_HASHES < 0 && !IN_STR && line !~ /["\047\/]/) return line
    q = sprintf("%c", 39)
    out = ""
    i = 1
    n = length(line)
    while (i <= n) {
        # A plain Rust string literal spans lines freely (with or without a
        # trailing backslash), so an unterminated one carries its state to the
        # next line. Read as code, its continuation lines pair the wrong quotes
        # and a `layer";` tail parses as an `r"` raw-string opener that then
        # swallows the rest of the file.
        if (IN_STR) {
            while (i <= n) {
                c = substr(line, i, 1)
                if (c == "\\") { i += 2; continue }
                i++
                if (c == "\"") { IN_STR = 0; break }
            }
            if (IN_STR) return out placeholder(n - length(out))
            out = out placeholder(i - 1 - length(out))
            continue
        }
        if (RAW_HASHES >= 0) {
            closer = "\"" hashes_str(RAW_HASHES)
            p = index(substr(line, i), closer)
            if (p == 0) return out placeholder(n - length(out))
            i += p - 1 + length(closer)
            RAW_HASHES = -1
            out = out placeholder(i - 1 - length(out))
            continue
        }
        c = substr(line, i, 1)
        if (c == "/") {
            if (substr(line, i + 1, 1) == "/") {
                LAST_COMMENT = substr(line, i)
                return out placeholder(n - i + 1)
            }
            out = out c
            i++
            continue
        }
        if (c == "r" || c == "b") {
            h = raw_open_hashes(line, i)
            if (h >= 0) {
                j = i + RAW_OPEN_LEN
                closer = "\"" hashes_str(h)
                p = index(substr(line, j), closer)
                if (p == 0) { RAW_HASHES = h; return out placeholder(n - i + 1) }
                out = out placeholder(j + p - 1 + length(closer) - i)
                i = j + p - 1 + length(closer)
                continue
            }
            out = out c
            i++
            continue
        }
        if (c == q) {
            # A char literal is two or three characters inside the quotes;
            # anything else opening with a quote is a lifetime, which is code.
            if (substr(line, i + 1, 1) == "\\" && substr(line, i + 3, 1) == q) {
                out = out placeholder(4)
                i += 4
                continue
            }
            if (substr(line, i + 2, 1) == q) {
                out = out placeholder(3)
                i += 3
                continue
            }
            out = out q
            i++
            continue
        }
        if (c == "\"") {
            j = i + 1
            while (j <= n) {
                c = substr(line, j, 1)
                if (c == "\\") { j += 2; continue }
                if (c == "\"") break
                j++
            }
            if (j > n) { IN_STR = 1; return out placeholder(n - i + 1) }
            out = out placeholder(j - i + 1)
            i = j + 1
            continue
        }
        out = out c
        i++
    }
    return out
}
# Hash count of a raw-string opener (`r"`, `r#"`, `br##"`, …) starting at `i`,
# or -1 when this is an ordinary identifier. Sets RAW_OPEN_LEN to the length of
# the opener.
function raw_open_hashes(line, i,   j, h) {
    j = i
    if (substr(line, j, 1) == "b") j++
    if (substr(line, j, 1) != "r") return -1
    j++
    h = 0
    while (substr(line, j, 1) == "#") { h++; j++ }
    if (substr(line, j, 1) != "\"") return -1
    RAW_OPEN_LEN = j - i + 1
    return h
}
function is_comment_line(line) {
    return (line ~ /^[^:]*:[0-9]+:[[:space:]]*\/\//)
}
# A marker counts only inside a comment and only with a reason after it, so a
# call cannot exempt itself by naming the escape hatch in its own message.
function carries_marker(comment, marker) {
    return (comment ~ (marker "[[:space:]]*[^[:space:]]"))
}
# The line above only lends its marker when it IS a comment line: a previous
# CALL carrying its own marker used to exempt the unmarked call beneath it.
function marker_applies(comment, prev_line, prev_comment, marker) {
    if (carries_marker(comment, marker)) return 1
    if (is_comment_line(prev_line) && carries_marker(prev_comment, marker)) return 1
    return 0
}
'

# --- Fail loudly when a hard-coded scan directory no longer exists ---
# A gate whose scope directory was renamed finds nothing and prints OK forever,
# which is the one failure mode signature/domain anchoring exists to avoid.
require_dirs() {
    local label="$1"
    shift
    local missing=() d
    for d in "$@"; do
        [[ -d "$d" ]] || missing+=("$d")
    done
    if [[ ${#missing[@]} -gt 0 ]]; then
        log_error "$label: scan directory missing — this gate is scanning nothing (rename it here too): ${missing[*]}"
        return 1
    fi
    return 0
}

# The file-list counterpart: a gate driven by an enumerated set of paths skips a
# renamed member (`[[ -f ]] || continue`) and still reports the set clean.
require_files() {
    local label="$1"
    shift
    local missing=() f
    for f in "$@"; do
        [[ -f "$f" ]] || missing+=("$f")
    done
    if [[ ${#missing[@]} -gt 0 ]]; then
        log_error "$label: scanned file missing — this gate is skipping it (rename it here too): ${missing[*]}"
        return 1
    fi
    return 0
}

require_dirs "workspace source scan" "${SRC_ROOTS[@]}" || true

# --- Fail loudly when a tool a gate SEARCHES WITH is missing ---
# Nine gates below are shaped `if hits=$(rg …) && [ -n "$hits" ]`, whose failure
# arm is indistinguishable from "found nothing": on a host without ripgrep the
# banned-old-API, indent-hack, kv-indent, direct-terminal-types,
# structured-output-coverage, all four path-handling waves and the owner
# comparator gates report a clean run having searched nothing at all. That is the
# same vacuous-green shape require_dirs exists to prevent, so it is checked the
# same way rather than trusted to the environment.
if ! command -v rg >/dev/null 2>&1; then
    log_error "ripgrep (rg) not found — the rg-based gates (banned old-API calls, indent hacks, direct terminal types, structured-output coverage, path-handling waves, owner ordering) would search nothing and pass silently"
fi

# --- Strip test blocks from a file and output non-test lines ---
# Every gate below re-strips the same files, and the strip now parses literals
# character by character, so the result is cached per file for the run.
STRIP_CACHE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cfgd-audit.XXXXXX")"
trap 'rm -rf "$STRIP_CACHE_DIR"' EXIT

strip_test_blocks_from_file() {
    local filepath="$1"
    local cached="$STRIP_CACHE_DIR/${filepath//\//__}"
    if [[ -f "$cached" ]]; then
        cat "$cached"
        return 0
    fi
    _strip_test_blocks_uncached "$filepath" | tee "$cached"
}

_strip_test_blocks_uncached() {
    _split_test_spans "$1" prod
}

# The ONE reading of where a `#[cfg(test)]` span starts and ends, printing the
# lines outside every span (`prod`) or inside one (`test`). The strip and the
# extract are two views of the same split, so they share this program: with a
# copy each, a brace-less `#[cfg(test)]` statement can end at its `;` in one
# view and run on to the enclosing block's closing brace in the other, which
# files the production lines after it under "test code".
_split_test_spans() {
    awk -v filepath="$1" -v want="$2" "$AWK_LIB"'
    BEGIN { in_test = 0; test_depth = 0 }
    { code = code_only($0) }
    /^[[:space:]]*#\[cfg\(test\)\]/ {
        in_test = 1
        test_depth = 0
        next
    }
    in_test {
        opens = gsub(/{/, "{", code)
        closes = gsub(/}/, "}", code)
        test_depth += opens - closes
        if (want == "test") print filepath ":" NR ":" $0
        if (test_depth <= 0 && opens + closes > 0) {
            in_test = 0
            test_depth = 0
        } else if (test_depth == 0 && opens + closes == 0 && code ~ /;[[:space:]\001]*$/) {
            in_test = 0
        }
        next
    }
    want == "prod" { print filepath ":" NR ":" $0 }
    ' "$1"
}

# --- Drop the lines inside every `impl <Trait> for <Type>` block ---
# A method inside a trait impl is one type's answer to the TRAIT: its name and
# signature are the trait's, and many types give the same one-line answer
# (`Ok(None)`, `Some("upgrade")`), so a repeat there is no evidence of
# copy-paste. Reads the `<file>:<line>:<text>` stream
# `strip_test_blocks_from_file` produces and drops the whole block, header
# included; a trait's default methods, every inherent method and every free
# function still reach the duplicate gate. `for<'a>` (a HRTB bound) needs no
# exclusion — it carries no space after `for`. Brace depth is counted through
# `code_only`, so a brace inside a string or a comment cannot desynchronise the
# tracker, and a header whose `{` sits on a later line (a `where` clause) is
# still tracked, because the block is only left once a brace has actually opened.
drop_trait_impl_lines() {
    awk "$AWK_LIB"'
    BEGIN { depth = 0; in_impl = 0 }
    {
        line = $0
        sub(/^[^:]*:[0-9]+:/, "", line)
        code = code_only(line)
        if (!in_impl && code ~ /^[[:space:]]*impl[^A-Za-z0-9_].* for /) {
            in_impl = 1
            depth = 0
        }
        if (!in_impl) { print; next }
        opens = gsub(/{/, "{", code)
        was = depth
        depth += opens - gsub(/}/, "}", code)
        if (depth <= 0 && (was > 0 || opens > 0)) {
            in_impl = 0
            depth = 0
        }
    }
    '
}

# --- Drop the lines of a multi-line attribute (`#[...]`) ---
# A wrapped `#[serde(\n    deserialize_with = "…"\n)]` used to survive the DRY
# string-literal gate: the old filter dropped only a line that itself OPENED
# with `#[`, so a continuation line's value read as ordinary code and one
# attribute's literal counted once per call site instead of zero times.
# Bracket depth is counted through `code_only`, so a value holding `[` or `]`
# cannot desynchronise the tracker, mirroring `drop_trait_impl_lines` above.
strip_attr_lines() {
    awk "$AWK_LIB"'
    BEGIN { depth = 0; in_attr = 0 }
    {
        line = $0
        sub(/^[^:]*:[0-9]+:/, "", line)
        code = code_only(line)
        if (!in_attr && code ~ /^[[:space:]]*#!?\[/) {
            in_attr = 1
            depth = 0
        }
        if (!in_attr) { print; next }
        opens = gsub(/[(\[]/, "&", code)
        was = depth
        depth += opens - gsub(/[)\]]/, "&", code)
        if (depth <= 0 && (was > 0 || opens > 0)) {
            in_attr = 0
            depth = 0
            # A declaration trailing the closing bracket on this same line: the
            # split point found by walking `code` names the same offset in
            # `line` because `code_only` pads every stripped literal to its
            # original length instead of deleting it, so `code` and `line`
            # never drift apart in length even when the line carries a string.
            # `seen_open` gates the break on depth having gone positive at
            # least once (carried in via `was`, or opened on this line) —
            # without it a fully single-line attribute (`was == 0`) broke on
            # its first, non-bracket character, since `d` starts at 0 and
            # `d <= 0` alone cannot tell "never opened" from "just closed".
            d = was
            seen_open = (was > 0)
            for (i = 1; i <= length(code); i++) {
                c1 = substr(code, i, 1)
                if (c1 == "(" || c1 == "[") { d++; seen_open = 1 }
                else if (c1 == ")" || c1 == "]") d--
                if (seen_open && d <= 0) break
            }
            tail = substr(line, i + 1)
            if (tail ~ /[^[:space:]]/) {
                print substr($0, 1, length($0) - length(line)) tail
            }
        }
    }
    '
}

# --- Extract test blocks from a file (the inverse of strip) ---
# The test-hygiene gates (sleep-ok, raw-capture-ok) anchor to
# TEST code only — a raw sleep or a raw capture-buffer read is a production
# concern nowhere else. A whole-file test module (the same naming convention
# `strip_test_blocks_from_file`'s callers exclude) is entirely in scope; an
# inline `#[cfg(test)] mod tests { … }` block within a production file
# contributes only its own span, tracked the same brace-depth way the strip
# does. Cached per file for the run, same as the strip.
extract_test_blocks_from_file() {
    local filepath="$1"
    local cached="$STRIP_CACHE_DIR/${filepath//\//__}.testonly"
    if [[ -f "$cached" ]]; then
        cat "$cached"
        return 0
    fi
    _extract_test_blocks_uncached "$filepath" | tee "$cached"
}

_extract_test_blocks_uncached() {
    local filepath="$1"
    if is_test_file "$filepath"; then
        awk -v filepath="$filepath" '{ print filepath ":" NR ":" $0 }' "$filepath"
        return 0
    fi
    _split_test_spans "$filepath" test
}

# --- Core check function ---
# Usage: check_pattern <severity> <label> <pattern> <exclude_pattern>
#   Searches ALL .rs files across all workspace crates (excluding test blocks).
#   exclude_pattern: grep -v pattern to exclude allowed directories/files (optional)
# The corpus every check_pattern gate reads: the workspace source roots
# normally, and EXACTLY the path CFGD_AUDIT_PATH names when the audit-tests
# driver scopes a run to one fixture. Without the second arm a check_pattern
# gate is unreachable from a fixture — it would keep scanning crates/ and
# report OK no matter what the fixture contains, so a `bad_*.txt` written to
# prove such a gate proves nothing. The rg-based gates already honour the same
# variable; this makes the scoping mechanism one mechanism.
# Extension-blind on purpose: fixtures are `.txt` so they sit outside the cargo
# source tree.
# A gate whose population is not the Rust sources names it as the arguments, a
# command printing NUL-separated paths: `audit_scan_files git ls-files -z -- '*.sh'`.
audit_scan_files() {
    if [[ -n "${CFGD_AUDIT_PATH:-}" ]]; then
        find "$CFGD_AUDIT_PATH" -type f -print0 2>/dev/null
    elif (($#)); then
        "$@"
    else
        find "${SRC_ROOTS[@]}" -name '*.rs' -print0 2>/dev/null
    fi
}

# Whether a gate reading a FIXED population should run at all.
#
# The audit-tests driver points CFGD_AUDIT_PATH at one fixture and runs this
# whole script once per fixture. A gate that cannot be scoped to that path
# reports on the repository instead, which is the same answer for every
# fixture and a full scan of the workspace each time. Skipping those is what
# keeps a fixture suite proportional to the fixtures.
gate_is_in_scope() {
    [[ -z "${CFGD_AUDIT_PATH:-}" ]]
}

check_pattern() {
    local severity="$1"
    local label="$2"
    local pattern="$3"
    local exclude_pattern="${4:-}"

    local results=""
    while IFS= read -r -d '' rsfile; do
        local file_results
        file_results=$(strip_test_blocks_from_file "$rsfile" | grep -E "$pattern" || true)
        if [[ -n "$file_results" ]]; then
            results="${results}${file_results}"$'\n'
        fi
    done < <(audit_scan_files)

    # Apply exclude filter
    if [[ -n "$exclude_pattern" ]]; then
        results=$(grep -v -E "$exclude_pattern" <<<"$results" || true)
    fi

    # Remove blank lines
    results=$(echo "$results" | sed '/^$/d')

    if [[ -n "$results" ]]; then
        case "$severity" in
            error) log_error "$label" ;;
            warn)  log_warn "$label"  ;;
        esac
        echo "$results" | first_lines 20
    else
        log_ok "$label"
    fi
}

# --- Module boundary check for cfgd-core ---
# Usage: check_core_boundary <module> <forbidden_imports>
#   module:            directory name under crates/cfgd-core/src/ (e.g., "sources")
#   forbidden_imports: colon-separated crate module names that must not be imported
check_core_boundary() {
    local module="$1"
    local forbidden="$2"
    local module_dir="crates/cfgd-core/src/$module"

    [[ ! -d "$module_dir" ]] && return 0

    IFS=':' read -ra imports <<< "$forbidden"
    local pattern
    pattern=$(printf 'use crate::%s|' "${imports[@]}")
    pattern="${pattern%|}"

    local results=""
    while IFS= read -r -d '' rsfile; do
        local file_results
        file_results=$(strip_test_blocks_from_file "$rsfile" | grep -E "$pattern" || true)
        if [[ -n "$file_results" ]]; then
            results="${results}${file_results}"$'\n'
        fi
    done < <(find "$module_dir" -name '*.rs' -print0 2>/dev/null)

    results=$(echo "$results" | sed '/^$/d')

    if [[ -n "$results" ]]; then
        log_error "$module/ must not import ${forbidden//:/, }"
        echo "$results" | first_lines 10
    fi
}

# --- Run all checks ---

_bold; printf "=== cfgd Code Quality Audit ===\n"; _reset

log_section "Output Centralization"
# All four write macros, not just the `ln` pair: Hard Rule #1 bans `print!` and
# `eprint!` by name, and a gate anchored on `println!\(` never sees either —
# `print!("{}", …)` is one character away from the banned call and was invisible
# here. The leading class keeps `eprint` from matching as `print`'s suffix, so
# each macro is judged on its own name.
# `src/bin/` joins main.rs: a `[[bin]]` entry point owns its stdout the same way
# the crate's own main does (gen-crds streams a CRD document to a pipe).
check_pattern error \
    "No print!/println!/eprint!/eprintln! outside output/, main.rs and src/bin/" \
    '(^|[^[:alnum:]_])e?print(ln)?!\(' \
    'output/|main\.rs:|src/bin/'

log_section "Tools With A Seam-Honouring Factory Go Through It"
# Each tool here has one seam-honouring factory, and the service managers,
# the registry, the user session and the running kernel among them reach
# state of the host no test home contains. Two shapes defeat both the test
# seam and the timeout, so both are named:
#   Command::new("<tool>")         unshimmable, so a test reaches the host's
#                                  own tool, and for systemctl unbounded: a
#                                  systemd-less host pays the ~90s D-Bus
#                                  connect timeout per unit
#   command_available("<tool>")    answers from PATH while the spawn beside it
#                                  answers from the seam, so a shimmed test
#                                  reports "unavailable" and silently skips
#                                  the branch it shimmed
# The tool list is read off the factories: every `tool_cmd(<X>_BIN_ENV,
# "<tool>")` in cfgd-core and cfgd production code, with a `.exe` suffix
# folded, so a factory added anywhere there joins the gate. A comment line is
# no spawn. The device gateway's enrollment check spawns `ssh-keygen` and
# `gpg` itself (module-boundaries.md's `gateway/` row; the operator has no
# tool seam), so a gateway line is judged by its own check, against the tool
# list less those two: each spawn on the line is judged, and a line spawning
# `ssh-keygen` beside any other tool is caught. Test code is skipped, inline `#[cfg(test)]` blocks and test-only
# files alike: a test that drives the real tool on purpose (a throwaway key
# generated with gpg or ssh-keygen) is not a production spawn.
FACTORY_TOOLS=$(grep -rhoE 'tool_cmd\(((crate|cfgd_core)::)?([a-z_]+::)*[A-Z_]+_BIN_ENV, "[^"]+"\)' \
    --include='*.rs' crates/cfgd-core/src crates/cfgd/src |
    sed -E 's/.*"([^"]+)"\)$/\1/; s/\.exe$//' | sort -u | paste -sd '|' -)
if [[ -z "$FACTORY_TOOLS" ]]; then
    log_error "the tool-factory gate read no tool off crates/cfgd-core/src and crates/cfgd/src"
else
    FACTORY_SKIPS=':[0-9]+:[[:space:]]*//|/tests\.rs:|/tests_[^/]*\.rs:|^[^:]*/src/([^:]*/)?tests/[^/:]*\.rs:|'"$TEST_ONLY_RE"
    check_pattern error \
        "tools with a seam-honouring factory ($FACTORY_TOOLS) spawned only via it (no raw Command/command_available)" \
        "(Command::new|command_available)\\(\"($FACTORY_TOOLS)(\\.exe)?\"\\)" \
        "cfgd-operator/src/gateway/|$FACTORY_SKIPS"
    GATEWAY_TOOLS=$(tr '|' '\n' <<<"$FACTORY_TOOLS" | { grep -vxE 'ssh-keygen|gpg' || true; } | paste -sd '|' -)
    check_pattern error \
        "the device gateway spawns no tool with a seam-honouring factory but ssh-keygen and gpg ($GATEWAY_TOOLS)" \
        "^[^:]*cfgd-operator/src/gateway/[^:]*:[0-9]+:.*(Command::new|command_available)\\(\"($GATEWAY_TOOLS)(\\.exe)?\"\\)" \
        "$FACTORY_SKIPS"
fi

log_section "One Rendering of a Child's Exit"
# `status.code()` is None for a process a signal killed, so `unwrap_or(-1)`
# prints `exit code -1` — a number no process ever returned, and the shape an
# interrupted run produces most often. The sites that matter most are the ones
# `command_output_with_timeout` KILLS on timeout: they are guaranteed to reach
# the None arm. `cfgd_core::exit_status_reason` is the one rendering; it names
# the signal instead.
# `util/process.rs` is the function's own home, where the banned idiom is
# quoted in its doc comment as the thing not to write.
check_pattern error \
    "Child-exit wording via cfgd_core::exit_status_reason (no status.code().unwrap_or(-1))" \
    'code\(\)[[:space:]]*\.unwrap_or\(-1\)' \
    'util/process\.rs:'

log_section "No Unwrap in Library Code"
# Match .unwrap() but NOT .unwrap_or(), .unwrap_or_default(), .unwrap_or_else()
# Exclusions:
#   - main.rs / gen_crds.rs: binary entry points (expect is acceptable)
#   - tests.rs / tests_*.rs: test modules — test code is allowed to unwrap
#     freely (matches the anodizer anti-patterns convention).
#   - every file TEST_ONLY_LIST names (test_helpers.rs, test_kube_harness.rs, …)
#   - src/**/tests/*.rs: a directory declared `#[cfg(test)] mod tests;` from its parent
check_pattern error \
    "No .unwrap()/.expect() in library code" \
    '\.unwrap\(\)[^_]|\.unwrap\(\)$|\.expect\(' \
    'main\.rs:|gen_crds\.rs:|/tests\.rs:|/tests_[^/]*\.rs:|^[^:]*/src/([^:]*/)?tests/[^/:]*\.rs:|'"$TEST_ONLY_RE"

log_section "One Noun Per Concept"
# A counted package reads `3 packages` on every human surface — the status
# headline, the module table, an add/remove confirmation. `3 pkgs` is a second
# noun for one concept, and a reader who learns the surface says "pkgs" then
# greps for it in `-o json`, which says "packages".
#
# Narrow on the COUNTED form on purpose: `pkg` is also a real package manager
# name (FreeBSD's), so `"pkg"` as a manager literal is correct and must not be
# caught.
check_pattern error \
    "Counted packages read 'package(s)', never the 'pkg(s)' abbreviation" \
    'pluralize\([^)]*"pkgs?"|plural_noun\([^)]*"pkgs?"|"[^"]*[0-9}] pkgs?\b' \
    ""

log_section "Console/Indicatif Encapsulation"
check_pattern error \
    "console/indicatif/syntect only used in output/" \
    'use (console|indicatif|syntect)::' \
    'output/'

if gate_is_in_scope; then
log_section "User-Facing Advisories (config/module/source domains)"
# tracing::info!/warn!/error! is invisible without RUST_LOG — an advisory routed
# there is one the user never sees, and `info!` is the least visible of the
# three: the cfgd binary's own default filter is `warn`, so an info event needs
# both RUST_LOG and a reader. This is what happened to
# warn_on_legacy_theme_keys before it was rerouted through
# CfgdConfig.deprecations + printer.deprecation() (see output-module.md).
#
# Anchored on the DOMAIN: every non-test .rs under the three directories whose
# whole job is turning user-authored YAML/TOML into cfgd's typed config. An
# earlier revision anchored on a `fn (parse|load)_<name>(` signature and walked
# the function's brace span, which selected the wrong set twice over:
# warn_on_legacy_theme_keys — the exemplar this gate exists to prevent — is
# named neither parse_ nor load_, and neither is any of the advisory helpers a
# parse function calls (check_yaml_anchor_limit, read_manifest, …). Scanning the
# whole domain covers all of them, and needs no span walk to be defeated by a
# brace in a string literal or by a body-less trait signature. The domain
# carries no legitimate tracing::info!/warn!/error! today, so the marker below is the
# whole allow-list; the separate "Config Parsing Boundary" gate above keeps
# config-struct parsing from migrating out of these directories in the first
# place.
#
# Escape hatch (mirrors native-ok / spawn-blocking-ok): a genuinely internal
# diagnostic — one no interactive user is meant to read — stays legal when the
# call line or the line directly above it carries
#   // tracing-ok: <why this diagnostic is not user-facing>
# The marker counts only inside a comment, and only with a reason after it, so
# a call cannot exempt itself by naming the hatch in its own message string.
advisory_scope_dirs=(crates/cfgd-core/src/config crates/cfgd-core/src/modules crates/cfgd-core/src/sources)
require_dirs "user-facing advisory scan" "${advisory_scope_dirs[@]}" || true
advisory_violations=""
while IFS= read -r -d '' rsfile; do
    is_test_file "$rsfile" && continue
    file_hits=$(strip_test_blocks_from_file "$rsfile" | awk "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        code ~ /tracing::(info|warn|error)!/ &&
        !is_comment_line($0) &&
        !marker_applies(comment, prev, prev_comment, "tracing-ok:") { print }
        { prev = $0; prev_comment = comment }
    ')
    if [[ -n "$file_hits" ]]; then
        advisory_violations="${advisory_violations}${file_hits}"$'\n'
    fi
done < <(find "${advisory_scope_dirs[@]}" -name '*.rs' -print0 2>/dev/null)
advisory_violations=$(echo "$advisory_violations" | sed '/^$/d')
if [[ -n "$advisory_violations" ]]; then
    log_error "tracing::info!/warn!/error! in the config/module/source domains (invisible without RUST_LOG — route through the deprecations-Vec + printer.deprecation() pattern, or mark // tracing-ok: <why> if genuinely internal):"
    echo "$advisory_violations" | first_lines 20
else
    log_ok "No tracing::info!/warn!/error! in the config/module/source domains"
fi

log_section "Duplicate Narration (tracing::info! outside daemon/)"
# An `info!` is cfgd narrating itself, and every user-facing thing it has to say
# is already a Printer line. What the tracing channel adds at that level is a
# second copy of the same sentence, written to the one stream the live region
# repaints — which strands the last paint of whatever bar is on screen (cfgd
# module push printed its result three times that way and froze its spinner).
# The binary's default filter is `warn` for exactly that reason, so an info!
# outside the daemon is a line nobody sees AND a strand risk when they do.
#
# daemon/ is the whole exemption, on its merits: there the log IS
# the output — a service under systemd/launchd prints its ticks to journald
# through this channel and no other, which is why `cfgd daemon run` keeps `info`
# as its tracing floor (main.rs::runs_reconcile_loop).
#
# Same // tracing-ok: <why> hatch as the domain gate above.
narration_scope_dirs=(crates/cfgd-core/src crates/cfgd/src)
require_dirs "duplicate narration scan" "${narration_scope_dirs[@]}" || true
narration_violations=""
while IFS= read -r -d '' rsfile; do
    is_test_file "$rsfile" && continue
    case "$rsfile" in
        */daemon/*) continue ;;
    esac
    file_hits=$(strip_test_blocks_from_file "$rsfile" | awk "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        code ~ /tracing::info!/ &&
        !is_comment_line($0) &&
        !marker_applies(comment, prev, prev_comment, "tracing-ok:") { print }
        { prev = $0; prev_comment = comment }
    ')
    if [[ -n "$file_hits" ]]; then
        narration_violations="${narration_violations}${file_hits}"$'\n'
    fi
done < <(find "${narration_scope_dirs[@]}" -name '*.rs' -print0 2>/dev/null)
narration_violations=$(echo "$narration_violations" | sed '/^$/d')
if [[ -n "$narration_violations" ]]; then
    log_error "tracing::info! outside daemon/ (a second copy of a line the Printer already prints, on the stream the live region repaints — demote to debug!, delete it, or mark // tracing-ok: <why>):"
    echo "$narration_violations" | first_lines 20
else
    log_ok "No tracing::info! outside daemon/"
fi

log_section "Comment Voice — No Session-Narrative or Self-Citation"
# critical.md item 8 bans assistant citations ("we", "I", "Claude"),
# session-narrative markers (Plan/Phase/Task/Step/Wave/Cycle/Session/Round +
# a number, "Fix round", "§") in comments: a comment renders nowhere a future
# reader can see who wrote it or which turn produced it, so a first-person,
# session-relative or numbered-marker word in one is the assistant narrating
# its own turn rather than documenting the code. Anchored on the COMMENT half
# of a line via code_only/LAST_COMMENT, never the code half, so an identifier
# or string literal spelling one of these words is untouched.
#
# Test code and build scripts are walked too: their comments render nowhere a
# future reader can see who wrote them either, so there is no file-skip case
# here — every *.rs under crates/ is scanned whole, test modules, fixtures and
# build.rs included.
#
# `Claude Code` is a real external product name cfgd documents as a peer of
# Gemini/Copilot/Codex/Cursor in the multi-provider skill renderer, and is
# exempted as a compound; a bare `Claude` outside that phrase is still the
# self-citation the rule bans. A numbered marker matches only a CAPITALIZED
# label (`Phase 9`, `Step 3`) immediately followed by a number, so an
# ordinary lowercase word ("phase" as in "gated-off phase") is untouched.
#
# A review-finding TAG (`B1`, `W4`, `S24`) is the same narration wearing a
# different label: it names a row of a review nobody reading the code can open.
# The tag alone is ambiguous with real identifiers (`F5`, `W3C`), so it flags
# only beside a word that makes it a citation — "finding", "review", "proved"
# or "the audit".
#
# Escape hatch: `// cite-ok: <why>` on the flagged line itself, for a comment
# that must quote user-facing text containing one of these words verbatim.
comment_voice_violations=""
while IFS= read -r -d '' rsfile; do
    file_hits=$(awk -v filepath="$rsfile" "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        comment != "" &&
        (comment ~ /(^|[^A-Za-z])[Ww]e([^A-Za-z]|$)/ ||
         comment ~ /(^|[^A-Za-z])this (task|session|round)([^A-Za-z]|$)/ ||
         (comment ~ /(^|[^A-Za-z])Claude([^A-Za-z]|$)/ && comment !~ /Claude Code/) ||
         comment ~ /(^|[^A-Za-z])(Plan|Phase|Task|Step|Wave|Cycle|Session|Round)[[:space:]]+[0-9]/ ||
         comment ~ /(^|[^A-Za-z])Fix round([^A-Za-z]|$)/ ||
         (comment ~ /(^|[^A-Za-z])[BWSF]-?[0-9][0-9]?([^0-9A-Za-z]|$)/ &&
          comment ~ /(finding|review|proved|the audit)/) ||
         comment ~ /§/) &&
        !carries_marker(comment, "cite-ok:") { print filepath ":" NR ":" $0 }
    ' "$rsfile")
    if [[ -n "$file_hits" ]]; then
        comment_voice_violations="${comment_voice_violations}${file_hits}"$'\n'
    fi
done < <(find crates -name '*.rs' -print0 2>/dev/null)
comment_voice_violations=$(echo "$comment_voice_violations" | sed '/^$/d')
if [[ -n "$comment_voice_violations" ]]; then
    log_error "a comment narrates the assistant's own turn instead of documenting the code (\"we\"/\"Claude\"/\"this task|session|round\"/a numbered Plan|Phase|Task|Step|Wave|Cycle|Session|Round marker/\"Fix round\"/a review-finding tag like B1 beside \"finding\"|\"review\"|\"proved\"/\"§\" — reword to passive/imperative, or mark // cite-ok: <why> for a quoted user-facing sentence):"
    echo "$comment_voice_violations" | first_lines 20
else
    log_ok "No session-narrative or self-citation comments"
fi
fi

log_section "Controlled Shell Execution"
# gateway/ allowed for SSH/GPG enrollment signature verification
# output/ allowed for Printer::run (controlled execution layer for progress UI)
# generate/ allowed for tool inspection (--version checks) and system settings scanning
# oci/ allowed for Docker credential helper execution (docker-credential-*)
# daemon/ allowed for sc.exe Windows Service lifecycle management
# util/{git,process,env_session}.rs are the cfgd-core controlled-execution seams
#   catalogued in .claude/rules/module-boundaries.md (git_cmd_*/cosign_cmd,
#   command_output_with_timeout, launchctl/systemctl/setx session refresh).
# The files TEST_ONLY_LIST names are built only for tests (test_helpers.rs among
# them), so a Command there does not ship.
# providers/mod.rs only NAMES the type, in SystemContext::run_silent's signature,
#   and forwards to output/; it constructs and spawns nothing. The exclusion is
#   anchored to that exact parameter line so any other Command use there is caught.
check_pattern warn \
    "std::process::Command confined to packages/, secrets/, system/, reconciler/, platform/, cli/, gateway/, output/, generate/, oci, daemon/, util/{git,process,env_session}.rs" \
    'std::process::Command|Command::new' \
    'packages/|secrets/|system/|reconciler/|platform/|cli/|gateway/|output/|generate/|oci|daemon/|util/git\.rs:|util/process\.rs:|util/env_session\.rs:|providers/mod\.rs:[0-9]+:[[:space:]]+cmd: &mut std::process::Command,$|lib\.rs:|'"$TEST_ONLY_RE"

log_section "Error Type Discipline"
check_pattern error \
    "anyhow confined to CLI boundary (main.rs, cli/, mcp/)" \
    'anyhow::' \
    'main\.rs:|cli/|mcp/|cfgd-operator/src/app\.rs:'

log_section "No Dead Code Allowances"
check_pattern warn \
    "No #[allow(dead_code)] on individual items — delete unused code instead" \
    '#[^!]\[allow\(dead_code\)' \
    ""

if gate_is_in_scope; then
log_section "Module Boundaries (cfgd-core)"
check_core_boundary "providers"   "files:packages:secrets:sources:composition:reconciler:state:daemon"
check_core_boundary "sources"     "files:packages:secrets:reconciler:providers"
check_core_boundary "composition" "files:packages:secrets:reconciler:daemon:providers"
check_core_boundary "modules"     "files:packages:secrets:reconciler:state:daemon:composition:sources"
check_core_boundary "reconciler"  "files:packages:secrets"
fi

log_section "Dead Error Variants"
# For each error enum in errors/ files, extract variant names and check if they're
# ever constructed anywhere. Accounts for:
#   - Direct construction: ::Variant { or ::Variant(
#   - #[from] auto-conversion: variant has (#[from] ...) in definition
dead_variants=""
# A construction site inside the crate's own tests does not make a variant live:
# the point of the gate is that PRODUCTION code reaches the variant, and an error
# only ever built by the test that asserts its Display string is exactly the dead
# variant this looks for. So the scan runs over the same test-stripped view every
# other gate uses, with whole-file test modules skipped outright.
# Concatenated ONCE, not per variant: this file is scanned for every variant of
# every error enum, and re-stripping the tree inside that loop turns one pass
# into (variants × files) of them.
PRODUCTION_CORPUS="$STRIP_CACHE_DIR/production-corpus"
build_production_corpus() {
    local rsfile
    : > "$PRODUCTION_CORPUS"
    while IFS= read -r -d '' rsfile; do
        is_test_file "$rsfile" && continue
        strip_test_blocks_from_file "$rsfile" >> "$PRODUCTION_CORPUS"
    done < <(audit_scan_files)
}
build_production_corpus
production_construction_sites() {
    grep -E "::${1}[[:space:]]*[{(]" "$PRODUCTION_CORPUS" \
        | grep -v '#\[error' | grep -v 'enum ' || true
}
# `-path '*/errors*'` finds the real enum files by convention; a fixture is one
# named file handed in directly with no such path, so CFGD_AUDIT_PATH widens
# the search to every fixture — every gate sharing that override runs against
# whichever fixture the driver is proving right now, this one included. The
# CONTENT filter (every real errors file derives `thiserror::Error`) is what
# keeps that widening from also treating an unrelated fixture as an enum
# definition: a `match` arm written `Ok(output) => …` opens a line the same
# way an indented variant declaration does, and a fixture proving some OTHER
# gate's wording (`good_child_process_wording.txt`) reported `Ok`/`Err` as
# variants nothing constructs until this filter told the two apart.
errors_file_candidates() {
    local -a candidates=()
    local f
    if [[ -n "${CFGD_AUDIT_PATH:-}" ]]; then
        while IFS= read -r -d '' f; do candidates+=("$f"); done \
            < <(find "$CFGD_AUDIT_PATH" -type f -print0 2>/dev/null)
    else
        while IFS= read -r -d '' f; do candidates+=("$f"); done \
            < <(find "${SRC_ROOTS[@]}" -path '*/errors*' -name '*.rs' -print0 2>/dev/null)
    fi
    [[ ${#candidates[@]} -eq 0 ]] && return 0
    grep -lF 'thiserror::Error' -- "${candidates[@]}" 2>/dev/null || true
}
for errors_file in $(errors_file_candidates); do
    # Extraction runs over the test-stripped view, same as every other gate:
    # an enum's own `#[cfg(test)] mod tests` may hold a table pairing a
    # variant NAME with `Some(...)` (a load-bearing-label verdict, not a
    # constructor), and `Some` — uppercase first letter, lowercase rest,
    # followed by `(` — parses as a candidate variant on the raw file.
    errors_stripped=$(strip_test_blocks_from_file "$errors_file")
    # Extract PascalCase variant names (excluding #[from] variants which are
    # auto-constructed). Digits are part of a variant name — `Sha256Mismatch`
    # matched neither regex below, so a digit-bearing variant could never be
    # reported dead however unreachable it became. `Self` opens a struct
    # literal in a constructor body, and `Some`/`Ok`/`Err` open a match arm
    # in a helper the file declares beside its enums; none is a variant name.
    variants=$(grep -oP ':[0-9]+:\s+([A-Z][a-zA-Z0-9]+)\s*[\{(]' <<<"$errors_stripped" \
        | sed -E 's/^[^:]*:[0-9]+://' | sed 's/[[:space:]]*//g; s/[{(]$//' \
        | grep -vxE 'Self|Some|Ok|Err' | sort -u || true)
    # Get list of #[from] variants — #[from] appears on the same line as the variant
    from_variants=$(grep '#\[from\]' <<<"$errors_stripped" \
        | grep -oP '([A-Z][a-zA-Z0-9]+)\s*\(' | sed 's/\s*($//' || true)
    for variant in $variants; do
        # Skip #[from] variants — they're constructed via the ? operator
        # A here-string, not a pipe: `grep -q` exits on its first match, and
        # under `pipefail` the producer it kills with SIGPIPE makes the whole
        # pipeline report failure — a match would read as a miss.
        if grep -qw "$variant" <<<"$from_variants" 2>/dev/null; then
            continue
        fi
        uses=$(production_construction_sites "$variant")
        if [[ -z "$uses" ]]; then
            dead_variants="${dead_variants}  ${errors_file}: ${variant}\n"
        fi
    done
done
if [[ -n "$dead_variants" ]]; then
    log_warn "Error variants never constructed (wire up or delete):"
    printf '%b' "$dead_variants"
else
    log_ok "All error variants are constructed somewhere"
fi

log_section "DRY — Repeated String Literals"
# Whole-file test modules (is_test_file: tests.rs, tests_*.rs, tests/ and the
# TEST_ONLY_LIST files) carry no inline #[cfg(test)] marker, so strip_test_blocks
# cannot strip them. Skip them outright: this gate measures production-code DRY,
# and test fixtures legitimately repeat the same scaffold strings.
# output/ is the deliberate parallel-builder API (Printer/SectionGuard/Doc mirror
# each other per output-module.md) — its repeated #[must_use]/role strings are
# by-design, not copy-paste.
# Attribute strings (#[schemars(with=...)], #[must_use=...], #[error(...)], …)
# are Rust-mandated literals that cannot be replaced by a const, so skip them —
# `strip_attr_lines` drops a wrapped attribute's continuation lines too, not
# just the line that opens it.
# A `"..."` pattern with a length floor baked in cannot find a literal's own
# opening quote: on `f("a", g("b"))` the floor rejects `"a"`, so the scan starts
# again at that literal's CLOSING quote and reports the text BETWEEN two
# literals as one. Pair the quotes first with an unbounded pattern (grep -o
# resumes after each match, so quotes pair 1-2, 3-4, ...) and apply the floor
# afterwards, where it can only reject a whole literal. The pairing is PCRE so
# that an escaped `\"` stays part of its own literal: read as a real closing
# quote it shifts every later pairing on the line by one, which both hides the
# genuine literals and re-opens the cross-literal match. Any `"` that is not a
# string delimiter shifts the pairing the same way, so the alternation
# recognises all four literal shapes the Rust-side twin `blank_string_literals`
# (crates/cfgd-core/src/test_helpers.rs) recognises: a hashed raw string, a bare
# raw string, a plain or byte string carrying escapes, and a char literal.
# Longest-first, so `r#"..."#` is not read as a bare `r"..."`. A char literal is
# matched only to consume its quotes and is dropped before the floor, never
# being the subject of this gate; raw and plain strings stay candidates, a
# repeated raw literal being a repeat like any other.
dupes=$(while IFS= read -r -d '' rsfile; do
    is_test_file "$rsfile" && continue
    case "$rsfile" in
        */output/*) continue ;;
    esac
    strip_test_blocks_from_file "$rsfile" \
        | strip_attr_lines \
        | grep -ohP 'r(#+)".*?"\1|r"[^"]*"|b?"(?:[^"\\]|\\.)*"|\x27(?:[^\x27\\]|\\.)\x27' \
        | grep -v "^'" \
        | awk 'length($0) >= 32' || true
done < <(audit_scan_files) \
    | sort | uniq -c | sort -rn \
    | awk '$1 > 2 {print}' \
    | grep -v -E 'and_then.*unwrap_or|\.status\.conditions\[\?\(@\.type|width=device-width|spec\.[a-z]+\[.{1,5}\]\.[a-z]+ must not be empty|apple\.com/DTDs/PropertyList|Kubernetes CRD|Mode: profile|cannot determine state directory|skipping (env var|alias) with unsafe name|detect_brew_system_method' \
    | first_lines 5 || true)
if [[ -n "$dupes" ]]; then
    log_warn "Repeated string literals (>2 occurrences, >30 chars):"
    echo "$dupes"
else
    log_ok "No obvious string literal duplication"
fi

log_section "DRY — Duplicated Function Definitions"
# Flag a function defined twice: one name with one definition (signature and
# body, `//` comments and one-line `/* */` comments dropped, whitespace
# collapsed) in more than one file. Qualifiers (`const`, `unsafe`, `extern`)
# are not part of the definition. Two functions that share only a name, such
# as `CheckinFacts::collect` and `ComplianceInputs::collect`, are homonyms and
# pass.
# Emits one "<name> <definition> <file>" record per function with a body and
# dedups them, so the count is a count of DISTINCT FILES. A trait's bodiless
# declaration is not a definition, and a trait impl's methods are dropped whole
# (`drop_trait_impl_lines`). Whole-file test modules are skipped (same rationale
# as the literal gate above). output/ is skipped: Printer/SectionGuard/Doc/
# StatusBuilder deliberately mirror one fluent method surface
# (output-module.md), so their identical builder steps are API symmetry.
# `fn new() -> Self { Self::default() }` is the constructor idiom and passes.
#
# ALLOWED_FN_PAIRS excuses one *specific* definition, so the twin left standing
# keeps the budget and a third copy still trips the gate.
ALLOWED_FN_PAIRS=(
    # `RestoreOutcome::is_clean` and `RollbackOutcome::is_clean` answer the
    # backup exit-code question over the same two fields of two outcome types.
    "is_clean crates/cfgd-core/src/backup/rollback.rs"
    # A private serde `skip_serializing_if` predicate with one user, the twin of
    # `state::types`'s; `*n == 0` carries no rule to drift.
    "is_zero crates/cfgd/src/cli/output_types.rs"
    # `SystemContext::arrow` and `LiveTree::arrow` both CALL `Printer::arrow`
    # (the ONE arrow glyph, shared-utils.md) to narrow what a caller outside
    # output/ reaches, in place of the banned `printer()` accessor.
    "arrow crates/cfgd-core/src/reconciler/live_tree.rs"
    # `DeviceCompliance::counts_line` and `ComplianceSummary::counts_line` both
    # CALL `cfgd_schema::compliance_counts_line`, the one spelling of the counts,
    # each over its own type's fields.
    "counts_line crates/cfgd-crd/src/lib.rs"
    # Each rooted configurator declares its own `under_root`, because the walk
    # in `system/tests.rs` reads the rooted population off those impls; kubelet
    # and containerd hold the same two fields (a default config path and the
    # `systemctl` their restart goes through).
    "under_root crates/cfgd/src/system/node/kubelet.rs"
)
# shellcheck disable=SC2016  # an awk program; the $ fields belong to awk
FN_DEFINITIONS_AWK='
# One `<name>\037<definition>\037<file>` record per function with a body. Every
# function open at a line (a nested fn inside its parent) takes that line, and
# closes when brace depth returns to where it opened.
{
    file = $0; sub(/:.*/, "", file)
    line = $0; sub(/^[^:]*:[0-9]+:/, "", line)
    code = code_only(line)
    text = substr(line, 1, length(line) - length(LAST_COMMENT))
    # `code` holds an ABI string as placeholder bytes, so `extern` takes any
    # one token after it where the source spells `extern "C"`.
    if (match(code, /^[[:space:]]*(pub[^ ]*[[:space:]]+)?((const|async|unsafe|extern( [^ ]+)?)[[:space:]]+)*fn [a-z0-9_]+[(<]/)) {
        match(substr(code, 1, RLENGTH), /fn [a-z0-9_]+[(<]$/)
        n = ++open_count
        start[n] = depth; opened[n] = 0; body[n] = ""
        name[n] = substr(code, RSTART + 3, RLENGTH - 4)
        text = substr(text, RSTART)
    }
    gsub(/\/\*([^*]|\*+[^*\/])*\*+\//, "", text)
    gsub(/[[:space:]]+/, " ", text); sub(/^ /, "", text); sub(/ $/, "", text)
    opens = gsub(/{/, "{", code); closes = gsub(/}/, "}", code)
    depth += opens - closes
    for (i = open_count; i >= 1; i--) {
        if (text != "") body[i] = body[i] (body[i] == "" ? "" : " ") text
        if (opens > 0) opened[i] = 1
    }
    while (open_count > 0) {
        i = open_count
        if (!opened[i] && code ~ /;[[:space:]\001]*$/) { open_count--; continue }
        if (!opened[i] || depth > start[i]) break
        printf "%s\037%s\037%s\n", name[i], body[i], file
        open_count--
    }
}
'
allowed_pairs_file="$STRIP_CACHE_DIR/allowed-fn-pairs"
printf '%s\n' "${ALLOWED_FN_PAIRS[@]}" > "$allowed_pairs_file"
fn_dupes=$(while IFS= read -r -d '' rsfile; do
    is_test_file "$rsfile" && continue
    case "$rsfile" in
        */output/*) continue ;;
    esac
    strip_test_blocks_from_file "$rsfile" \
        | drop_trait_impl_lines \
        | awk "$AWK_LIB$FN_DEFINITIONS_AWK"
done < <(audit_scan_files) \
    | sort -u \
    | awk -F'\037' -v allowed="$allowed_pairs_file" '
        BEGIN { while ((getline pair < allowed) > 0) excused[pair] = 1 }
        ($1 " " $3) in excused { next }
        $2 == "fn new() -> Self { Self::default() }" { next }
        { files[$1 "\037" $2]++ }
        END {
            for (key in files) {
                if (files[key] < 2) continue
                split(key, part, "\037")
                printf "%7d %s: %s\n", files[key], part[1], substr(part[2], 1, 100)
            }
        }' \
    | sort -k2 || true)
rm -f "$allowed_pairs_file"
if [[ -n "$fn_dupes" ]]; then
    log_warn "Functions defined identically in multiple files (duplicated logic):"
    echo "$fn_dupes" | first_lines 10
else
    log_ok "No function defined identically in more than one file"
fi

if gate_is_in_scope; then
log_section "Naming Convention — No kebab-case in serde or user-visible strings"
# Detect any remaining kebab-case serde attributes (should all be camelCase now)
serde_kebab=$(grep -rn 'rename_all = "kebab-case"\|rename_all = "lowercase"' "${SRC_ROOTS[@]}" --include='*.rs' 2>/dev/null | grep -v 'output/' || true)
if [[ -n "$serde_kebab" ]]; then
    log_error "Found kebab-case/lowercase serde attributes (should be camelCase or removed):"
    echo "$serde_kebab"
else
    log_ok "No kebab-case/lowercase serde attributes"
fi

# Detect explicit serde rename attributes that use kebab-case (should be camelCase)
bad_renames=$(grep -rn '#\[serde(rename = "' "${SRC_ROOTS[@]}" --include='*.rs' 2>/dev/null \
    | grep -E 'rename = "[a-z]+-[a-z]+"' \
    || true)
if [[ -n "$bad_renames" ]]; then
    log_error "Found kebab-case explicit serde rename attributes (should be camelCase):"
    echo "$bad_renames" | first_lines 10
else
    log_ok "No kebab-case explicit serde rename attributes"
fi

# Detect kebab-case config field names in user-visible strings. Comments, CLI flags and
# file paths are exempt.
# Dynamically generate field name patterns from config struct definitions across config/*.rs.
# This auto-updates as new fields are added — no manual list to maintain.
config_fields=$(grep -rE '^\s+pub [a-z_]+:' crates/cfgd-core/src/config/ --include='*.rs' \
    | sed 's/.*pub \([a-z_]*\):.*/\1/' \
    | grep '_' \
    | sed 's/_/-/g' \
    | sort -u \
    | sed 's/^/"/' | sed 's/$/"/' \
    | paste -sd '|' - \
    || true)
if [[ -n "$config_fields" ]]; then
    kebab_fields=$(grep -rn "$config_fields" "${SRC_ROOTS[@]}" --include='*.rs' 2>/dev/null \
        | grep -v '#\[arg(long' \
        | grep -v '#\[serde(' \
        | grep -v '\.txt\|\.key\|keygen\|\.json' \
        || true)
    if [[ -n "$kebab_fields" ]]; then
        log_error "Found kebab-case config field names in string literals (should be camelCase):"
        echo "$kebab_fields" | first_lines 10
    else
        log_ok "No kebab-case config field names in string literals"
    fi
else
    log_warn "Could not extract config field names from config/*.rs — skipping kebab-case field check"
fi

log_section "Config Parsing Boundary"
# CLAUDE.md rule #5: all config parsing must live in config/.
# Check cfgd-core for serde_yaml::from_* calls outside config/, generate/, and lib.rs.
# generate/ and schema/ legitimately validate YAML documents (not loading
# application config) so both are excluded — they are two halves of one
# validation pipeline (schema/ parses raw YAML to extract apiVersion/spec for the
# KIND_REGISTRY validators; generate/validate.rs delegates straight into schema/).
# lockfile.rs (modules/ and sources/) parses lock artifacts (resolved commit SHAs),
# not application config, so every lockfile loader is excluded.
# Inline #[cfg(test)] blocks are stripped; whole-file test modules
# (is_test_file) carry no inline marker, so skip them outright —
# tests deserialize fixtures freely.
config_parse_violations=""
while IFS= read -r -d '' rsfile; do
    is_test_file "$rsfile" && continue
    case "$rsfile" in
        */config/*|*/generate/*|*/lockfile.rs|*/schema/*|*/lib.rs) continue ;;
    esac
    # Deserializing into an untyped serde_yaml::Value is document inspection
    # (e.g. SOPS-marker detection), not config-struct parsing — exempt it.
    violations=$(strip_test_blocks_from_file "$rsfile" \
        | grep -E 'serde_yaml::from_(str|reader|value)' \
        | grep -v 'serde_yaml::Value' \
        || true)
    if [[ -n "$violations" ]]; then
        config_parse_violations="${config_parse_violations}${violations}"$'\n'
    fi
done < <(find crates/cfgd-core/src -name '*.rs' -print0 2>/dev/null)
if [[ -n "$config_parse_violations" ]]; then
    log_warn "serde_yaml::from_* found in cfgd-core outside config/, generate/, schema/, or lockfile.rs (CLAUDE.md rule #5):"
    printf "%s" "$config_parse_violations" | first_lines 10
else
    log_ok "Config parsing confined to config/, generate/, schema/, and lockfile.rs in cfgd-core"
fi

log_section "Effective-state routing (module↔profile coherence)"
# Read-back commands (diff/status/live-drift/verify/compliance) must derive
# desired state from cfgd_core::effective::* — the single source that merges
# module resources into the profile's desired state. A read path that reads
# profile-only views instead silently drops every module-contributed resource,
# making module packages/system-settings/files invisible to that command. Bans:
#   desired_packages_for( / desired_packages_for_spec(  → effective_desired_packages
#   .merged.system / profile.system  (direct field reads) → effective_system_map
#   .files.managed                                        → effective_files
#   file.strategy / .strategy.unwrap_or(  (raw, unresolved) → effective_file_strategies
# The strategy ban is the same rule one field down: a read path that takes an
# entry's `Option<FileStrategy>` raw, or applies the profile-wide default itself,
# is deciding on its own what a strategy-less entry means — and three of them
# decided differently, so `cfgd diff` and the apply-time conflict sweep
# disagreed about whether a `Patch` target was even a conflict.
# Passing &resolved.merged or profile as an ARGUMENT to effective_* is fine and
# does not match (the bans target the .system FIELD read, not .merged itself).
# crates/cfgd-core/src/effective.rs is intentionally exempt — it IS the source
# of truth and is simply not in the scanned list below.
# crates/cfgd/src/files/plan.rs is likewise off the list BY DESIGN, not by
# accident: CfgdFileManager owns profile-file enumeration (its
# `sorted_managed_specs` / `file_drift_results` have always read
# `.files.managed`) and is the sanctioned single reader the render paths
# route through. Module files never pass through it — every read path
# enumerates them from its own resolved modules — so that routing drops
# nothing module-contributed.
# The list is every command whose composition mode is `Report` in
# output-module.md's table — the read paths — plus the two core engines they
# share. It is enumerated rather than derived because "is this a read path?" is
# a question about what the command MEANS, not about what it imports; the
# maintenance rule is that a new `Report`-mode command joins this list in the
# commit that adds it. `checkin.rs` was the gap that proves it matters: it
# scanned drift against `resolved.merged.system`, so every system setting a
# module contributed was invisible to the gateway and to the config hash.
effective_read_paths=(
    crates/cfgd/src/cli/diff.rs
    crates/cfgd/src/cli/status.rs
    crates/cfgd/src/cli/live_drift.rs
    crates/cfgd/src/cli/checkin.rs
    crates/cfgd/src/cli/compliance.rs
    crates/cfgd/src/cli/decide.rs
    crates/cfgd/src/cli/verify.rs
    crates/cfgd/src/cli/backup.rs
    crates/cfgd-core/src/reconciler/verify.rs
    crates/cfgd-core/src/compliance/mod.rs
)
require_files "effective-state routing scan" "${effective_read_paths[@]}" || true
effective_pattern='desired_packages_for\(|desired_packages_for_spec\(|\.merged\.system|profile\.system|\.files\.managed|\bfile\.strategy\b|\.strategy\.unwrap_or\('
effective_violations=""
for rsfile in "${effective_read_paths[@]}"; do
    [[ -f "$rsfile" ]] || continue
    file_results=$(strip_test_blocks_from_file "$rsfile" | grep -E "$effective_pattern" || true)
    if [[ -n "$file_results" ]]; then
        effective_violations="${effective_violations}${file_results}"$'\n'
    fi
done
effective_violations=$(echo "$effective_violations" | sed '/^$/d')
if [[ -n "$effective_violations" ]]; then
    log_error "Read path reads profile-only desired state (use cfgd_core::effective::* so module resources stay visible):"
    echo "$effective_violations" | first_lines 20
else
    log_ok "Read paths route desired state through cfgd_core::effective::*"
fi
fi

log_section "DRY — Timestamp/Hash/Command Wrappers"
# Detect local wrappers around shared lib.rs functions.
check_pattern warn \
    "No local timestamp wrappers (use cfgd_core::utc_now_iso8601 directly)" \
    'fn (chrono_now|local_now|get_now|timestamp_now|now_utc)\(' \
    ""

# --- output banned patterns -------------------------------------------------
# Block the indent-hack and old-API patterns the output module forbids.
#
# CFGD_AUDIT_PATH: replace `crates/`, do NOT append. The audit-tests driver
# sets this per-fixture so each fixture is scanned in isolation; appending
# would mix in 1000+ hits from crates/ and make every good_*.txt fixture
# spuriously fail.

# 1. Banned old-API method calls outside the output module(s).
banned_methods='printer\.(success|warning|info|error|header|subheader|key_value|newline|plan_phase|stdout_line)\('
if violations=$(rg --type-add 'rust:*.txt' --type rust -n "$banned_methods" \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/output/**' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' 2>/dev/null) && [ -n "$violations" ]; then
  log_error "BANNED OLD-API CALLS (Printer methods removed in output):"
  echo "$violations"
fi

# 2. Indent hack in printer args. Catches:
#      printer.X("  …               (two-or-more leading spaces)
#      printer.X("<TAB>…            (literal tab byte in source)
#      printer.X("\t…               (backslash-t escape)
#      printer.X(&format!("  …
#      printer.X(format!("  …
#      printer.X(&"  …".to_string())
#    Pattern "(  |\t|\\t) catches the three canonical hack shapes; a lone
#    single leading space is normal prose and is NOT a hack.
if hack=$(rg --type-add 'rust:*.txt' --type rust -n 'printer\.\w+\(\s*&?(format!\()?"(  |\t|\\t)' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/output/**' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' 2>/dev/null) && [ -n "$hack" ]; then
  log_error "INDENT HACK (>=2 spaces, tab byte, or \\t escape leading printer arg):"
  echo "$hack"
fi

# 3. KV key-indent hack — same shapes.
if kv_hack=$(rg --type-add 'rust:*.txt' --type rust -n '\.kv\(\s*&?(format!\()?"(  |\t|\\t)' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/output/**' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' 2>/dev/null) && [ -n "$kv_hack" ]; then
  log_error "KV KEY INDENT HACK (>=2 spaces, tab byte, or \\t escape leading kv key):"
  echo "$kv_hack"
fi

# 4. Direct console::* / indicatif::*::new outside the output module(s).
#    Hard Rule #1 extended to the new types.
if direct=$(rg --type-add 'rust:*.txt' --type rust -n '(console::|indicatif::(ProgressBar|MultiProgress)::new)' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/output/**' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' 2>/dev/null) && [ -n "$direct" ]; then
  log_error "DIRECT TERMINAL TYPES (console::* / indicatif::*::new) outside output module:"
  echo "$direct"
fi

# 4b. Unconditional version pricing outside the two surfaces that render a
#     version per DECLARED package (cfgd doctor, cfgd module show). Every
#     PLANNING path routes through Reconciler::fill_planned_versions, the
#     survivor-gated form — an unconditional fill there re-prices packages the
#     plan elides, one subprocess per declared package per invocation (the
#     converged-plan multi-second wait). See shared-utils.md's pricing entry.
if unfenced=$(rg --type-add 'rust:*.txt' --type rust -n 'fill_available_versions\(' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/modules/resolve.rs' \
      --glob '!crates/cfgd/src/cli/doctor.rs' \
      --glob '!crates/cfgd/src/cli/module/list_show.rs' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' 2>/dev/null) && [ -n "$unfenced" ]; then
  log_error "UNCONDITIONAL VERSION PRICING (fill_available_versions is for doctor/module-show only — planning paths take Reconciler::fill_planned_versions):"
  echo "$unfenced"
fi

if gate_is_in_scope; then
# 5. Structured-output coverage table — every cmd_* function in cli/ must
#    appear in .claude/rules/structured-output-coverage.md's table.
#    Only match file-scope definitions (no leading whitespace) to avoid
#    matching test helper functions inside #[cfg(test)] blocks.
# LC_ALL=C: comm requires both inputs in the same collation as the sort that
# produced them; locale-aware sort/comm skew can falsely flag interleaved
# `_`-bearing rows as unsorted, so pin byte collation across both sorts and comm.
cmds_in_code=$(rg --type rust --color never -n \
      '^(pub(\(crate\)|(\(super\)))? fn |fn )cmd_' \
      crates/cfgd/src/cli/ --glob '!**/tests.rs' --glob '!**/tests/**' \
      2>/dev/null \
      | sed -E 's/.*fn cmd_([a-z0-9_]+).*/\1/' | LC_ALL=C sort -u)
rule_file=".claude/rules/structured-output-coverage.md"
if [ -f "$rule_file" ]; then
    # The whole file is the table; row cells are lowercase, the header cell is not.
    # `|| true` keeps an empty match from tripping pipefail into aborting the run —
    # an empty table must be reported as total coverage loss, not swallowed.
    cmds_in_table=$(grep -E '^\| [a-z]' "$rule_file" \
        | awk -F'|' '{print $2}' | tr -d ' ' | LC_ALL=C sort -u) || cmds_in_table=""
    missing_cmds=$(LC_ALL=C comm -23 <(echo "$cmds_in_code") <(echo "$cmds_in_table" | tr ' ' '_'))
    if [ -n "$missing_cmds" ]; then
        log_error "Commands missing from structured-output coverage table in $rule_file:"
        echo "$missing_cmds"
    fi
    # The other direction: a row for a command that no longer exists. The table
    # is read as the inventory of what cfgd exposes, so a stale row describes a
    # payload no consumer can ever receive — and it hides the rename that left
    # it behind, since the new name trips the check above while the old one sits
    # there looking answered.
    stale=$(LC_ALL=C comm -13 <(echo "$cmds_in_code") <(echo "$cmds_in_table" | tr ' ' '_'))
    # A dispatched renderer is a command whose body lives under another
    # command's name: `alias show` is dispatched into `config_get_as`, the body
    # `cmd_config_get` hands every read to, so no `cmd_alias_show` is ever
    # declared and its row would read as stale.
    # The pairs are the ones `DISPATCHED_RENDERERS` (crates/cfgd/src/cli/tests.rs)
    # holds. `every_dispatched_renderer_has_a_coverage_row` reads the assignment
    # below and asserts the two sets are equal, so a pair added to one list and
    # not the other fails that test.
    dispatched_renderers="alias_show:cmd_config_get"
    for pair in $dispatched_renderers; do
        row="${pair%%:*}"
        renderer="${pair##*:}"
        if [[ $'\n'$cmds_in_code$'\n' == *$'\n'"${renderer#cmd_}"$'\n'* ]]; then
            stale=$(grep -vx "$row" <<<"$stale" || true)
        fi
    done
    stale=$(printf '%s' "$stale" | sed '/^$/d')
    if [ -n "$stale" ]; then
        log_error "Rows in $rule_file naming a cmd_* that no longer exists in crates/cfgd/src/cli/:"
        echo "$stale"
    fi
    # A `no` row is the table's promise that this command emits no structured
    # payload, and a consumer decides from it whether `-o json` is worth
    # parsing at all. The rationale column cannot be checked, but the claim
    # can: a body reaching `.with_data(` contradicts its own row. The span is
    # the same one `every_show_and_list_verb_renders_only_its_fact_classes`
    # reads — the function's own body plus every `build_*` helper it calls in
    # the same file, each cut at the first `}` in column 1, which is where
    # rustfmt closes a file-scope function.
    # Every reader here drains its producer: a `grep -q` or a `head -1` closes
    # the pipe on its first match, and the SIGPIPE that follows fails the whole
    # pipeline under `set -o pipefail` — which reads as "no payload found" and
    # passes the rows with the most to say.
    # The reach is TRANSITIVE, the same way `fact_class_reaches`
    # (crates/cfgd/src/cli/tests.rs) queues every helper it discovers: a
    # payload built two helpers down from the `cmd_*` body is still that
    # command's payload, and following one level only would pass the row.
    # Bounded at five rounds so a helper pair calling each other cannot spin.
    _payload_span() {
        local span_file="$1" span_line="$2" span_body frontier visited
        local helper helper_line helper_body found
        span_body=$(awk -v start="$span_line" \
            'NR < start { next } NR > start && /^}/ { exit } { print }' "$span_file")
        printf '%s\n' "$span_body"
        frontier="$span_body"
        visited=""
        for _ in 1 2 3 4 5; do
            found=""
            for helper in $(grep -oE '\bbuild_[a-z0-9_]+' <<<"$frontier" | LC_ALL=C sort -u || true); do
                if [[ $'\n'$visited$'\n' == *$'\n'"$helper"$'\n'* ]]; then
                    continue
                fi
                visited="$visited"$'\n'"$helper"
                helper_line=$(grep -nE "^(pub(\(crate\)|\(super\))? fn |fn )${helper}\b" \
                                "$span_file" | awk -F: 'NR == 1 { print $1 }') || helper_line=""
                [ -n "$helper_line" ] || continue
                helper_body=$(awk -v start="$helper_line" \
                    'NR < start { next } NR > start && /^}/ { exit } { print }' "$span_file")
                printf '%s\n' "$helper_body"
                found="$found"$'\n'"$helper_body"
            done
            [ -n "$found" ] || break
            frontier="$found"
        done
    }
    no_rows=$(grep -E '^\| [a-z][a-z0-9_]*[ ]*\|[ ]*no[ ]*\|' "$rule_file" \
        | awk -F'|' '{print $2}' | tr -d ' ') || no_rows=""
    for cmd in $no_rows; do
        while IFS=: read -r cmd_file cmd_line; do
            [ -n "$cmd_file" ] || continue
            cmd_span=$(_payload_span "$cmd_file" "$cmd_line")
            if [[ $cmd_span == *".with_data("* ]]; then
                log_error "$rule_file records $cmd as carrying no payload, but cmd_$cmd reaches .with_data( ($cmd_file:$cmd_line) — flip the row to yes and say who reads the payload"
            fi
        done < <(rg --type rust --color never -n \
                    "^(pub(\(crate\)|\(super\))? fn |fn )cmd_${cmd}\\b" \
                    crates/cfgd/src/cli/ --glob '!**/tests.rs' --glob '!**/tests/**' \
                    2>/dev/null | awk -F: '{print $1":"$2}')
    done
else
    log_error "Structured-output coverage table missing: $rule_file"
fi
fi
# --- end output audit block -------------------------------------------------

# --- Path-handling consolidation gates ---
# Lock in the migrations from `.claude/specs/2026-05-26-path-handling-consolidation.md`.
# Each gate forbids a pattern the corresponding wave migrated away from.

log_section "Path-handling consolidation (cross-OS portability)"

# Wave 2: no inline `format!("file://...")` outside cfgd_core::to_file_url itself
# and the files built only for tests (its test_helpers::file_url alias lives
# there). Anything else must go through
# `cfgd_core::to_file_url(...)`.
if w2=$(rg --type rust -n 'format!\("file://' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/util/paths.rs' \
      "${TEST_ONLY_GLOBS[@]}" \
      2>/dev/null) && [ -n "$w2" ]; then
  log_error "Wave 2 violation: inline file:// formatter (use cfgd_core::to_file_url):"
  echo "$w2"
fi

# Wave 5 (production): no ad-hoc `replace('\\', "/")` outside paths.rs in
# production code. Tests are excluded because some snapshot-mask helpers
# legitimately fold the `sha256-` separator etc.; the gate would over-fire on
# them. Production paths must use `cfgd_core::to_posix_string` / `posixify_text`
# instead.
if w5=$(rg --type rust -n "replace\('\\\\\\\\', \"/\"\)" \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/util/paths.rs' \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' \
      2>/dev/null) && [ -n "$w5" ]; then
  log_error "Wave 5 violation: inline backslash fold in production (use cfgd_core::to_posix_string / posixify_text):"
  echo "$w5"
fi

# Wave 3 (tests): no ad-hoc CRLF strips. Use cfgd_core::normalize_line_endings
# or normalize_for_snapshot. Exclude paths.rs itself (where the helper lives)
# and the output module (whose renderer has its own buffered handling).
if w3=$(rg --type rust -n 'replace\("\\\\r\\\\n", "\\\\n"\)' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!crates/cfgd-core/src/util/paths.rs' \
      --glob '!crates/cfgd-core/src/output/**' \
      2>/dev/null) && [ -n "$w3" ]; then
  log_error "Wave 3 violation: ad-hoc CRLF strip (use cfgd_core::normalize_line_endings or normalize_for_snapshot):"
  echo "$w3"
fi

# Wave 1: `.display()` / `.to_string_lossy()` flowing into a serialization
# boundary (serde_json::json!, rusqlite, yaml emitter, axum response) on the
# same line. Coarse heuristic — same-line co-occurrence — excludes tests.
if w1=$(rg --type rust -n '(serde_json::json!|rusqlite::|conn\.execute|to_yaml|axum::)' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' \
      "${TEST_ONLY_GLOBS[@]}" \
      2>/dev/null \
      | grep -E '\.display\(\)|\.to_string_lossy\(\)') && [ -n "$w1" ]; then
  log_error "Wave 1 violation: path-to-string at serialization boundary (use cfgd_core::to_posix_string):"
  echo "$w1"
fi

# Wave 4: `.display()` on the same line as a user-facing surface (printer
# methods, tracing::{info,warn,error}!, anyhow!/bail!). Those should route
# through cfgd_core::PathDisplayExt::posix() / .display_posix() so Windows
# folds `\` → `/`. tracing::debug!/trace! is intentionally excluded — debug
# tooling should see paths in OS-native form. Tests + paths.rs (trait
# definition) are excluded.
if w4=$(rg --type rust -n '(tracing::(info|warn|error)!|anyhow!|bail!|printer\.(status|kv|data_line|note|hint|heading|section|run|progress_bar|spinner))' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' \
      "${TEST_ONLY_GLOBS[@]}" \
      --glob '!crates/cfgd-core/src/util/paths.rs' \
      2>/dev/null \
      | grep -E '\.display\(\)') && [ -n "$w4" ]; then
  log_error "Wave 4 violation: path .display() on user-facing surface (use cfgd_core::PathDisplayExt::posix() / .display_posix()):"
  echo "$w4"
fi

if gate_is_in_scope; then
log_section "Test-home-safe blocking dispatch (workspace)"
# Raw `tokio::task::spawn_blocking` drops the test-home
# thread-local on the worker thread, so any closure that resolves `~`/$HOME
# (default_state_dir, default_config_dir, …) silently touches the real
# filesystem under tests. Every call site, production and test alike, uses
# `crate::spawn_blocking_with_test_home` instead: a test that installs a
# test-home guard and then dispatches through the raw call hands its tick a
# worker that reads the real $HOME, which a serialized sibling may have unset
# at that moment, so the tick returns early and the test fails only under a
# full-workspace threaded run. Escape hatch (mirrors the native-ok convention):
# when the closure provably resolves no home paths, annotate the call line or
# the line directly above it with
#   // spawn-blocking-ok: <why the closure resolves no home paths>
# util/paths.rs (the wrapper's own home) is excluded.
# Marker handling is the shared one (see AWK_LIB): in a comment, with a reason,
# and inherited only from a comment line directly above — never from a previous
# call that happened to carry its own marker.
raw_spawns=$(while IFS= read -r -d '' rsfile; do
    case "$rsfile" in
        */util/paths.rs) continue ;;
    esac
    awk -v filepath="$rsfile" '{ print filepath ":" NR ":" $0 }' "$rsfile" | awk "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        code ~ /tokio::task::spawn_blocking/ &&
        !is_comment_line($0) &&
        !marker_applies(comment, prev, prev_comment, "spawn-blocking-ok:") { print }
        { prev = $0; prev_comment = comment }
    '
done < <(find crates/*/src crates/*/tests -name '*.rs' -print0 2>/dev/null))
if [[ -n "$raw_spawns" ]]; then
    log_error "Raw tokio::task::spawn_blocking (use cfgd_core::spawn_blocking_with_test_home, or annotate // spawn-blocking-ok: <why>):"
    echo "$raw_spawns" | first_lines 10
else
    log_ok "No raw spawn_blocking in workspace code, tests included"
fi

log_section "Sleep-as-synchronization in test code (sleep-ok:)"
# `thread::sleep`/`tokio::time::sleep` used as a guess at how long some other
# thread needs is the flaky-timing-assertion shape (a 408.9ms-vs-400ms
# concurrency failure under a loaded suite). Reach for the observables
# catalogued in shared-utils.md instead: ConcurrencyWitness, a channel/oneshot
# handshake, await_queued_path_writer, await_blocking_source_acquire, or a
# bounded deadline-poll on the thing that actually changed. Escape hatch for
# a genuinely real-time subject (a token-bucket refill, a deliberate timeout
# exercise): the call line or the line directly above it, single-line —
#   // sleep-ok: <why no observable exists>
# Anchored to TEST CODE ONLY via extract_test_blocks_from_file — a sleep in
# production is a different concern (and none exist outside a controlled
# retry/backoff loop already reviewed elsewhere).
sleep_violations=$(while IFS= read -r -d '' rsfile; do
    extract_test_blocks_from_file "$rsfile" | awk "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        code ~ /thread::sleep\(|tokio::time::sleep\(/ &&
        !is_comment_line($0) &&
        !marker_applies(comment, prev, prev_comment, "sleep-ok:") { print }
        { prev = $0; prev_comment = comment }
    '
done < <(find crates/*/src -name '*.rs' -print0 2>/dev/null) | sed '/^$/d')
if [[ -n "$sleep_violations" ]]; then
    log_error "thread::sleep/tokio::time::sleep in test code (flaky timing sync — use the observables catalogued in shared-utils.md: ConcurrencyWitness, a channel/oneshot handshake, await_queued_path_writer, await_blocking_source_acquire, a bounded deadline-poll — or annotate // sleep-ok: <why no observable exists>):"
    echo "$sleep_violations" | first_lines 20
else
    log_ok "No unguarded sleep-as-synchronization in test code"
fi

log_section "Raw Printer capture-buffer reads in test code (raw-capture-ok:)"
# A test's Printer::for_test* capture buffer (conventionally named `buf`) is
# an Arc<Mutex<String>> the printer writes into; reading it any way OTHER than
# cfgd_core::test_helpers::captured_text(&buf) bypasses its ANSI-stripping and
# poison-recovery, which is exactly the raw-lock idiom this gate rejects:
# `<recv>.lock().unwrap()` / `.expect("...")` / `.unwrap_or_else(...)`, where
# <recv>'s own name contains "buf" (the codebase-wide convention for a
# Printer capture handle — see shared-utils.md's Test guards section).
# `.clear()` is a WRITE (resetting the buffer for reuse), not a read, and is
# not gated. Escape hatch, single-line, on the call line or directly above:
#   // raw-capture-ok: <asserting ON the escapes>
# — for a test whose subject IS the raw ANSI bytes (captured_text would strip
# the very thing being asserted on), or a buffer that is provably not a
# Printer text capture (e.g. an Arc<Mutex<Vec<u8>>> tracing-log sink, which
# captured_text does not even type-check against).
# cfgd-core's test_helpers.rs is excluded: it is captured_text's own implementation, the
# one legitimate raw read the helper itself performs.
raw_capture_violations=$(while IFS= read -r -d '' rsfile; do
    case "$rsfile" in
        */cfgd-core/src/test_helpers.rs) continue ;;
    esac
    extract_test_blocks_from_file "$rsfile" | awk "$AWK_LIB"'
        { code = code_only($0); comment = LAST_COMMENT }
        code ~ /([A-Za-z_][A-Za-z0-9_.]*)?[Bb]uf[A-Za-z0-9_]*\.lock\(\)\.(unwrap\(\)|unwrap_or_else\(|expect\()/ &&
        code !~ /\.clear\(\)/ &&
        !is_comment_line($0) &&
        !marker_applies(comment, prev, prev_comment, "raw-capture-ok:") { print }
        { prev = $0; prev_comment = comment }
    '
done < <(find crates/*/src -name '*.rs' -print0 2>/dev/null) | sed '/^$/d')
if [[ -n "$raw_capture_violations" ]]; then
    log_error "Raw Printer capture-buffer read in test code (use cfgd_core::test_helpers::captured_text(&buf), or annotate // raw-capture-ok: <why>):"
    echo "$raw_capture_violations" | first_lines 20
else
    log_ok "No raw Printer capture-buffer reads in test code"
fi

cli_mod="crates/cfgd/src/cli/mod.rs"
cli_ref="docs/cli-reference.md"

# ONE walk of `pub enum Command { … }`, consumed by both gates below.
#
# Emits one TAB-separated record per top-level variant:
#     <line>\t<Variant>\t<command-name>\t<long_about state>
# where the state is one of `ok` / `missing` / `not-inline` / `no-examples`,
# preceded by a `count\t<n>` record and, on failure, `__ENUM_NOT_FOUND__`.
#
# Derivation: walk the enum body by brace depth; at depth 1 accumulate the
# pending `#[command(...)]` attribute (multi-line, tracked by paren balance)
# and attach it to the next depth-1 `Pascal` line. The command NAME is that
# attribute's `name = "..."` when present (MachineConfig → machineconfig,
# McpServer → mcp-server) and the lowercased variant otherwise. The `name` key
# is matched with a leading-boundary anchor so `value_name = "WHEN"` — a key
# every flag-carrying variant may set — cannot be mistaken for it.
#
# Only the top-level enum is scanned; nested subcommand enums are out of scope.
# Assumes rustfmt's default 4-space variant indent — the count cross-check
# below is the tripwire if that ever drifts.
cli_command_records() {
    awk '
        !in_enum && /^pub enum Command[[:space:]]*\{/ { in_enum = 1; entered = 1; depth = 1; next }
        !in_enum { next }
        { line = $0; opens = gsub(/{/, "{", line); closes = gsub(/}/, "}", line) }

        depth == 1 && !collecting && /^[[:space:]]*#\[command\(/ {
            collecting = 1; attr = ""; paren = 0; pending = ""
        }
        collecting {
            attr = attr "\n" $0
            if (match($0, /(^|[^_[:alnum:]])name[[:space:]]*=[[:space:]]*"[^"]+"/)) {
                nm = substr($0, RSTART, RLENGTH)
                sub(/^.*[^_[:alnum:]]?name[[:space:]]*=[[:space:]]*"/, "", nm)
                sub(/"$/, "", nm)
                pending = nm
            }
            paren += gsub(/\(/, "(")
            paren -= gsub(/\)/, ")")
            if (paren <= 0) { collecting = 0 }
            depth += opens - closes
            next
        }

        depth == 1 && /^[[:space:]]{4}[A-Z][A-Za-z0-9]*([[:space:]]*[({,]|[[:space:]]*$)/ {
            variant = $0
            sub(/^[[:space:]]+/, "", variant)
            sub(/[[:space:]]*[({,].*$/, "", variant)
            sub(/[[:space:]]+$/, "", variant)

            # Isolate the long_about VALUE so `Examples:` is tested against IT
            # alone; some other key (`about = "… Examples: …"`) would pass by accident.
            la = attr
            has_la = (attr ~ /long_about[[:space:]]*=/)
            sub(/.*long_about[[:space:]]*=[[:space:]]*/, "", la)
            state = !has_la ? "missing" : (la !~ /^"/ ? "not-inline" : (la !~ /Examples:/ ? "no-examples" : "ok"))

            printf "%d\t%s\t%s\t%s\n", NR, variant, (pending != "" ? pending : tolower(variant)), state
            seen++
            attr = ""; pending = ""
            depth += opens - closes
            if (depth <= 0) { in_enum = 0 }
            next
        }

        { depth += opens - closes; if (in_enum && depth <= 0) in_enum = 0 }
        END {
            if (!entered) { print "__ENUM_NOT_FOUND__"; exit }
            printf "count\t%d\n", seen + 0
        }
    ' "$cli_mod"
}

# Ground-truth variant count that CANNOT be truncated the way the walk above
# can. rustfmt closes a top-level item with a bare `}` at column 0, so the enum
# body is a line RANGE, and counting variants inside it never consults a brace:
# an unbalanced `{` or `}` inside a doc comment or a `long_about` literal ends
# the depth walk early, and a walker that stops after one variant reports every
# name it saw as documented — a green, vacuous pass. The earlier cross-check
# derived its "independent" count from the same depth walk, so it agreed with
# the walker exactly when the walker was wrong.
#
# Attribute bodies are skipped by bracket balance (`#[` … `]`), which is a
# different delimiter from the one at risk, so a brace inside an attribute's
# string cannot reach this count either.
cli_ground_truth_variant_count() {
    awk '
        !in_enum && /^pub enum Command[[:space:]]*\{/ { in_enum = 1; entered = 1; next }
        !in_enum { next }
        /^\}/ { in_enum = 0; next }
        !in_attr && /^[[:space:]]*#\[/ { in_attr = 1; bracket = 0 }
        in_attr {
            bracket += gsub(/\[/, "[")
            bracket -= gsub(/\]/, "]")
            if (bracket <= 0) { in_attr = 0 }
            next
        }
        /^[[:space:]]*\/\// { next }
        /^[[:space:]]{4}[A-Z][A-Za-z0-9]*([[:space:]]*[({,]|[[:space:]]*$)/ { n++ }
        END { if (!entered) print "__ENUM_NOT_FOUND__"; else print n + 0 }
    ' "$cli_mod"
}

log_section "CLI long_about/Examples coverage (every top-level Command variant)"
# CLAUDE.md convention: "Every top-level Command variant carries long_about
# with an Examples: block." This gate enforces it as a regression guard so the
# `cfgd skill` / `cfgd <kind> validate` surfaces (and every future variant)
# can't ship without a worked example in `--help`.
#
# Each mis-shape gets a DISTINCT, accurate message:
#   - no `#[command(...)]` / no `long_about=`     → "missing long_about"
#   - value is not an inline `"..."`              → "must be an inline string
#     literal …" (include_str!/const are rejected so the Examples: block stays
#     greppable — the whole point of this gate; do not relax this).
#   - inline value lacks `Examples:`              → "long_about lacks …"
#
# Never a silent pass: a missing enum, and any disagreement with the
# brace-independent ground-truth count, are both hard errors.
if [[ -f "$cli_mod" ]]; then
    cli_records=$(cli_command_records)
    cli_ground_truth=$(cli_ground_truth_variant_count)
    cli_walked=$(awk -F'\t' '$1 == "count" { print $2 }' <<<"$cli_records")
    if grep -q '__ENUM_NOT_FOUND__' <<<"$cli_records$cli_ground_truth"; then
        log_error "CLI gates could not locate 'pub enum Command {' in $cli_mod (renamed or brace reflowed?); gates did not run"
        cli_records=""
    elif [[ "$cli_walked" != "$cli_ground_truth" ]]; then
        log_error "Command-variant count mismatch (walker:$cli_walked ground-truth:$cli_ground_truth) in $cli_mod — a brace inside a doc comment or long_about literal can truncate the walk, hiding variants from both CLI gates"
        cli_records=""
    elif [[ "${cli_ground_truth:-0}" -eq 0 ]]; then
        log_error "Extracted zero variants from 'pub enum Command' in $cli_mod (CLI gates could not run)"
        cli_records=""
    fi

    if [[ -n "$cli_records" ]]; then
        long_about_gaps=$(awk -F'\t' -v f="$cli_mod" '
            $1 == "count" { next }
            $4 == "missing"     { printf "  %s:%s: %s — missing long_about\n", f, $1, $2 }
            $4 == "not-inline"  { printf "  %s:%s: %s — long_about must be an inline string literal containing an Examples: block (found include_str!/const)\n", f, $1, $2 }
            $4 == "no-examples" { printf "  %s:%s: %s — long_about lacks an \"Examples:\" block\n", f, $1, $2 }
        ' <<<"$cli_records")
        if [[ -n "$long_about_gaps" ]]; then
            log_error "Top-level Command variants missing long_about/Examples: (CLAUDE.md CLI convention):"
            printf "%s\n" "$long_about_gaps"
        else
            log_ok "Every top-level Command variant has long_about with an Examples: block"
        fi
    fi
else
    log_error "CLI enum file not found: $cli_mod (long_about gate could not run)"
fi

log_section "cli-reference.md covers every top-level Command variant"
# docs/cli-reference.md opens by promising "Every top-level command has an entry
# here". That promise decayed silently once already — eleven commands (alias,
# backup, compliance, daemon, rollback, secret, state, man, and the three CRD
# kinds) shipped with no heading, and three more carried a bare code block where
# every sibling carried a full entry. A reader who runs `cfgd rollback --help`
# and then searches the reference has no way to tell a missing entry from a
# missing feature, so completeness is enforced here rather than promised there.
#
# A command is covered when some Markdown heading names it as `cfgd <name>` —
# one heading may cover several (the three CRD kinds share one), which is why
# the match is on the heading LINE rather than on its opening token.
#
# `cfgd mcp` is injected at runtime from brontes rather than declared in this
# enum, so it is outside this gate's reach; it is documented, and the gate that
# would cover it is a brontes-side concern.
if [[ ! -f "$cli_ref" ]]; then
    log_error "Missing $cli_ref (cli-reference coverage gate could not run)"
elif [[ -z "$cli_records" ]]; then
    log_error "No Command variants available (cli-reference coverage gate could not run — see the error above)"
else
    undocumented=""
    while IFS=$'\t' read -r _line _variant cmd _state; do
        [[ -z "$cmd" || "$_line" == "count" ]] && continue
        grep -qE "^#+ .*\`cfgd ${cmd}[\`[:space:]]" "$cli_ref" || undocumented="${undocumented}${undocumented:+, }${cmd}"
    done <<< "$cli_records"
    if [[ -n "$undocumented" ]]; then
        log_error "Top-level commands with no heading in $cli_ref: $undocumented"
    else
        log_ok "Every top-level Command variant has a heading in $cli_ref"
    fi
fi

log_section "Publisher-secret env lockstep (release.yml preflight ↔ publish-crate.yml)"
# The anodizer-action publisher secrets are enumerated as an `env:` block in
# TWO workflows: release.yml's preflight (--preflight-secrets) validates the
# full set up front, and publish-crate.yml's publish leg feeds the same set to
# the actual managers. GHA forbids sharing the block (no YAML anchors; a
# composite action has no `secrets` context; anodizer-action reads creds from
# process env by fixed names), so the two lists must stay identical by hand. A
# secret added to one but not the other is a SILENT drift: preflight passes,
# then ~40min into a real release a manager publish fails on a missing token,
# or a manager silently no-ops. This gate extracts the key set from each file
# and fails loud on any divergence, before it can reach a release run.
#
# Selector: the block is the LONGEST contiguous run of
# `KEY: ${{ secrets.* }}` env lines in each file — that isolates the 12-key
# publisher block from the isolated single-GITHUB_TOKEN env lines other jobs
# carry. Compares the sorted KEY names (not the secret values: GITHUB_TOKEN
# legitimately maps to secrets.GH_PAT).
rel_wf=".github/workflows/release.yml"
pub_wf=".github/workflows/publish-crate.yml"
longest_secret_env_block() {
    # Emit the sorted KEY names of the longest contiguous run of
    # `<KEY>: ${{ secrets.* }}` env lines in "$1".
    awk '
        /^[[:space:]]+[A-Z_]+:[[:space:]]*\$\{\{[[:space:]]*secrets\./ {
            key = $0; sub(/^[[:space:]]+/, "", key); sub(/:.*/, "", key)
            if (NR == prev + 1) { run = run "\n" key; cnt++ }
            else                { run = key;          cnt = 1 }
            if (cnt > best) { best = cnt; bestrun = run }
            prev = NR
        }
        END { if (best > 0) print bestrun }
    ' "$1" | sort
}
if [[ -f "$rel_wf" && -f "$pub_wf" ]]; then
    rel_keys=$(longest_secret_env_block "$rel_wf")
    pub_keys=$(longest_secret_env_block "$pub_wf")
    if [[ -z "$rel_keys" || -z "$pub_keys" ]]; then
        log_error "Publisher-secret env block not found in one of the workflows (selector drifted): release=$(grep -c . <<<"$rel_keys") publish-crate=$(grep -c . <<<"$pub_keys") keys"
    elif [[ "$rel_keys" != "$pub_keys" ]]; then
        log_error "Publisher-secret env blocks drifted between $rel_wf and $pub_wf:"
        diff <(printf '%s\n' "$rel_keys") <(printf '%s\n' "$pub_keys") | grep -E '^[<>]' || true
    else
        log_ok "Publisher-secret env blocks identical ($(grep -c . <<<"$rel_keys") keys)"
    fi
else
    log_error "Publisher-secret lockstep gate could not run (missing $rel_wf or $pub_wf)"
fi

log_section "e2e compile-cache layering (every building job carries it)"
# A Rust toolchain step is the tell that an e2e job COMPILES: a suite needing a
# release `cfgd` builds it on the runner (`ensure_cfgd_binary`, or `cargo run
# --release --bin cfgd-gen-crds`), and a suite that rides the setup job's images
# needs no toolchain at all. A cold build is what the per-job timeout cannot
# absorb, so the toolchain step and the four-part compile cache travel together:
# `SCCACHE_GHA_ENABLED` + `RUSTC_WRAPPER` for the job, `mozilla-actions/sccache-action`,
# and `Swatinem/rust-cache` under a `key:` no sibling job shares — one key over two
# jobs is one cache their different `target/` trees evict each other from. Raising
# the timeout instead hides a missing cache.
# The POPULATION is the glob, not a list: a new `e2e-<suite>.yml` joins the gate
# by existing, and a glob matching nothing means the gate is watching no file.
# The key map is judged across every scanned workflow at once, because two
# workflows can hand GitHub the same cache key as easily as two jobs can.
shopt -s nullglob
e2e_wfs=(.github/workflows/e2e*.yml)
shopt -u nullglob
if (( ${#e2e_wfs[@]} == 0 )); then
    log_error "e2e compile-cache gate could not run (no .github/workflows/e2e*.yml)"
else
    e2e_missing="$(awk '
        # Per-file state: a job name is unique within its own workflow only, so
        # every per-job fact is keyed by file AND job.
        FNR == 1 { injobs = 0; job = "" }
        /^jobs:[[:space:]]*$/ { injobs = 1; next }
        # A job key may carry a trailing comment; read as a step line instead,
        # its own steps are attributed to the job declared above it.
        injobs && /^  [A-Za-z0-9_-]+:[[:space:]]*(#.*)?$/ {
            job = $0
            sub(/^  /, "", job)
            sub(/:[[:space:]]*(#.*)?$/, "", job)
            order[++n] = FILENAME SUBSEP job
            next
        }
        injobs && job != "" {
            j = FILENAME SUBSEP job
            if ($0 ~ /dtolnay\/rust-toolchain/)         toolchain[j] = 1
            if ($0 ~ /mozilla-actions\/sccache-action/) sccache[j]   = 1
            if ($0 ~ /Swatinem\/rust-cache/)            rustcache[j] = 1
            if ($0 ~ /RUSTC_WRAPPER/)                   wrapper[j]   = 1
            if ($0 ~ /SCCACHE_GHA_ENABLED/)             gha[j]       = 1
            if ($0 ~ /^[[:space:]]+key:[[:space:]]*[^[:space:]]/) {
                k = $0; sub(/^[[:space:]]*key:[[:space:]]*/, "", k); cachekey[j] = k
            }
        }
        END {
            for (i = 1; i <= n; i++) {
                j = order[i]
                if (!(j in toolchain)) continue
                split(j, part, SUBSEP)
                where = part[1] " " part[2]
                miss = ""
                if (!(j in gha))       miss = miss " SCCACHE_GHA_ENABLED"
                if (!(j in wrapper))   miss = miss " RUSTC_WRAPPER"
                if (!(j in sccache))   miss = miss " mozilla-actions/sccache-action"
                if (!(j in rustcache)) miss = miss " Swatinem/rust-cache"
                if (miss != "")
                    print where ": compiles but carries no" miss
                else if (!(j in cachekey))
                    print where ": rust-cache carries no key:, so it shares one cache with its siblings"
                else if (cachekey[j] in owner)
                    print where ": rust-cache key " cachekey[j] " already belongs to " owner[cachekey[j]]
                else
                    owner[cachekey[j]] = part[1] " " part[2]
            }
        }
    ' "${e2e_wfs[@]}")"
    if [[ -n "$(grep . <<<"$e2e_missing" || true)" ]]; then
        log_error "e2e jobs that compile without the full compile-cache layering:"
        grep . <<<"$e2e_missing" | first_lines 20
    else
        log_ok "Every e2e job with a Rust toolchain carries sccache + rust-cache under its own key"
    fi
fi
fi

# --- One owner comparator ---
# `Owner::sort_key` is the single rule for which owner precedes which, and it is
# applied exactly once — where a phase's groups are built. A second call site is
# a second comparator: the plan preview, the `-o json` payload and the apply
# transcript all read the same groups, so one of them ordering owners for itself
# is how two surfaces come to disagree about who owns what.
#
# `Phase.groups` is a private field, so rustc already rejects a struct literal
# and a direct `groups.sort()` outside `types.rs`. What the compiler cannot see
# is a caller re-sorting what `groups()` hands back, or applying `sort_key` to
# owners it collected itself — that is what this grep catches.

log_section "Owner ordering (one comparator)"

owner_cmp_glob='!crates/cfgd-core/src/reconciler/types.rs'
if oc=$(rg --type rust -n 'sort_key\(\)|groups(\(\))?[^;]*\.sort' \
      "${CFGD_AUDIT_PATH:-crates/}" \
      --glob "$owner_cmp_glob" \
      --glob '!**/tests.rs' \
      --glob '!**/tests/**' \
      2>/dev/null) && [ -n "$oc" ]; then
  log_error "Second owner comparator (Owner::sort_key is applied only where Phase::from_actions builds the groups):"
  echo "$oc"
else
  log_ok "Owner::sort_key applied at exactly one site"
fi

if gate_is_in_scope; then
# --- Every demo tape has a Taskfile target ---
# A tape is recorded through `demo/scripts/record.sh <name>`, and the Taskfile
# target wrapping it is the only thing that also runs the tape's font gate and
# the environment the tape assumes (image build, cluster or machine rig, and
# its teardown). A tape without one is re-recordable only by hand, and the
# hand-run skips exactly the checks the target exists to enforce — sync.tape
# shipped that way and sat behind a setup script nobody could reach from
# `task --list`. `init.tape` is the bare `record.sh` call (the script's
# default name), so it is matched by its own spelling.

# Every install channel anodizer publishes to has a row in README's
# Distribution table (and, for the per-user channels, a section in
# docs/installation.md); a channel anodizer has switched off (`skip: true`)
# has no row. The Nix publisher shipped for months with no row anywhere,
# and the Snap row would have outlived its publisher the same way.
log_section "Install channels (README/installation.md ↔ .anodizer.yaml publishers)"

channel_gap="$(python3 - <<'PY'
import re, sys, yaml

doc = yaml.safe_load(open(".anodizer.yaml"))

# publisher key in .anodizer.yaml -> (README marker, installation.md marker or None)
CHANNELS = {
    "homebrew_casks": ("Homebrew", "### Homebrew"),
    "aur_source": ("AUR", "### AUR"),
    "winget": ("winget", "### winget"),
    "scoop": ("Scoop", "### Scoop"),
    "chocolatey": ("Chocolatey", "### Chocolatey"),
    "nix": ("Nix", "### Nix"),
    "nfpm": ("deb / rpm / apk", "deb / rpm / apk"),
    "cloudsmiths": ("CloudSmith", None),
    "krew": ("Krew", None),
    "docker_digest": ("GHCR", None),
    "binstall": ("binstall", None),
    "mcp": ("MCP", None),
    "snapcrafts": ("Snap", "### Snap"),
}

def enabled(block):
    if isinstance(block, list):
        return any(enabled(b) for b in block)
    if not isinstance(block, dict):
        return False
    if block.get("skip") is True or block.get("disable") is True:
        return False
    return block.get("enabled", True) is not False

found = {}
def walk(node):
    if isinstance(node, dict):
        for k, v in node.items():
            if k in CHANNELS:
                found[k] = found.get(k, False) or enabled(v)
            walk(v)
    elif isinstance(node, list):
        for v in node:
            walk(v)
walk(doc)

readme = open("README.md").read()
m = re.search(r"^## Distribution\n(.*?)(?=^## )", readme, re.S | re.M)
table = m.group(1) if m else ""
install = open("docs/installation.md").read()

gaps = []
for key, (readme_marker, install_marker) in CHANNELS.items():
    if key not in found:
        continue
    has_row = readme_marker in table
    if found[key] and not has_row:
        gaps.append(f"{key}: enabled in .anodizer.yaml but README Distribution table has no '{readme_marker}' row")
    if not found[key] and has_row:
        gaps.append(f"{key}: disabled in .anodizer.yaml but README Distribution table still has a '{readme_marker}' row")
    if install_marker:
        has_section = install_marker in install
        if found[key] and not has_section:
            gaps.append(f"{key}: enabled in .anodizer.yaml but docs/installation.md has no '{install_marker}'")
        if not found[key] and has_section:
            gaps.append(f"{key}: disabled in .anodizer.yaml but docs/installation.md still has '{install_marker}'")
print("\n".join(gaps))
PY
)"
if [ -n "$channel_gap" ]; then
    log_error "Install channels out of sync with .anodizer.yaml publishers:"
    printf '%s\n' "$channel_gap"
else
    log_ok "README Distribution table and docs/installation.md match the enabled publishers"
fi

# A hosted runner has no bound of its own below GitHub's six-hour job limit,
# and a step that pins every core until then reads to GitHub as mining: a
# nightly running `upx --brute` to its 60-minute kill was followed by Actions
# being disabled for the whole account. Two bounds, both held here: every
# workflow job declares `timeout-minutes` (at most 120), and no compressor
# block in .anodizer.yaml turns on `brute`, whose runtime has no ceiling.
log_section "Runaway steps (every workflow job bounded, no upx brute)"

runaway_gap="$(python3 - <<'PY'
import glob, yaml

gaps = []
for path in sorted(glob.glob(".github/workflows/*.yml")):
    doc = yaml.safe_load(open(path)) or {}
    for name, job in (doc.get("jobs") or {}).items():
        if "uses" in job:
            continue
        limit = job.get("timeout-minutes")
        if limit is None:
            gaps.append(f"{path}: job `{name}` declares no timeout-minutes")
        elif not isinstance(limit, int) or limit < 1 or limit > 120:
            gaps.append(f"{path}: job `{name}` timeout-minutes {limit!r} is outside 1..120")

def walk(node, trail):
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "brute" and value is True:
                gaps.append(f".anodizer.yaml: {trail}.brute is true (unbounded upx runtime)")
            walk(value, f"{trail}.{key}")
    elif isinstance(node, list):
        for i, item in enumerate(node):
            walk(item, f"{trail}[{i}]")

walk(yaml.safe_load(open(".anodizer.yaml")), "")
print("\n".join(gaps))
PY
)"
if [ -n "$runaway_gap" ]; then
    log_error "Unbounded CI steps:"
    printf '%s\n' "$runaway_gap"
else
    log_ok "Every workflow job carries timeout-minutes (≤120) and no upx block sets brute"
fi

# A Homebrew cask that generates completions runs the freshly installed binary,
# which is quarantined and not notarized: Gatekeeper prompts and a headless
# `brew install` never returns. Completions come from the release archive.
log_section "Homebrew casks install completions from the archive"

cask_gap="$(python3 - <<'PY'
import yaml

doc = yaml.safe_load(open(".anodizer.yaml"))
casks = doc.get("homebrew_casks") or []
# The config carries one cask today, cfgd's own; a block moved or renamed out
# of the top-level key would otherwise leave nothing judged and pass.
gaps = [] if casks else ["cfgd: no homebrew_casks entry in .anodizer.yaml, so no cask was judged"]
for i, cask in enumerate(casks):
    name = cask.get("name", f"homebrew_casks[{i}]")
    if cask.get("generate_completions_from_executable") is not None:
        gaps.append(f"{name}: sets generate_completions_from_executable, which runs the binary at install time")
    if not cask.get("completions"):
        gaps.append(f"{name}: has no completions: block naming the archive's completion files")
print("\n".join(gaps))
PY
)"
if [ -n "$cask_gap" ]; then
    log_error "Homebrew cask completions check failed:"
    printf '%s\n' "$cask_gap"
else
    log_ok "Every Homebrew cask installs its completions from the release archive"
fi

log_section "Demo tapes (one Taskfile target each)"

tape_gap=""
for tape in demo/*.tape; do
    [ -e "$tape" ] || continue
    name="$(basename "$tape" .tape)"
    if [ "$name" = "init" ]; then
        pat='^\s*- bash demo/scripts/record\.sh\s*$'
    else
        pat="^\s*- bash demo/scripts/record\.sh ${name}\s*$"
    fi
    grep -Eq "$pat" Taskfile.yml || tape_gap="${tape_gap}${tape}"$'\n'
done
if [ -n "$tape_gap" ]; then
    log_error "Demo tapes with no Taskfile target running demo/scripts/record.sh <name>:"
    printf '%s' "$tape_gap"
else
    log_ok "Every demo/*.tape is recorded by a Taskfile target"
fi

# --- Every tape renders in the ONE demo theme ---
# The GIF set is one product and reads as one only in one preset. A tape has
# exactly one place it selects the theme: a container-recorded tape's hidden
# `cfgd init … --theme <preset>` (the container has no config before it), and
# a host-recorded tape's export line (the kind-cluster demos reach the demo-k8s
# kubeconfig, and cfgd on the HOST otherwise reads the recording operator's own
# ~/.config/cfgd, which is how two GIFs once shipped in a preset the rest of the
# set did not use). Both populations are checked against the same name, so a
# preset change is one edit here and one per tape, never a split set.
DEMO_THEME=dracula
log_section "Demo tapes (every tape pins the demo theme: ${DEMO_THEME})"

theme_gap=""
for tape in demo/*.tape; do
    [ -e "$tape" ] || continue
    if grep -q 'cfgd-debug/demo-k8s' "$tape"; then
        grep -Eq "^Type \"export .*CFGD_THEME=${DEMO_THEME}( |\")" "$tape" \
            || theme_gap="${theme_gap}${tape} (host tape: export line must carry CFGD_THEME=${DEMO_THEME})"$'\n'
    elif grep -q 'cfgd init ' "$tape"; then
        grep -Eq "^Type \"cfgd init .*--theme ${DEMO_THEME}( |\")" "$tape" \
            || theme_gap="${theme_gap}${tape} (container tape: cfgd init must carry --theme ${DEMO_THEME})"$'\n'
    else
        # A container tape whose machine is pre-staged by a setup script
        # (sync.tape) inherits that script's init; the script is the tape's
        # theme selector — either a `--theme` on its init or a `theme:` in the
        # config it seeds — and is checked in its place.
        setup_script=$(grep -oE 'setup-[a-z0-9-]+\.sh' "$tape" | first_lines 1)
        if [ -z "$setup_script" ] || ! grep -Eq -- "(--theme|^ *theme:) ${DEMO_THEME}( |\"|'|\$)" "demo/scripts/${setup_script}"; then
            theme_gap="${theme_gap}${tape} (no cfgd init and no setup script selecting the ${DEMO_THEME} theme)"$'\n'
        fi
    fi
done
if [ -n "$theme_gap" ]; then
    log_error "Demo tapes that do not pin the ${DEMO_THEME} theme:"
    printf '%s' "$theme_gap"
else
    log_ok "Every demo tape pins the ${DEMO_THEME} theme"
fi

log_section "Rules catalog entry size (shared-utils.md / output-module.md)"

# Both files' own headers promise "one to three sentences" / "a few sentences"
# per entry. CAP is the current max entry/row size across both files, rounded
# up to the next 50 bytes, so the next oversized entry is caught before the
# catalog drifts back past the density its own header promises.
CATALOG_ENTRY_CAP=750

require_files "rules catalog size scan" .claude/rules/shared-utils.md .claude/rules/output-module.md || true

# An "entry" is a top-level `- ` bullet plus its continuation lines, up to the
# next bullet, blank line or heading; a table body row (row 3+ of a `|`-led
# block, header and separator excluded) is its own entry. Byte length under
# LC_ALL=C so a multi-byte glyph (—, …) counts its real bytes, not one char.
catalog_entry_gaps() {
    local file="$1" check_rows="$2"
    LC_ALL=C awk -v file="$file" -v cap="$CATALOG_ENTRY_CAP" -v check_rows="$check_rows" '
    function report(text, len,   head) {
        head = text
        gsub(/\n/, " ", head)
        if (length(head) > 60) head = substr(head, 1, 60)
        printf "%s: %s... (%d bytes)\n", file, head, len
    }
    function flush(   len) {
        if (entry != "") {
            len = length(entry)
            if (len > cap) report(entry, len)
        }
        entry = ""
    }
    /^- / { flush(); row = 0; entry = $0; next }
    /^[[:space:]]*$/ || /^#/ { flush(); row = 0; next }
    check_rows && /^\|/ {
        flush()
        row++
        if (row > 2) {
            len = length($0)
            if (len > cap) report($0, len)
        }
        next
    }
    { row = 0; if (entry != "") entry = entry "\n" $0 }
    END { flush() }
    ' "$file"
}

catalog_gap="$(
    { catalog_entry_gaps .claude/rules/shared-utils.md 0
      catalog_entry_gaps .claude/rules/output-module.md 1
    } 2>&1
)"
if [ -n "$catalog_gap" ]; then
    log_error "Rules catalog entries over ${CATALOG_ENTRY_CAP} bytes (re-trim to the one-to-three-sentence / few-sentence density):"
    printf '%s\n' "$catalog_gap"
else
    log_ok "Every shared-utils.md/output-module.md entry and table row stays under ${CATALOG_ENTRY_CAP} bytes"
fi

log_section "Rules catalog signatures (shared-utils.md <-> the sources)"

# The catalog spells an argument list per entry, and a reader takes it for the
# real signature: `validate_script_body(subject, slot, body)` outlived the
# `shape` argument the refusal gained, and four other entries had drifted the
# same way. Only a plain identifier list is judged; an entry writing `…`, a
# type, or a closure is describing a shape rather than quoting one.
signature_gap="$(python3 - <<'PY'
import pathlib
import re

doc = pathlib.Path(".claude/rules/shared-utils.md").read_text()
shapes = set()
for match in re.finditer(r"`([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)\(([^`()]*)\)`", doc):
    name, args = match.group(1), match.group(2).strip()
    short = name.split("::")[-1]
    if short in ("cfg", "format", "println") or not args:
        continue
    if any(ch in args for ch in '…&<>".=|'):
        continue
    shapes.add((short, len([a for a in args.split(",") if a.strip()]), match.group(0)))

sources = {
    path: path.read_text(errors="replace")
    for path in pathlib.Path("crates").rglob("*.rs")
}


def arities(fn):
    """Every param count the workspace defines for `fn`, receivers excluded."""
    found = []
    opener = re.compile(r"fn %s\s*(?:<[^>]*>)?\s*\(" % re.escape(fn))
    for body in sources.values():
        for match in opener.finditer(body):
            start = match.end() - 1
            depth, end = 0, start
            while end < len(body):
                if body[end] == "(":
                    depth += 1
                elif body[end] == ")":
                    depth -= 1
                    if depth == 0:
                        break
                end += 1
            depth, parts, current, previous = 0, [], "", ""
            for ch in body[start + 1:end]:
                if ch in "(<[":
                    depth += 1
                elif ch in ")]" or (ch == ">" and previous != "-"):
                    depth -= 1
                if ch == "," and depth == 0:
                    parts.append(current)
                    current = ""
                else:
                    current += ch
                previous = ch
            if current.strip():
                parts.append(current)
            named = [
                part.strip()
                for part in parts
                if part.strip() and "self" not in part.split(":")[0]
            ]
            found.append(len(named))
    return found


checked = 0
for short, documented, spelling in sorted(shapes):
    real = arities(short)
    if not real:
        continue
    checked += 1
    if documented not in real:
        print(f"{spelling}: the sources define {sorted(set(real))} argument(s)")
if checked < 200:
    print(f"the scan judged only {checked} signatures; it has gone blind to the catalog")
PY
)"
if [ -n "$signature_gap" ]; then
    log_error "shared-utils.md entries whose argument list no definition matches:"
    printf '%s\n' "$signature_gap"
else
    log_ok "Every shared-utils.md argument list matches a real definition"
fi

log_section "case_insensitive_enum! reaches serde through \$crate"

# The macro is `#[macro_export]`ed, so its expansion lands in crates that carry
# no serde dependency of their own. A bare `serde::` path in the expansion
# compiles cleanly here — cfgd-schema has serde — and breaks only in such a
# consumer, which no in-repo build would ever catch.
enum_de_file="crates/cfgd-schema/src/enum_de.rs"
if require_files "case_insensitive_enum! serde-path scan" "$enum_de_file"; then
    bare_serde="$(grep -n 'serde::' "$enum_de_file" \
        | grep -v '^[0-9]*:[[:space:]]*//' \
        | sed 's/[$]crate::serde::/ /g' \
        | grep 'serde::' || true)"
    if [ -n "$bare_serde" ]; then
        log_error "case_insensitive_enum!'s expansion names serde directly (reach it through \`\$crate::serde\`, so a crate without serde can still invoke the macro):"
        printf '%s\n' "$bare_serde" | first_lines 10
    else
        log_ok "case_insensitive_enum! names serde only through \$crate::serde"
    fi
fi

log_section "CSI keeps kube/k8s-openapi out of its dependency tree"

# The CSI node plugin never touches a Kubernetes API object, so it builds
# cfgd-core with `default-features = false` to leave the kube stack out of its
# image. Any crate that slips into cfgd-core unconditionally — or into a new
# leaf like cfgd-schema — reaches CSI too, and the weight comes back silently.
# Resolved ONCE, and the resolution is judged before its content is: a `||
# true` over the whole pipeline cannot tell "no kube crate" from "cargo
# resolved nothing", so a cold cache or a renamed package would reach the same
# green a clean tree does. The same vacuous-green shape require_dirs and the
# ripgrep preamble above exist to prevent.
# cargo announces a contended build lock on stderr ("Blocking waiting for file
# lock on package cache"), and a merged stream splices that line into the
# block-buffered stdout it interrupts: `awk '{print $1}'` then reads `Blocking`
# where a crate name belongs, and the spliced line can equally hide a kube crate
# from the grep below. The diagnostic is kept, on its own file, and printed only
# where it explains a failure.
csi_stderr="$(mktemp)"
if ! csi_tree="$(cargo tree -p cfgd-csi -e normal --prefix none --offline 2>"$csi_stderr")"; then
    log_error "cargo tree -p cfgd-csi did not resolve, so the kube gate proved nothing:"
    printf '%s\n' "$csi_tree"
    cat "$csi_stderr"
    rm -f "$csi_stderr"
elif ! grep -qx 'cfgd-core' <<<"$(awk '{print $1}' <<<"$csi_tree")"; then
    rm -f "$csi_stderr"
    log_error "the resolution named no \`cfgd-core\` line, this gate's canary crate: a wrong tree, a polluted capture, or cfgd-csi genuinely no longer depending on it"
else
    rm -f "$csi_stderr"
    csi_heavy="$(awk '{print $1}' <<<"$csi_tree" | sort -u \
      | grep -Ex 'kube|kube-core|kube-client|k8s-openapi' || true)"
    if [ -n "$csi_heavy" ]; then
        log_error "cfgd-csi pulls the Kubernetes API stack (keep it behind cfgd-core's \`crd\` feature):"
        printf '%s\n' "$csi_heavy"
    else
        log_ok "cfgd-csi's dependency tree carries no kube/k8s-openapi crate"
    fi
fi

log_section "Commit guard"

guard_out="$(mktemp)"
if .claude/scripts/commit-guard.sh --self-test >"$guard_out" 2>&1; then
    log_ok "commit-guard.sh refuses a breaking signal on a crate below 1.0"
else
    log_error "commit-guard.sh's own self-test does not pass:"
    cat "$guard_out"
fi
rm -f "$guard_out"
fi

# --- e2e sysctl writes stay pod-private ---
# The node and full-stack e2e jobs run in parallel and their test pods can
# share a worker, so a host-global sysctl written as drift by one job can be
# moved by the other mid-case. net.* keys live in the pod's network namespace;
# the fs.inotify raise before a daemon start is the same value in every job and
# is never read back, which is why it is allowed on a bare sysctl write only.
#
# A key held in a variable can only be judged where its value is spelled, so
# the helper's own `sysctl -w "$key=..."` inside sysctl_drift_case() is exempt
# (its callers are judged) and any other variable key is an error. Each
# fs.inotify raise the scan exempts prints a CANARY line: the repository run
# requires at least one, so a scan that stops reading the daemon starts fails
# loudly.
e2e_sysctl_write_scan() {
    find "$1" -type f -exec awk '
        function judge(k, allow, ln, exempt) {
            gsub(/["'\'']/, "", k)
            if (k == "") return
            if (k ~ /\$/) {
                if (!(exempt && helper && k == "$key")) print FILENAME ":" ln ": unresolvable key " k
                return
            }
            if (k ~ allow) {
                if (k ~ /^fs\.inotify\./) print "CANARY " FILENAME ":" ln
                return
            }
            print FILENAME ":" ln ": " k
        }
        function proc_key(m) {
            sub(/^.*\/proc\/sys\//, "", m)
            gsub(/\//, ".", m)
            return m
        }
        FNR == 1 { helper = 0; buf = "" }
        {
            if (buf == "") start = FNR
            line = buf $0
            if (line ~ /\\[ \t]*$/) { sub(/\\[ \t]*$/, " ", line); buf = line; next }
            buf = ""
            if (line ~ /^[ \t]*sysctl_drift_case\(\)/) helper = 1
            else if (line ~ /^}/) helper = 0

            s = line
            while (match(s, /(^|[^A-Za-z0-9_.-])sysctl([ \t]+-[-A-Za-z]+)*[ \t]+/)) {
                flags = substr(s, RSTART, RLENGTH)
                s = substr(s, RSTART + RLENGTH)
                if (flags !~ /[ \t]-[A-Za-z]*w[A-Za-z]*[ \t]/ && flags !~ /--write/) continue
                args = s
                if (match(args, /[;|&)]/)) args = substr(args, 1, RSTART - 1)
                n = split(args, tok, /[ \t]+/)
                for (i = 1; i <= n; i++)
                    if (index(tok[i], "=") > 1)
                        judge(substr(tok[i], 1, index(tok[i], "=") - 1), "^(net|fs\\.inotify)\\.", start, 1)
            }
            s = line
            while (match(s, />[>|]?[ \t]*["'\'']?\/proc\/sys\/[^ \t"'\''|;&)<>]+/)) {
                m = substr(s, RSTART, RLENGTH)
                s = substr(s, RSTART + RLENGTH)
                judge(proc_key(m), "^net\\.", start, 0)
            }
            s = line
            while (match(s, /(^|[^A-Za-z0-9_-])tee([ \t]|$)/)) {
                s = substr(s, RSTART + RLENGTH)
                args = s
                if (match(args, /[;|&)<>]/)) args = substr(args, 1, RSTART - 1)
                n = split(args, tok, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    t = tok[i]
                    gsub(/["'\'']/, "", t)
                    if (t ~ /^\/proc\/sys\//) judge(proc_key(t), "^net\\.", start, 0)
                }
            }
            if (line ~ /(^|[^A-Za-z0-9_])sysctl_drift_case[ \t]/ && line !~ /sysctl_drift_case\(\)/) {
                match(line, /sysctl_drift_case[ \t].*/)
                split(substr(line, RSTART), tok, /[ \t]+/)
                judge(tok[4], "^net\\.", start, 0)
            }
        }' {} +
}

# Drops the CANARY lines from the scan output, leaving hits and tool errors.
e2e_sysctl_findings() {
    grep -v '^CANARY ' <<<"$1" || true
}

log_section "e2e sysctl writes (pod-private keys only)"
e2e_sysctl_root="${CFGD_AUDIT_PATH:-tests/e2e}"
if ! e2e_sysctl_out=$(e2e_sysctl_write_scan "$e2e_sysctl_root" 2>&1); then
  log_error "The e2e sysctl write scan could not read $e2e_sysctl_root:"
  e2e_sysctl_findings "$e2e_sysctl_out"
elif [ -z "$(find "$e2e_sysctl_root" -type f -print -quit)" ]; then
  log_error "The e2e sysctl write scan found no files under $e2e_sysctl_root"
else
  e2e_sysctl_hits=$(e2e_sysctl_findings "$e2e_sysctl_out")
  e2e_sysctl_canary=$(grep -c '^CANARY ' <<<"$e2e_sysctl_out" || true)
  if [ -n "$e2e_sysctl_hits" ]; then
    log_error "A tests/e2e sysctl write moves a host-global or unresolvable key (drift net.ipv4.ip_forward instead):"
    echo "$e2e_sysctl_hits"
  elif [ -z "${CFGD_AUDIT_PATH:-}" ] && [ "$e2e_sysctl_canary" -eq 0 ]; then
    log_error "The e2e sysctl write scan judged no fs.inotify raise under $e2e_sysctl_root; the daemon-start writes it must read are missing from the scan"
  else
    log_ok "e2e sysctl writes stay pod-private ($e2e_sysctl_canary fs.inotify raises exempted)"
  fi
fi

# A pipeline whose reader can stop before its producer finishes (`grep -q`,
# `grep -m`, `head`, a `sed` that runs `q`, an `awk` that runs `exit`) races
# that producer: once the reader has what it needs it closes the pipe, the
# producer is killed by SIGPIPE while still writing, and under
# `set -o pipefail` the pipeline reports failure. A match then reads as a
# miss, and outside an `if` `set -e` ends the script. A large capture (a
# completion script, a log, a JSON dump) makes it likely, and certain when the
# match comes early.
#
# Two shapes fail here:
# - a captured value (anything holding `$` or a go-task `{{...}}` value)
#   echoed or printf-ed into a pipeline with a grep, head, `sed -n` or awk
#   anywhere after it, whether or not that reader stops early: the value goes
#   in through a here-string, `grep -qF "$want" <<<"$out"`, which no reader
#   can cut short;
# - any other command piped, through any filter stages, into a reader that
#   can stop early: take the first lines with `sed -n '1p'`, or test with
#   `grep ... >/dev/null`, both of which read their input to the end.
# Lines continued with `\` or ending in `|`, `||` or `&&` are read as one
# line, and so are the blank and comment-only lines that follow a trailing
# `|`, `||` or `&&`, as bash reads them. A pipeline inside `$(...)`, `<(...)`
# or `(...)` is read on its own. Env assignments, `command`, `env`,
# `timeout N`, `nice` and `stdbuf` in front of a reader are skipped, so
# `LC_ALL=C grep -q`, `timeout 5 grep -q`, `egrep -q` and `sed -En ... q` are
# all readers, and so is a `read` that is not the condition of a `while` or
# `until` loop, since it takes one line and leaves.
# A pipeline whose producer is bounded carries `# drain-ok: <why>` in a
# trailing comment on one of its own lines; the marker needs a reason, it
# exempts every pipeline on the lines it sits on, and no pipeline on another
# line joined to them, and inside a quoted string it is text.
# Heredoc bodies are skipped. A heredoc opens only on an unquoted `<<` that
# is not `<<<`, sits outside `((...))` and `$((...))`, and names a delimiter
# that starts with a letter or `_` and holds only letters, digits, `_`, `.`
# and `-`; one still open at the end of a file is an error at the line that
# opened it, since every line after it went unread.
# Not read: a pipeline inside a quoted string handed to another shell
# (`bash -c '...'`, `ssh host "..."`, `exec_in_pod`), a backquoted command, a
# reader reached through a shell function, alias or `xargs` (`xargs grep -q`
# reads the files it names), a `while read` loop that leaves through `break`,
# a `read` after the first command of a `{ ...; }` group, a shift inside
# `let` or `$[...]`, which opens a heredoc here, and a heredoc whose opening
# line ends in `|` or `&&` (`cat <<EOF |`), whose first body line is read
# as part of that line. The lines of a multi-line quoted string are read as
# code, one by one.
log_section "Pipelines whose reader can exit before the producer is done (drain-ok:)"
# shellcheck disable=SC2016  # an awk program; the $ in its regex and message belong to awk
drain_hits=$(audit_scan_files git ls-files -z -- '*.sh' '*.tpl' Taskfile.yml \
        '.github/workflows/*.yml' '.github/actions/*/action.yml' \
    | xargs -0 -r awk "$AWK_LIB"'
    function addc(str, pos) {
        if (!SP[L] && str !~ /^[[:space:]]+$/) SP[L] = pos
        ST[L] = ST[L] str
    }
    function push(ar) { L++; Q[L] = ""; ST[L] = ""; SP[L] = 0; NS[L] = 0; AR[L] = ar || AR[L - 1] }
    function end_stage(   t) {
        t = ST[L]
        sub(/^[[:space:]]+/, "", t)
        sub(/[[:space:]]+$/, "", t)
        NS[L]++
        SG[L, NS[L]] = t
        SGP[L, NS[L]] = SP[L]
        ST[L] = ""
        SP[L] = 0
    }
    function strip_lead(t,   prev) {
        do {
            prev = t
            sub(/^[[:space:]]+/, "", t)
            sub(/^(if|elif|then|else|do|while|until|time|exec|!|[{]|-|sh:|run:|cmd:)([[:space:]]+|$)/, "", t)
            sub(/^[A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*[[:space:]]+/, "", t)
            sub(/^(command|builtin)[[:space:]]+/, "", t)
            sub(/^env([[:space:]]+(-[^[:space:]]+|[A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*))*[[:space:]]+/, "", t)
            sub(/^timeout([[:space:]]+-[^[:space:]]+)*[[:space:]]+[0-9.]+[smhd]?[[:space:]]+/, "", t)
            sub(/^nice([[:space:]]+-n[[:space:]]*-?[0-9]+|[[:space:]]+-[0-9]+)?[[:space:]]+/, "", t)
            sub(/^stdbuf([[:space:]]+-[ioe][^[:space:]]*)+[[:space:]]+/, "", t)
        } while (t != prev)
        return t
    }
    function is_grep(t) { return t ~ /^([ef]?grep|rg)([[:space:]]|$)/ }
    function is_sed(t) { return t ~ /^sed([[:space:]]|$)/ }
    function is_awk(t) { return t ~ /^[gm]?awk([[:space:]]|$)/ }
    function any_reader(t) {
        if (is_grep(t) || is_awk(t) || t ~ /^head([[:space:]]|$)/) return 1
        return is_sed(t) && t ~ /[[:space:]](-[A-Za-z]*n[A-Za-z]*|--quiet|--silent)([[:space:]]|$)/
    }
    function early_reader(t, loop,   n, w, i) {
        if (t ~ /^head([[:space:]]|$)/) return 1
        if (!loop && t ~ /^read([[:space:]]|$)/) return 1
        if (is_grep(t)) {
            n = split(t, w, /[[:space:]]+/)
            for (i = 2; i <= n; i++) {
                if (w[i] == "--") break
                if (w[i] ~ /^--(quiet|silent|max-count|files-with-matches|files-without-match)/) return 1
                if (w[i] ~ /^-[A-Za-z0-9]+$/ && w[i] ~ /[qmlL]/) return 1
            }
            return 0
        }
        if (is_sed(t)) return t ~ /[;{}[:space:]\047"\/][0-9$]*[qQ]([;}[:space:]\047"]|$)/
        if (is_awk(t)) return t ~ /(^|[^A-Za-z_])exit([^A-Za-z_]|$)/
        return 0
    }
    function end_pipe(   k, t, loop, valued, first) {
        end_stage()
        valued = 0
        for (k = 1; k <= NS[L]; k++) {
            loop = SG[L, k] ~ /^(while|until)[[:space:]]/
            t = strip_lead(SG[L, k])
            if (k == 1) first = t
            if (k > 1 && valued && (any_reader(t) || early_reader(t, loop))) {
                HIT[++NH] = SGP[L, valued_at] SUBSEP CUR_I SUBSEP "a captured value is echoed into a reader; feed it through a here-string (<<<\"$var\")"
                break
            }
            if (k > 1 && !valued && early_reader(t, loop) && first !~ /^(echo|printf)([[:space:]]|$)/) {
                HIT[++NH] = SGP[L, 1] SUBSEP CUR_I SUBSEP "a command is piped into a reader that can exit before it finishes; read to the end with sed -n or grep >/dev/null"
                break
            }
            if (!valued && t ~ /^(echo|printf)([[:space:]]|$)/ && t ~ /[$]|[{][{]/) { valued = 1; valued_at = k }
        }
        NS[L] = 0
    }
    function seg_at(pos,   k) {
        for (k = NSEG; k > 1; k--) if (SEGS[k] <= pos) return k
        return 1
    }
    function line_at(pos) { return SEGL[seg_at(pos)] }
    function heredoc_open(s, j, at,   q, w, c) {
        if (substr(s, j, 1) == "-") j++
        while (substr(s, j, 1) ~ /[[:space:]]/) j++
        w = ""
        while (j <= length(s)) {
            c = substr(s, j, 1)
            if (c == "\047" || c == "\"") {
                q = index(substr(s, j + 1), c)
                if (q == 0) break
                w = w substr(s, j + 1, q - 1)
                j += q + 1
                continue
            }
            if (c ~ /[[:space:];&|<>()]/) break
            if (c != "\\") w = w c
            j++
        }
        if (w ~ /^[A-Za-z_][A-Za-z0-9_.-]*$/) { HD = w; HDL = line_at(at) }
    }
    function scan(s,   i, n, c, d, k, h, x, ks, ke, hatched, parts) {
        n = length(s)
        L = 0; Q[0] = ""; ST[0] = ""; SP[0] = 0; NS[0] = 0; AR[0] = 0
        NH = 0
        split("", COMS)
        for (i = 1; i <= n; i++) {
            CUR_I = i
            c = substr(s, i, 1)
            d = substr(s, i + 1, 1)
            if (Q[L] == "\047") { addc(c, i); if (c == "\047") Q[L] = ""; continue }
            if (c == "\\") { addc(c d, i); i++; continue }
            if (Q[L] == "\"") {
                if (c == "\"") Q[L] = ""
                else if (c == "$" && d == "(") { addc("$(", i); i++; push(substr(s, i + 1, 1) == "("); continue }
                addc(c, i)
                continue
            }
            if (c == "\047" || c == "\"") { Q[L] = c; addc(c, i); continue }
            if (c == "#" && (i == 1 || substr(s, i - 1, 1) ~ /[[:space:];&|(]/)) {
                for (k = 2; k <= NSEG && SEGS[k] <= i; k++) ;
                if (k > NSEG) { COMS[NSEG] = COMS[NSEG] substr(s, i); break }
                COMS[k - 1] = COMS[k - 1] substr(s, i, SEGS[k] - i)
                i = SEGS[k] - 1
                continue
            }
            if (c == "<" && d == "<" && !AR[L] && substr(s, i + 2, 1) != "<" && substr(s, i - 1, 1) != "<") {
                heredoc_open(s, i + 2, i)
                addc("<<", i)
                i++
                continue
            }
            if ((c == "$" || c == "<" || c == ">") && d == "(") { addc(c d, i); i++; push(c == "$" && substr(s, i + 1, 1) == "("); continue }
            if (c == "(") { addc(c, i); push(d == "("); continue }
            if (c == ")") {
                if (L > 0) { end_pipe(); L--; addc(")", i) } else addc(c, i)
                continue
            }
            if (c == "|") {
                if (d == "|") { end_pipe(); i++ } else { end_stage(); if (d == "&") i++ }
                continue
            }
            if (c == "&" && (d == ">" || substr(s, i - 1, 1) ~ /[<>]/)) { addc(c, i); continue }
            if (c == ";" || c == "&") { end_pipe(); if (d == c) i++; continue }
            addc(c, i)
        }
        CUR_I = n
        while (L >= 0) { end_pipe(); L-- }
        for (h = 1; h <= NH; h++) {
            split(HIT[h], parts, SUBSEP)
            ks = seg_at(parts[1] + 0)
            ke = seg_at(parts[2] + 0)
            hatched = 0
            for (x = ks; x <= ke; x++) if (carries_marker(COMS[x], "drain-ok:")) hatched = 1
            if (!hatched) print FILENAME ":" line_at(parts[1] + 0) " — " parts[3] ", or mark # drain-ok: <why>"
        }
    }
    function flush() { if (NSEG) scan(BUF); NSEG = 0; BUF = ""; OPCONT = 0 }
    function heredoc_unclosed() {
        if (HD != "") print CURFILE ":" HDL " — a heredoc opened here never closes (<<" HD "), so the gate cannot read the rest of the file"
        HD = ""
    }
    FNR == 1 { flush(); heredoc_unclosed(); CURFILE = FILENAME }
    HD != "" {
        t = $0
        sub(/^[[:space:]]+/, "", t)
        if (t == HD) HD = ""
        next
    }
    {
        NSEG++
        SEGS[NSEG] = length(BUF) + 1
        SEGL[NSEG] = FNR
        if (OPCONT && $0 ~ /^[[:space:]]*(#.*)?$/) { BUF = BUF $0 " "; next }
        OPCONT = 0
        if ($0 ~ /(^|[^\\])(\\\\)*\\$/) { BUF = BUF substr($0, 1, length($0) - 1) " "; next }
        if ($0 !~ /^[[:space:]]*#/ && $0 ~ /(\||&&)[[:space:]]*(#[^\047"]*)?$/ && $0 !~ /(:|^[[:space:]]*-)[[:space:]]*[|>][-+]?[[:space:]]*$/) {
            BUF = BUF $0 " "
            OPCONT = 1
            next
        }
        BUF = BUF $0
        flush()
    }
    END { flush(); heredoc_unclosed() }') || drain_hits="drain scan failed"
if [[ -n "$drain_hits" ]]; then
    log_error "A pipeline's reader can exit before its producer is done, and SIGPIPE turns that into a failed pipeline under pipefail:"
    printf '%s\n' "$drain_hits"
else
    log_ok "No pipeline feeds a reader that can exit before its producer is done"
fi

# --- Summary ---
printf "\n"
_bold; printf "=== Audit Complete: %d errors, %d warnings ===\n" "$ERRORS" "$WARNINGS"; _reset

[[ "$ERRORS" -gt 0 ]] && exit 1
exit 0
