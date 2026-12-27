---
paths: ["crates/**/*.rs"]
---
# cfgd Path Handling — fold to `/` at every cross-OS string boundary

A `Path` rendered with the host-native separator is a **runtime correctness bug** that
changes behaviour. On Windows `Path::display()` / `to_string_lossy()` emit `\`.
The moment that string becomes a value compared against, stored, serialized, or
matched on another OS, it silently disagrees with its Unix-authored counterpart.

> **War story (the bug class this rule exists to kill):** `env:write:{path}`
> resource-ids were built with `path.display()`. On Windows the id rendered
> `env:write:C:\Users\…\.bashrc`; the desired-state id (authored Unix-side) was
> `env:write:C:/Users/…/.bashrc`. They never matched, so the env file was
> re-planned as drift on **every** reconcile and never converged. Same failure
> mode hid in `effective.rs` source rendering and in tilde-expanded env-file
> bodies written into bash/fish/PowerShell files.

## The central API — `crates/cfgd-core/src/util/paths.rs`

Do not invent a new normalizer. The crate already standardizes this in one place:

| Use this | Instead of | For |
|---|---|---|
| `path.posix()` (via `use crate::PathDisplayExt;`) | `path.display()` | a `Display` that always emits `/` |
| `crate::to_posix_string(path)` | `path.to_string_lossy().into_owned()` | an owned `String` with `\`→`/` folded, for a key that is only ever COMPARED |
| `crate::to_posix_fs_key(path)` | `crate::to_posix_string(path)` | a persisted key that is also REOPENED as a path (`file_backups.file_path`, `module_file_manifest.file_path`); folds on Windows only |
| `#[serde(serialize_with = "crate::serialize_fs_path")]` / `serialize_opt_fs_path` | a derived `PathBuf` field | a path a serialized document carries and a reader reopens (every path field of the plan format); the `to_posix_fs_key` rule applied through serde |
| `crate::normalize_for_snapshot(captured, &[(path, label)])` | hand-rolled `.replace('\\', "/")` | snapshot goldens (also folds CRLF→LF + substitutes paths) |
| `crate::strip_windows_verbatim(s)` | inline `s.strip_prefix(r"\\?\")` | dropping the Windows `\\?\` verbatim prefix, before or after the `/` fold; a verbatim share (`\\?\UNC\srv\share`) becomes `\\srv\share` |
| `crate::strip_verbatim_path(&path)` | a local `to_str` + `strip_windows_verbatim` wrapper | the same for a `Path` out of `canonicalize`, before `starts_with` / `strip_prefix` compares it |

## When folding is MANDATORY

Anywhere a path crosses into a value that must agree across operating systems:

- **resource-ids** — `format!("env:write:{}", crate::to_posix_string(p))`, `env:inject:…`,
  `secret:decrypt:…`. These land in SQLite and are matched by exact string equality on
  every reconcile tick, so they take the unconditional `to_posix_string` fold —
  `posix()` is a `cfg(windows)` display adapter and folds nothing on a POSIX host
- **state / lockfiles** — anything serialized to JSON, YAML, or SQLite, the `-o json`
  payload of a command included (a consumer reads it on another host);
  `no_serialized_payload_slot_renders_a_path_with_the_host_separator`
  (`crates/cfgd/src/cli/tests.rs`) walks both crates for a native render inside a
  `json!` literal or a literal of a type serde serializes
- **snapshot goldens** — route the captured output through `normalize_for_snapshot`
- **effective config** — `effective.rs` is host-agnostic; its rendered paths fold
- **env-file / rc-file bodies** — content written into shell files consumed cross-OS
- **OCI annotations, `file://` URLs, gateway API payloads**

**The one exception — a key that is also a path.** `file_backups.file_path` and
`module_file_manifest.file_path` are read back out and handed to `Path::new` to
restore or delete a real file. A backslash is a legal POSIX filename character, so
folding one of those rows renames it onto a file that exists: a rollback then writes
backup content over, or deletes, the wrong target. Those two columns take
`to_posix_fs_key`, which folds on Windows (where `\` cannot occur in a filename, so
the substitution is reversible) and leaves POSIX exact.

## When native IS correct (opt out explicitly)

Terminal output, `tracing` log lines, and human-facing error messages may keep the
native separator — a Windows user reading a log wants `\`. A `tracing` line also
keeps the ABSOLUTE path: a journal is read by scripts and from other hosts, and as
another user `~` is ambiguous there in a way it is not in a report addressed to
whoever ran the command — the same reason `-o json` keeps it. `fold_home_in_text`
is for a DISPLAY slot, takes text that already spells its paths with `/` (a native
Windows render never matches the home's POSIX spelling), and never reaches a `tracing!` argument
(`no_journal_line_folds_the_home_directory` walks both crates). To keep one of those
when the post-edit hook flags it, append a justification on the same line:

```rust
tracing::warn!("cannot read {}", path.display()); // native-ok: a log line, read by people
tracing::info!("daemon: health endpoint at {ipc_path}"); // native-ok: a journal line, read by people
```

One message spells one path with one separator. `expand_tilde` returns a path that is
native throughout, and a path still under `~` is printed with `/` throughout
(`ConfigError`'s home refusals fold it). A test takes the expected path from
`expand_tilde` or the `ConfigError` itself; a `/`-folded literal passes on Unix alone.

The hook flags **newly-added** native renders only, across `cfgd-core/src` and
`cfgd/src` alike; the documented legacy baseline
(`grep -rn '\.display()\|to_string_lossy()' crates/cfgd-core/src`) is swept
separately. Never reintroduce a native render for a string that must match across
OSes — reach for the helper above.

See also `module-boundaries.md` (the same allow-list-plus-escape enforcement shape).
