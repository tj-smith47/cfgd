# File Safety

This document covers the mechanisms that protect your files during apply, reconcile, and rollback.

## Atomic Writes

All file writes use a temp-file-then-rename pattern (`NamedTempFile::persist()`). This guarantees:

- **No partial writes**: if the process crashes mid-write, the original file is untouched
- **No corruption**: the rename is atomic on POSIX systems
- **Permission preservation**: existing file permissions are carried over

This applies to managed files, system configurator outputs (`/etc/environment`, `/etc/sysctl.d/`, systemd units, launchd plists), and node configurator configs (containerd, kubelet, AppArmor, seccomp).

## File Backups

Before overwriting any file during `cfgd apply`, the original content is captured and stored in the state database (`file_backups` table). Backups include:

- Full file content (up to 10 MB)
- File permissions
- Symlink targets (for symlink files)
- Timestamp of backup
- Association with the apply operation

cfgd keeps the [state database](reconciliation.md#state-store) readable by its owner only, and warns when it cannot.

Backups are retained for the last 10 applies and automatically pruned after each successful apply. What cfgd last replaced of yours at a path is kept for as long as cfgd manages that path, so removing the module or source puts it back however many applies and rollbacks have run since.

A file is replaced, deleted or edited only once it is recorded, is the one the source holds or cfgd deployed, or is in the `<target>.cfgd-backup` copy this apply made. Where it cannot be recorded (it is unreadable or over 10 MB), the apply fails for that entry, names the file and leaves it as it is. Move the file elsewhere and apply again. A file cfgd edits in place (`strategy: Patch`, or a shell rc file it adds a line to) has to stay where it is: make it readable and 10 MB or smaller, then apply again. For any other file over 10 MB that cfgd never wrote, applying with `--on-conflict backup` copies it aside and then replaces it. This covers the files of a profile or a module and the shell files cfgd writes environment variables to.

A file over 10 MB that cfgd manages is updated when its content is what cfgd left there. Where no record says what that was (an earlier version deployed the file, or it already matched at the first apply), `--on-conflict backup`, the default `ask` and a daemon tick copy it to `<target>.cfgd-backup` and then update it. `overwrite`, `skip` and `fail` leave it as it is and that entry fails.

When a module is refused after it wrote some of its files, its row in the report names the files already written.

A directory is copied over, or replaced by a link or a file, only once every file that would be overwritten or deleted is recorded, is the one the source holds or cfgd deployed, or is in the `<target>.cfgd-backup` copy this apply made. Where one cannot be recorded (it is unreadable or over 10 MB), the apply fails for that entry, names the file and changes nothing in the directory. Move the file elsewhere and apply again.

These backups are automatic, cover only files cfgd itself is about to write, and exist to power
`cfgd rollback`. To snapshot arbitrary files or directories on a schedule (an application
database, a photo library), declare them in `spec.backups[]`; see
[Declarative Backups](backups.md).

## Unmanaged-File Adoption

When `cfgd apply` reaches a target that already holds a file cfgd has never
written, [`--on-conflict`](cli-reference.md#unmanaged-files-at-a-managed-target)
decides what happens to it. The default (`backup`, once `--yes` or a
non-interactive stdin has ruled out asking) leaves a sidecar copy at
`<target>.cfgd-backup`.

That sidecar is a **copy, never a move**:

- The original stays at the target until the managed write rename-replaces it,
  so at every instant the content is readable at the sidecar, at the target, or
  at both; a crash mid-apply cannot leave it at neither
- The copied bytes are re-read and hashed before the copy is accepted; a short
  write is an error, not a sidecar quietly holding less than it claims
- The copy carries the original's permission bits
- A symlinked target is copied as a symlink, so the link is preserved rather
  than flattened into its destination
- The copy carries the original's setuid, setgid and sticky bits as well as its
  permission bits: a special bit dropped in the copy could not be restored from it
- An existing `<target>.cfgd-backup` holding *different* content is never
  clobbered: the newer copy lands at `<target>.cfgd-backup.<timestamp>`
- Whatever takes the managed file back (an entry leaving the config, a module
  removal, a source removal) puts back what cfgd last replaced there. A copy that
  holds something else stays beside the target and is named:
  `left ~/.vimrc.cfgd-backup: it does not hold what cfgd last replaced there`
- The timestamp has one-second resolution, so it is a hint at a free name rather
  than a guarantee of one. Every candidate path is checked before it is written,
  and a taken one moves to `<target>.cfgd-backup.<timestamp>-1`, `-2`, and so on. Two
  adoptions of the same target inside one second land beside each other, never
  on top of each other. The same check covers a directory target, where an
  occupied sidecar would otherwise be *merged into* rather than replaced

A target that already holds exactly the bytes cfgd would write is not adopted at
all: no prompt, no sidecar, no rewrite, and the run does not report a change it
did not make.

### Durability of a sidecar

Two different failures, two different guarantees:

| Failure | Linux / macOS / BSD | Windows |
|---|---|---|
| **Process crash / kill** (`cfgd` dies, OS keeps running) | Guaranteed. The sidecar is written to a temp file and renamed into place; the rename is atomic, so the path either does not exist or holds complete, hash-verified content | Guaranteed, on the same basis |
| **Power loss / kernel panic** | Guaranteed. The temp file is `fsync`ed before the rename and the parent directory is `fsync`ed after it, so both the content and the directory entry naming it are on stable storage before the copy is reported | **Best-effort.** The content is flushed, but the directory entry is left to the filesystem's own flush interval; a sidecar reported as written may not survive an immediate power cut |

Neither platform's guarantee depends on the *target* surviving: the original is
still at the target throughout, because the sidecar is a copy.

### What the daemon does with a conflict

`--on-conflict` is a `cfgd apply` / `cfgd init --apply` flag, but the pass that
reads it is not the CLI's. The classification and the sweep live in the
reconciler, and **the daemon's auto-apply reconcile loop runs the same pass** —
under the `backup` policy, since a daemon has nobody to prompt. A tick that
finds an unmanaged file at a managed target copies it to `<target>.cfgd-backup`
before displacing it, with the same guarantees the table above describes.

The transaction journal below still backs that write as well: the daemon's
applies record `file_backups` rows exactly as a CLI apply does, so
`cfgd rollback <apply-id>` restores the overwritten content. What the daemon
does not have is the *policy choice* — `overwrite`, `skip` and `fail` are
reachable only from a command line.

## Transaction Journal

Each `cfgd apply` creates a transaction journal (`apply_journal` table) that records:

- Every action attempted (phase, type, resource ID)
- Pre-state and post-state
- Success/failure status with error details
- Timestamps

This enables rollback of partially failed applies.

## Rollback

`cfgd rollback <apply-id>` restores files to the state that existed immediately
after the target apply, whether to recover a partially failed apply or to undo
a later one:

- Backed-up content is restored via atomic write (an empty managed file is
  restored as empty, not removed)
- Files created by a later apply (absent when the target apply completed) are removed
- A file that a link now leads to a declared source, or into the profiles or modules of your config or a cache, is left in place and named: deleting it would delete what cfgd deploys from. Replace the link with a directory and run the rollback again. Deployed files that your config repository holds beside its sources (`~/.config` linked to `~/dotfiles/config`) are restored and removed like any other
- What cfgd wrote through a symlink of yours (a `Patch`, a line in a shell rc file) is undone in the file the link leads to, inside your config directory too. A link that cfgd deployed is put back as a link
- A file that a config source wrote through a symlink is left in place and named when that link now leads outside the source's `allowedTargetPaths`. For a file that an earlier version wrote without recording its source's list, the rollback uses the list in the source's cached checkout. Point the link back inside the list, then run the rollback again
- A file that was over 10 MB when cfgd replaced it is left in place and named, and the rollback exits with code 7. Move the original back, from its `.cfgd-backup` copy when the apply made one, and run the rollback again. A link that led to such a file is put back, and named the same way
- A file you have put in place since that is unreadable or over 10 MB is left as it is and named, because the rollback could not be undone without its content. Move it elsewhere and run the rollback again
- A link that something else has replaced since is put back with the content it led to. When the file it led to now holds content cfgd has no record of, the rollback leaves both as they are, names them and exits with code 7. Make the link again yourself and run the rollback again: it records that content before replacing it
- The rollback records what it replaced and what it put back, so it can be rolled back itself. Where it only put a link back, undoing it changes the link and leaves the file behind it as it is
- The shell env files, the line cfgd adds to your shell rc file and the files `spec.system.environment` writes are put back like any other file
- Package installs, scripts and other system changes require manual review, and so does
  `spec.system.environment` where it sets more than files (the registry on Windows, the live
  session on macOS). They are listed in output most recent
  first: the order actions *finished*, which is what "undo the last thing" means once the
  `Packages` phase runs its managers concurrently

Rollback is available for any apply that has backups in the state store.

## Apply Locking

cfgd takes an exclusive whole-file lock to prevent concurrent applies: `flock()` on Unix, `LockFileEx` on Windows. Only one `cfgd apply` can run at a time.

- The lock file is at `~/.local/state/cfgd/apply.lock` (Linux; under the state dir on every platform, see `configuration.md`)
- The daemon skips reconciliation ticks if the lock is held by a CLI apply
- The lock is released automatically when the process exits
- The holder records its PID in the lock file, and a refused apply names it: `apply lock held by another process: pid 12345`

**Resolving a stuck lock**: A crash does not leave a stuck lock. The OS releases the lock the moment the crashed process's file handle closes. The leftover file is unlocked, and the next acquire reuses it. If the file names a PID that is no longer running, that record is stale and harmless: the next holder overwrites it. In that no-holder case you may delete the file, but check first. Kill the PID shown if it is still alive, or retry the acquire. A refused acquire means a live holder exists, whatever the PID record says.

The message reads `unknown pid` when the file holds no complete PID record, and cfgd would rather say it does not know than name a process it is not sure about. Two things produce it:

- A holder that is not cfgd (`flock(1)`, say) never writes a record at all.
- **Version skew across an upgrade.** cfgd started writing a terminator after the PID. A daemon still running from before `cfgd upgrade` writes the older, terminator-less record, which a newer contender will not read as a PID. The holder is a perfectly legitimate cfgd process.

Both `unknown pid` cases have a live holder. Find it and stop it: kill the non-cfgd holder (`fuser` or `lsof` on the lock file will name it), or restart the skewed daemon (`systemctl --user restart cfgd`, or whatever supervises it) to put the two on the same record format.

**Never delete a lock file while its holder is alive.** The holder keeps its lock on the deleted file. The next acquire creates a fresh file at the same path and locks that one instead. Both processes then run at once. This split is the one sequence cfgd's own lock safety checks cannot catch, because each holder's lock is valid on its own file.

**NFS caveat**: flock-based locking is not sound on NFS-backed state or cache directories. Linux emulates `flock()` over NFS with POSIX locks, and closing any descriptor for the file drops the lock. Keep the state dir and source cache on a local filesystem.

**The PID is advisory; the refusal is not.** "Lock held" is decided by the OS and is always correct. The PID is read from the file separately, and a holder that crashed without clearing its record leaves it in place until the next holder overwrites it, so a contender arriving in the syscall-narrow window between that acquire and that write can name the *previous* holder. Treat the PID as a starting point for `ps`, not as proof.

## Graceful Interruption (SIGINT / SIGTERM)

`cfgd apply`, `cfgd init` with an `--apply` flag and `cfgd module create --apply` handle `SIGINT` (Ctrl-C) and `SIGTERM` during the apply as a **cooperative abort** rather than an abrupt kill:

- **File and package actions** finish before the abort is honoured: atomic file writes complete, and every package install already in flight completes before the reconciler stops. The abort is checked before anything new is dispatched, never mid-write, so the concurrent `Bootstrap` and `Packages` phases drain their running lanes rather than dropping them.
- **Script actions** (`preApply`, `postApply`, `onChange`, module scripts) are killed immediately: cfgd sends `SIGKILL` to the script's process group so the process exits within milliseconds instead of waiting for the full script timeout. Script authors should write idempotent scripts so a kill-and-rerun leaves the system in a clean state.
- The reconciler stops **before** starting the next action after any killed/completed abort and unwinds normally.
- The apply lock is released via its normal RAII drop (the guard drops as `cfgd apply` returns, *before* the process exits), so a subsequent `cfgd apply` runs immediately (no stuck lock).
- The run is journaled with status `Aborted` (visible in `cfgd status` / `cfgd log`), distinct from `success` / `partial` / `failed`.
- The process exits with the signal-conventional code: **130** for SIGINT, **143** for SIGTERM (128 + signal number).
- `cfgd init --install-daemon` skips the daemon install after a stopped apply and says so.
- `cfgd module create --apply -o json` reports `"applied": false` for a stopped apply. The module it created stays.

**Second signal force-quits.** A second `SIGINT`/`SIGTERM` while the first abort is being processed takes the OS default disposition (immediate termination), so a user hammering Ctrl-C is never stuck waiting on cleanup. Because cfgd now responds to the first signal immediately (scripts are killed at once), the second signal is rarely needed.

The reported "{applied} of {total}" count is **filter-aware**: under `--phase` / `--skip` / `--only` / `--skip-scripts`, `total` is the number of actions actually in scope for the run, not the whole plan. A one-line message is printed, and `cfgd apply -o json` carries a structured payload:

```console
$ cfgd apply --yes            # Ctrl-C pressed during the package install
Apply
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  abortdemo
  Phases   Bootstrap, Packages, Files
  Actions  3 planned

Phase: Bootstrap
  cfgd:managers
    ✓ refresh slowbox index

Phase: Packages
  profile:abortdemo
    ✓ slowbox install epsilon (6.0s)

⚠ apply aborted by signal — 2 of 3 actions applied; no partial writes
→ Run `cfgd apply` again to converge
◉ 1 action not attempted (6.0s wall)
$ echo $?
130
```

The in-flight install finished; the `Files` action after it was never dispatched, so its
phase never opened. The same run under `-o json` carries the counts as a payload:

```console
$ cfgd apply --yes -o json   # same run, interrupted the same way
{
  "aborted": true,
  "applied": 2,
  "failed": 0,
  "signal": "SIGINT",
  "total": 3
}
```

A signal reaches the child process too, so an install that was in flight can die with
the run rather than merely stopping before it. That action is a failure, and both
surfaces say so (the closing line gains `, 1 failed` and the payload's `failed` count
rises), so `total - applied` is never read as "never started".

Already-applied actions are real and recorded; rerun `cfgd apply` to converge the rest. On Windows, cooperative abort is not available and Ctrl-C falls back to the OS default disposition.

## Path Safety

cfgd validates all file paths to prevent directory traversal and symlink attacks:

- **Source path validation**: relative source paths are checked to ensure they do not escape the config directory via `../`
- **Traversal rejection**: paths containing `..` components are rejected before canonicalization
- **Symlink skip in source scan**: symlinks in source directories are skipped during scanning to prevent symlink attacks and infinite loops
- **Source limits**: what a config source delivers is written only inside the source's `allowedTargetPaths`, when it lists any. Symlinks are resolved first, so a target that a link leads outside the list is refused before every write, by `cfgd apply` and the daemon alike
- **Source limits on a rollback or removal**: a file whose path now leads outside the list through a link is left in place and named
- **TOCTOU mitigation**: source content is hashed during planning and verified at apply time; if the source changed between plan and apply, the action is aborted

## Daemon Drift Policy

The daemon's reconciliation behavior is controlled by `driftPolicy` in the reconcile config:

```yaml
spec:
  daemon:
    reconcile:
      driftPolicy: NotifyOnly  # Auto | NotifyOnly | Prompt
```

- **NotifyOnly** (default): detects drift, sends notification, records events, but does NOT automatically apply. Run `cfgd apply` manually.
- **Auto**: applies drift corrections automatically (you must opt in)
- **Prompt**: accepted, but the daemon has no terminal to prompt at, so it behaves as `NotifyOnly` there

## Module Removal Cleanup

When a module is removed from a profile via `cfgd profile update --module -<name>`, cfgd:

1. Queries the file manifest to find all files the module deployed
2. Leaves in place, and names, each file changed since cfgd deployed it and each file another module or the profile declares
3. Lists the other files and prompts for confirmation
4. For each of them: puts back what cfgd last replaced at that path, or removes a file cfgd created
5. Leaves in place, and names, each file whose original cfgd no longer has a record of and each file of yours inside a directory it copied
6. Cleans up the module's state and manifest entries

`--yes` answers the prompt and does not reach the files left in place. When the remaining config does not resolve, every file stays and a warning says so.

## Files Taken Out of the Config

cfgd tracks the files it deploys. When an entry leaves the `files:` list of a profile or a module, or a module leaves the `modules:` list of a profile and nothing else needs it, the next full `cfgd apply`, and the daemon where it applies changes, takes the file back the way a module removal does:

- A file cfgd created and nobody changed is deleted. One that replaced a file of yours is put back as it was.
- A file edited since cfgd deployed it stays in place, and the plan names it.
- A file cfgd patched gets the content back that it had before the patch.
- A file cfgd has no record of delivering stays in place, and each plan and apply names it until it is gone or declared again.
- In a directory cfgd copied, cfgd's own files go and yours stay.
- A target another part of the config still declares (a profile, a module, a secret or a source) stays deployed.
- A source or module this run could not load keeps its files.

`cfgd plan` lists each removal first. cfgd forgets a removed or edited file with that apply, so an edited one is yours from then on, and `cfgd rollback` undoes the removal. A scoped run (`--module`, `--phase`, `--only`, `--skip`, `--skip-scripts`) sees part of the config and takes nothing back.

A module that leaves every list by hand also gives up its `modules.lock` entry, once none of its files is on record: the next full `cfgd apply` or `cfgd init --apply` removes the entry and says so. The entry stays, with the reason named, while something else needs the module (see [`cfgd profile update`](cli-reference.md#cfgd-profile-update-name)) or a `.cfgd-backup` copy of a file it replaced has not been put back; each later full apply looks again. The daemon takes the files back and leaves the entry to the next `cfgd apply`.

```
◉ Removed 'tmux' from modules.lock
```

```yaml
# before: ~/.vimrc is deployed by cfgd
files:
  managed:
    - {source: files/vimrc, target: ~/.vimrc}
    - {source: files/gitconfig, target: ~/.gitconfig}
```
```yaml
# after: drop vimrc, then `cfgd apply` removes ~/.vimrc or puts back the one it replaced
files:
  managed:
    - {source: files/gitconfig, target: ~/.gitconfig}
```

## System Configurator Safety

### Environment Variables

Managed environment blocks use explicit `# BEGIN cfgd managed block` / `# END cfgd managed block` markers (backwards-compatible with older `# Managed by cfgd` format). Shell values are properly escaped using single quotes for metacharacters.

### Service Configs (containerd, kubelet)

Before writing config and restarting a service:

1. Serialized config is re-parsed to validate syntax
2. Existing config is backed up via `capture_file_state`
3. Config is written atomically
4. Service is restarted
5. If restart fails: backup is restored, service restarted again, error returned

### Plist Generation

All values interpolated into macOS plist XML are XML-escaped to prevent injection.
