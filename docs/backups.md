# Declarative Backups

`spec.backups[]` declares snapshots of a file or directory that cfgd takes on your behalf,
retaining the newest N and pruning the rest. It is the "keep a copy of my app's data before I
touch it" surface, distinct from the automatic pre-overwrite `file_backups` that power
`cfgd rollback` (see [File Safety](safety.md#file-backups)).

| | `spec.backups[]` (this document) | Pre-overwrite backups |
|---|---|---|
| Declared by | you, in a profile | nobody — automatic |
| Covers | any file or directory on the machine | only files cfgd is about to write |
| Stored | on the filesystem, under `destination` | inline in the state DB |
| Retained | newest `retention` per backup | last 10 applies; what cfgd last replaced of yours, for as long as cfgd manages the path |
| Restored by | `cfgd backup restore` | `cfgd rollback` |

![declare, snapshot, tamper, restore](../demo/cfgd-backup.gif)
A snapshot taken with `cfgd backup run`, a file broken from outside cfgd, and `cfgd backup
restore` putting it back.

## Quick Start

```yaml
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: workstation
spec:
  backups:
    - name: notes-db
      source: ~/.local/share/notes/notes.db
      retention: 7
      preBackup:
        - sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)"
      postBackup:
        - sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"
```

That declaration snapshots `notes.db` into `<state_dir>/backups/notes-db/` as
`notes.db.20260813T061306Z`, keeps the newest 7, and folds the write-ahead log into the database
before the copy so the snapshot is a consistent point in time rather than half of one.

## CLI

A schedule-less backup (no `schedule`) also runs automatically during `cfgd apply`: once the plan
is confirmed and before the first phase changes anything, so the snapshot holds the contents the
apply is about to replace. That covers every command that applies:

- `cfgd apply`, with `--plan <file>` and with `--module <name>` too
- `cfgd module create --apply`
- `cfgd init` with `--apply`, `--apply-profile` or `--apply-module`
- a daemon tick that applies drift under `driftPolicy: Auto`, a tick scoped to one module included

A run that applies modules alone leaves the rest of the active profile out and still takes every
schedule-less backup that profile declares. With no profile selected there is nothing to back up,
and a selected profile or a config file that does not load is named in a warning before the run
goes on.

A `--dry-run`, a declined confirmation and a tick that applies nothing take no snapshot; the plan
preview lists the units above its phases. A scheduled backup runs on its own timer in the
[daemon](#daemon-scheduling), or on demand via `cfgd backup run`.

A source that has not changed since its newest snapshot, or since cfgd wrote it, is not copied again; see
[Unchanged sources](#unchanged-sources). A source that does not exist yet, because this apply is
what creates it, has nothing to back up and leaves the apply's result alone.

Each schedule-less backup runs independently, ahead of the apply. A unit that fails to complete (a
source that cannot be read, a hook errored, or a state-store write failure) is reported as a
`✗`/`Warn` status and counted against the exit code, but does **not** abort the remaining backups
or the apply that follows them.
A failed or unclean unit downgrades the apply's overall status from `success` to `partial`, which
exits nonzero (code `7`) the same way a failed reconciler action would; see
[Exit Codes](cli-reference.md#exit-codes).

An apply that ends on an error after its backups ran still reports them: their rows are on screen
above the error, `-o json` lists them under `backups` in the error object, and the daemon logs one
line for each.

A backup run is a run like any other: a `Backup` header, one `backup:<name>` group per unit, and a
rollup. The groups sit directly under the header (the run has no other phase to tell them apart
from; inside `cfgd apply` the same groups render under a `Backups` phase ahead of `Packages` and
`Files`). Each unit's group carries one line per `preBackup` / `postBackup` hook and one for the
snapshot itself, so the rollup's counts are the lines on screen.

```console
$ cfgd backup run
Backup
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Modules  notes, shell
  Actions  4 planned

backup:notes-db
  ◐ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)"
    0|0|0
  ✓ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)" (0.1s)
  ◐ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"
    ok
  ✓ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"             (0.1s)
  ✓ snapshot notes.db.20260813T061306Z                                                 — 8.0 KB
backup:journal
  ✓ snapshot journal.20260813T061306Z                                                  — 24 B

✓ Backup complete — 4 actions succeeded (0.2s wall)

$ cfgd backup run missing-name
✗ Backup 'missing-name' not found

→ valid backups: notes-db, journal

$ cfgd backup list
Backups
Name      Source                         Schedule   Schedule Owner  Retention  Snapshots  Status   Last Run  Next Run
─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
notes-db  ~/.local/share/notes/notes.db  -          cluster         7          1          Success  just now  -
journal   ~/Documents/journal            0 3 * * *  local           3          1          Success  just now  in 22h

$ cfgd --output json backup run notes-db
[
  {
    "clean": true,
    "destinationPath": "/home/me/.local/state/cfgd/backups/notes-db/notes.db.20260813T061322Z",
    "name": "notes-db",
    "status": "success"
  }
]

$ cfgd --output json backup run missing-name
{
  "error": "not_found",
  "hint": "valid backups: notes-db, journal",
  "name": "missing-name"
}

$ cfgd backup rollback
Rollback Copies
Name      Copy                                       Created  Size  
────────────────────────────────────────────────────────────────────
notes-db  ~/.local/share/notes/notes.db.cfgd-backup  6h ago   8.0 KB
```

`cfgd backup run [name]` runs every declared backup when `name` is omitted, or the named one.
An unknown name is a typed error (exit code `6`, see [Exit Codes](cli-reference.md#exit-codes))
that lists every valid name: in human mode as a `→` hint line below the failure, in `-o json`
as the payload's `hint` field. That line is a refusal's remediation, so
it renders whatever `spec.output.usageHints` says. A run whose snapshot did not complete
cleanly (see [Run Semantics](#run-semantics)) also exits nonzero, so a script can detect it
without parsing output.

`cfgd backup list [name]` (alias `ls`) shows every declared backup (or the named one), how
many snapshots it currently holds (`snapshots` in `-o json`), its last recorded run, and when the
daemon's timer will next fire it (`nextRunAt` in `-o json`). Every backup command honors the global
`-o`/`--output` flag for `json`/`yaml`/`jsonpath`/`template` consumers. The Snapshots column reads
`-` when the state store could not be opened, the same degradation the Status and Last Run
columns take: an unknown count is not a count of zero.

`Status` and `Last Run` are two columns, the way `source list` splits them: the verdict is
tinted by what it says, and the age beside it answers how stale the unit is. `Next Run`
counts forward the same way, reading `due now` once the next due instant has passed. All three
read as relative time on purpose: `-o json` keeps the exact instants in `lastRunAt` and
`nextRunAt`.

The count is the unit's own snapshots only. The safety copy [`cfgd backup restore`](#restoring)
takes of what it overwrites is a sidecar beside the source, not a snapshot in the destination, so
it is not in this count, not in `--snapshots`, not subject to `retention`, and never the unit's
Last Run: restore a unit at noon and an hourly schedule still fires on the last real run's clock.

`cfgd backup list <name> --snapshots` switches the view from the backup to its snapshots, the
ones [`cfgd backup restore`](#restoring) can put back:

```console
$ cfgd backup list notes-db --snapshots
Snapshots: notes-db

Snapshot                   Created  Size
────────────────────────────────────────
notes.db.20260813T061321Z  4h ago   8.0 KB
notes.db.20260813T061306Z  4h ago   8.0 KB

$ cfgd --output json backup list notes-db --snapshots
[
  {
    "created": "2026-08-13T06:13:21Z",
    "name": "notes.db.20260813T061321Z",
    "sizeBytes": 8192
  }
]
```

`name` is the snapshot's path **relative to the backup's `destination`**, so a nested
`namePattern` lists `daily/notes.db.20260813T061322Z`: the exact string `restore --at` accepts.
`Created` is the age of the run that wrote it, on the same scale as `backup list`'s Last Run
column; `-o json`'s `created` keeps the ISO 8601 UTC instant. The `Size` column uses the same `1.2 MB` / `4.0 KB` / `12 B`
scale `cfgd upgrade` prints; `-o json` reports raw bytes in `sizeBytes` and leaves formatting
to you.

The list comes from the recorded runs, not a directory glob, so it agrees with what
[retention](#retention) prunes. Two records never appear: one whose path is not inside the
backup's current `destination` (the same gate pruning uses), and one whose payload is no
longer on disk. A snapshot you could not restore is not listed as one.

`--snapshots` requires a backup name; a bare `cfgd backup list --snapshots` is a usage error.

`cfgd backup gc [name]` removes the snapshots a `destination:` change stranded; see
[Garbage collection](#garbage-collection). The `Orphaned` column appears in `backup list` only on a
machine that has some, and `-o json` carries the count as `orphaned` either way.

**Next Run** is computed the same way the daemon seeds its timer, from the unit's `schedule` and
its last recorded `finished_at` (see [`schedule`](#schedule)), so the listed time is the one the
timer will actually use. A schedule-less unit shows `-` (`nextRunAt` omitted from the JSON
payload): it runs ahead of an apply, on no clock of its own. An overdue interval unit shows a
time at or before now; the daemon fires it as soon as it comes back. Reading it does not require
a running daemon; without one, it is what the timer *would* be armed to.

## Field Reference

The authoritative table lives in the [Profile spec](spec/profile.md#specbackups). The semantics
each field implies are below.

### `source`

A file or a directory. A leading `~` expands to the home directory.

- **File source** → the snapshot is a file at `<destination>/<rendered-name>`.
- **Directory source** → the snapshot is a directory at `<destination>/<rendered-name>/`, copied
  recursively. Symlinks inside the tree are **skipped**, so a snapshot can never follow a link out
  of the source tree.

A source that does not exist is a failed run when you ask for the backup (`cfgd backup run`) or its
`schedule` fires. Ahead of an apply it is reported as nothing to back up and is not a failure,
since the apply may be what creates it: the unit's `preBackup` hooks still run and may create the
source, and a hook that fails over a source that is not there fails nothing. A source that exists
and cannot be read (a permission refusal, a link that leads nowhere) is a failed run everywhere.

The source's filename is what the default `namePattern` interpolates as `{filename}`, so a legal
Unix filename containing `:` (`~/notes:2026.md`) renders a snapshot name cfgd refuses: `:` is a
drive and data-stream separator on Windows, and snapshot names must be valid on every platform.
cfgd does not rewrite the character; give the backup an explicit `namePattern` that leaves
`{filename}` out:

```yaml
- name: notes
  source: ~/notes:2026.md
  namePattern: "notes.{timestamp}"   # default would render "notes:2026.md.{timestamp}"
```

### `destination`

Where snapshots are written. Defaults to `<state_dir>/backups/<name>/`; see
[configuration.md](configuration.md#file-locations) for where the state dir lands on each
platform. Set it explicitly to put snapshots on another disk:

```yaml
backups:
  - name: photos
    source: ~/Pictures
    destination: /mnt/nas/backups/photos
```

Snapshot payloads never go into the state database, and there is no size cap.

**The destination must live outside the source.** A destination inside the source tree would make
each snapshot part of the next one, without end, so cfgd rejects it before copying anything:

```yaml
# rejected: every snapshot would be copied into the following snapshot
- name: photos
  source: ~/Pictures
  destination: ~/Pictures/backups
```

A `namePattern` that renders to the source's own path is rejected for the same reason: taking the
snapshot would destroy the data being backed up.

The check resolves symlinks on both sides, so a destination that only *looks* separate is caught
too:

```yaml
# also rejected: ~/link is a symlink to ~/Pictures, so the destination is
# physically inside the source even though the two paths share no prefix
- name: photos
  source: ~/Pictures
  destination: ~/link/backups
```

### Permissions

On Unix, snapshots carry the source's modes: file modes come across with the copy, and each copied
directory is set to the mode of the directory it came from, so a `0700` tree does not land as a
`0755` one. Windows has no mode bits; a snapshot there inherits the destination's ACL.

The **default** destination (`<state_dir>/backups/<name>/`) is additionally closed to other
users (mode `0700` on Unix, an access list of its own on Windows), because cfgd owns it and it may
hold a copy of something like `~/.ssh`. An **explicit** `destination:` is your directory and keeps
whatever permissions you gave it; set them yourself if the source is sensitive.

### `namePattern`

The filename each snapshot gets, defaulting to `{filename}.{timestamp}`.

| Variable | Expands to |
|---|---|
| `{name}` | the backup's `name` |
| `{filename}` | the final component of `source` |
| `{timestamp}` | UTC in `%Y%m%dT%H%M%SZ` form, e.g. `20260801T031500Z` |

```yaml
namePattern: "{name}-{timestamp}.snap"   # notes-db-20260813T061306Z.snap
namePattern: "daily/{filename}"          # nests snapshots in a subdirectory
```

An unknown `{var}` is rejected when the config is parsed. At run time the rendered value must be a
relative path whose every segment names something: an empty string, a rooted path (`/daily`,
`C:/daily`, `C:daily`, `\\server\share`), an empty segment (`a//b`, `daily/`), a `:` anywhere (a
drive or NTFS data-stream separator), and `.` or `..` segments are all rejected. Windows shapes are
rejected on Linux and macOS too, so a pattern is valid on every host or on none. A snapshot always
lands inside `destination`, and a pattern can never resolve to a directory that already exists and
holds other snapshots.

Pruning removes intermediate directories a nested pattern created once they hold nothing else.

Two runs that render the same name (a pattern with no `{timestamp}`, or two runs inside one
second) take **distinct** names: cfgd appends `-1`, `-2`, and so on until the path is free.

```console
$ cfgd backup list journal --snapshots
Snapshots: journal

Snapshot                    Created  Size
─────────────────────────────────────────
journal.20260813T061710Z-1  4h ago   24 B
journal.20260813T061710Z    4h ago   24 B
journal.20260813T061547Z    4h ago   24 B
```

Nothing is overwritten: each recorded run owns exactly one payload, and both count against
`retention` normally.

### `retention`

How many snapshots to keep. Default 10, minimum 1.

| Rule | Behavior |
|---|---|
| What pruning walks | the recorded runs, not a filename glob; deletes both the artifact on disk and its record |
| Counted per outcome | the newest `retention` runs that produced a snapshot are kept, and independently the newest `retention` that did not; a run of failures never deletes a good snapshot |
| Paths outside `destination` | a record naming a path outside the backup's current `destination` (you changed `destination:` between runs, or the state database was edited) is re-classified `Orphaned` and kept: the path itself is left untouched, the record consumes no retention slot, and it is no longer offered as a restorable snapshot. [`cfgd backup gc`](#garbage-collection) is what removes both. Every run that takes a snapshot re-judges every record, so a `destination:` pointed back at a path it held before takes those records back |

### `schedule`

Setting `schedule` hands the backup to the [daemon's timers](#daemon-scheduling) and takes it
out of apply.

| Form | Example | Meaning |
|---|---|---|
| Duration | `6h`, `30m`, `1d` | a plain period between runs, measured from the last recorded run; no wall-clock alignment |
| Cron, 5-field | `0 3 * * *` | machine-**local** timezone, same as a crontab entry: 3am where the machine sits, not 3am UTC |
| Cron, 6-field | `30 0 3 * * *` | leading seconds field |
| Omitted | — | the backup runs on every `cfgd apply`, before it changes anything, and copies the source when it holds anything the newest snapshot does not and cfgd did not write there; see [Unchanged sources](#unchanged-sources) |

A cron weekday name (`mon`) is accepted only in the weekday field and a month name (`jan`) only
in the month field, so `0 0 * * jan` is refused. In the weekday field `L` must follow a weekday
(`5L`, the last Friday); a bare `L` there is refused. The weekday range `SUN-SUN` means Sundays
only.

A duration is measured from the unit's **last recorded run**, not from the daemon's start, so it
survives restarts: a `schedule: 1d` backup on a laptop rebooted every morning still fires once a
day, and a unit whose period elapsed while the machine was off runs shortly after the daemon
comes back. With no recorded run yet, the first fire is one full period out. Use cron when the
run has to land at a particular time of day.

```yaml
backups:
  - name: notes-db
    source: ~/.local/share/notes/notes.db
    schedule: "0 3 * * *"    # 3am local, daily
  - name: scratch
    source: ~/scratch
    schedule: 6h             # every six hours, measured from the last run
  - name: pre-apply
    source: ~/.ssh
                             # no schedule → runs at the start of `cfgd apply`
```

### `scheduleOwner`

Which layer owns the unit's schedule. `Cluster` (the default) leaves the unit open to the
cluster's [`BackupPolicy`](backup-policy.md), which may set or replace its `schedule` and
`retention`; `Local` pins the unit to this machine, so the policy still reports the unit but
projects no schedule onto it.

`cfgd backup list`'s `Schedule Owner` column names one of three words. `projected` says a cluster
policy answered and the unit now runs on the cadence that answer carried; `cluster` says the unit
is open to a policy that has replaced nothing, so its own declaration still runs; `local` says the
unit is pinned to this machine. The `Schedule` and `Retention` cells beside it read the projected
values, and `-o json` keeps both sets: `schedule` / `retention` are what the profile declared,
`effectiveSchedule` / `effectiveRetention` what the cluster projected.

```console
$ cfgd backup list
Backups
Name      Source                         Schedule   Schedule Owner  Retention  Snapshots  Status   Last Run  Next Run
─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
notes-db  ~/.local/share/notes/notes.db  0 4 * * *  projected       30         1          Success  just now  in 6h
journal   ~/Documents/journal            0 3 * * *  local           3          1          Success  just now  in 5h
```

`notes-db` declared no schedule and left `scheduleOwner` at its `Cluster` default, so the policy's
`0 4 * * *` and its retention of 30 are what runs. `journal` is pinned `Local`, so the same policy
reports it and projects nothing onto it, and the `0 3 * * *` the profile declared still runs.

```yaml
backups:
  - name: notes-db
    source: ~/.local/share/notes/notes.db
    schedule: "0 12 * * *"   # noon local, while the laptop is awake
    scheduleOwner: Local     # a fleet policy's 3am window would never fire here
```

A fleet-wide `0 3 * * *` is written for machines that are on at 3am. A laptop that is asleep
then would take the policy's window, miss every run, and report a unit that never fires; pinning
the unit `Local` keeps the schedule the person at the keyboard chose.

### `preBackup` / `postBackup`

Hooks in the same shape as [`spec.scripts`](lifecycle-scripts.md) entries: `run`, `shell`,
`timeout`, `workdir`, `onlyIf`, `unless`, `creates`, `continueOnError` all apply. Relative script
paths resolve against the config directory, and hooks see the usual metadata:

| Variable | Value |
|---|---|
| `CFGD_CONFIG_DIR` | the config directory |
| `CFGD_PROFILE` | the profile the run selected (from `--profile`, `CFGD_PROFILE`, the `spec.hostProfiles` entry or `spec.profile`) |
| `CFGD_CONTEXT` | `apply` or `reconcile` |
| `CFGD_PHASE` | `preBackup` or `postBackup` |
| `CFGD_OPERATION` | `backup`, `restore` or `rollback` |

One hook list serves every direction. `CFGD_PHASE` holds the name of the list, which is the same in every direction; `CFGD_OPERATION` names the direction (a
`preBackup` hook runs before a snapshot, before a [restore](#restoring) and before a [rollback](#rolling-back-a-restore)), so a hook that has to
quiesce for one and drop-and-recreate for the other branches on `CFGD_OPERATION`:

```yaml
preBackup:
  - run: |
      sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)"
      [ "$CFGD_OPERATION" = restore ] && rm -f ~/.local/share/notes/notes.db-wal
```

Snapshots do not pause a concurrently running `cfgd apply`: each file is copied atomically, but a
multi-file source captured while an apply is rewriting it can mix pre- and post-apply contents
across files. If a source needs a point-in-time-consistent snapshot, quiesce its writer in
`preBackup` and restart it in `postBackup`.

## Run Semantics

```
preBackup hooks
      │
      ├──fail──►  copy SKIPPED  ──┐
      │ ok                        │
      ▼                           │
copy source → destination/<rendered-name>   (atomic: temp + rename)
      │                           │
      ▼                           ▼
postBackup hooks     ← always attempted, on every path above
      │
      ▼
record the run  ──►  prune to `retention`

(source same as the newest snapshot: no copy, no prune; see Unchanged sources)
```

Three rules follow from that ordering:

1. **A `preBackup` failure skips the snapshot.** The hook exists to make the source consistent
   (stop the service, flush the buffer); if it failed, copying would produce a snapshot you
   cannot trust. The run is recorded as failed with no artifact.
2. **`postBackup` runs on every outcome that could need it**: after a good copy, after a failed
   copy, after a failed `preBackup`, and after `preBackup` hooks that left nothing new to copy. It
   is normally the counterpart that restarts whatever `preBackup` stopped, and a `preBackup` list
   that failed halfway is precisely when skipping it would leave the machine stopped with nothing
   to bring it back.
3. **A `postBackup` failure after a good copy leaves the run successful, with the failure
   recorded.** The snapshot is complete and restorable, so it stays retention-eligible. The
   failure is still surfaced: the run is not *clean*, and the command reporting it says so.

Every failure in a run reaches the record: a `preBackup`, copy, and `postBackup` failure in the
same run are joined with `; ` in the run's error.

Copies are atomic where the filesystem allows: a file streams into a sibling temp file that is
fsynced and renamed into place, and a directory is built under a `.<name>.partial` staging
directory published with a single rename. The destination directory is fsynced after the rename on
Unix, so a completed snapshot survives a power loss. An interrupted run never leaves a half-written
snapshot under a name a restore would trust.

Every run, success or failure, is recorded in the `backup_runs` table of the state database with
its source, destination, size, status, error, and start/finish timestamps. Of the runs that found
nothing to copy, only the latest is kept.

### Unchanged sources

When the source holds exactly what the unit's newest snapshot holds, the run takes no snapshot and
prunes nothing, so repeated applies and timer fires never push an older version out of `retention`
with copies of the same bytes. It succeeds with status `unchanged`, whether `cfgd backup run`, an
apply or a `schedule` started it.

The comparison covers file contents, the names in a directory and, on Unix, file and directory
modes. Symlinks inside a directory are left out of it, as they are of the snapshot.

Ahead of an apply, a file that still holds what cfgd last wrote there counts as unchanged too, once
the unit has a snapshot. When all of it comes from your config, cfgd can write it again, and a copy
of it would push the version the last apply replaced out of `retention`. A change made after cfgd's
write counts as yours, one a script makes later in the same apply included. A file you take out of
the config is copied by the next apply. This covers the files cfgd itself writes while your config
declares them: the files of a profile or a module, the env files, the files of your system settings
(`/etc/profile.d/cfgd-env.sh`, systemd units and the like), and each [secret](secrets.md) file whose
hash cfgd keeps.

A file holding content your config cannot write again counts as unchanged once a snapshot of the
unit holds that file, or holds the version cfgd changed. Until then the next apply copies it, so a
hand edit is always in a snapshot before cfgd passes the file over:

- files cfgd changes part of and does not also deploy: a file deployed with `strategy: Patch`, a
  file of yours that it patches inside a directory it copies, an rc file cfgd puts its line in,
  `/etc/environment`, the containerd and kubelet configuration, the settings of Windows Terminal
- files a `cfgd backup restore`, a `cfgd backup rollback` or a `cfgd rollback` put back
- the original cfgd puts back when a file leaves your config
- files cfgd itself writes when a command changes them: your config, profile and module documents,
  `sources.lock`, workflow files, agent skills and service units

```text
retention: 1, source: ~/.gitconfig (a file cfgd deploys)

you edit ~/.gitconfig
cfgd apply      snapshots your edit, then writes the declared content
cfgd apply      unchanged: the file holds what cfgd wrote
cfgd apply      unchanged
cfgd backup restore gitconfig      puts your edit back
```

In a directory source each file is compared on its own, so a file you change is snapshotted beside
the ones cfgd deployed, and a file cfgd does not manage is compared with the newest snapshot alone.
`cfgd backup run` and a `schedule` compare every file with the newest snapshot alone.

`preBackup` hooks run before the comparison, because a hook may be what writes the source: a
database dump, or the checkpoint above. `postBackup` then runs to undo what `preBackup` did. A unit
with no `preBackup` runs no hook when its source is unchanged.

**One run at a time per backup, enforced.** Each run takes an exclusive lock on its own unit
(`<state-dir>/locks/backup-<name>.lock`) for the whole run, hooks included; two interleaved runs
of one unit could otherwise record a torn snapshot as a success.

The lock is per unit, not global: different backups still run at the same time. It is held by
*every* surface with no opt-out, so a `cfgd backup run` you type while the daemon's timer for that
same unit is firing is refused rather than interleaved:

```console
$ cfgd backup run notes-db
Backup: notes-db
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Modules  notes, shell
  Source   ~/.local/share/notes/notes.db
  Actions  3 planned

backup:notes-db
  — snapshot                           — already running (pid 3349308)

— Backup did not run — 3 actions not attempted (<0.1s wall)
$ echo $?
1
```

Nothing the unit planned ran, so its items are `not attempted` rather than failed, and the
rollup says the run *did not run* rather than claiming it completed.

Every surface renders the collision as a **skip**, because the unit *is* being backed up, only
not by the caller. The exit code differs: `cfgd backup run` exits `1` (you asked for a run and
did not get one), while `cfgd apply` and the daemon's timer carry on unaffected. Under `-o json`
the unit appears in the payload with `"status": "skipped"`; the nonzero exit carries the
failure, not a second error object.

## Daemon scheduling

A backup with a `schedule` gets a timer in the [daemon](daemon.md) alongside the reconcile and sync
tasks. On a machine the operator manages, that schedule can come from the cluster instead: a
[`BackupPolicy`](backup-policy.md) sets the cadence of units the profile already defines, for
every unit not pinned with [`scheduleOwner: Local`](#scheduleowner). Nothing else changes: the
timer dispatches the same engine `cfgd backup run` does, so a scheduled run writes the same
`backup_runs` row, runs the same hooks, and prunes to the same
`retention`. Only `CFGD_CONTEXT` differs: `reconcile` for a daemon-driven run (a timer's, or the
one ahead of an automatic apply), `apply` for a CLI-driven one.

```console
$ cfgd daemon
09:00:00  INFO daemon: starting cfgd 0.9.0
09:00:00  INFO daemon: health endpoint at /home/me/.cache/cfgd/runtime/cfgd.sock
09:00:00  INFO daemon: running — reconcile every 300s, 2 scheduled backups
◉ Press Ctrl+C to stop

Backup
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Modules  notes, shell
  Trigger  schedule
  Actions  3 planned

backup:notes-db
  ◐ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)"
    0|0|0
  ✓ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)" (0.1s)
  ◐ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"
    ok
  ✓ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"             (0.1s)
  ✓ snapshot notes.db.20260813T061559Z                                                 — 8.0 KB

✓ Backup complete — 3 actions succeeded (0.2s wall)
09:05:01  INFO daemon: scheduled backup notes-db completed
```

A scheduled fire renders the same group a hand-run does, so the journal a background run leaves
behind is what you would have seen on the terminal. Each unit also gets one `tracing` line naming
its own outcome: `completed`, `unchanged since its newest snapshot or since cfgd wrote it`,
`completed with errors`, or `skipped — already running under <holder>`. A unit run ahead of an
automatic apply may also say `has nothing to back up: its source does not exist`.

Timer behaviour:

- **Only scheduled backups get timers.** A schedule-less entry runs ahead of an apply, `cfgd apply`'s
  or the daemon's own under `driftPolicy: Auto`, and is never installed as a timer.
- **The set reloads on `SIGHUP`.** Added, removed, and rescheduled units are picked up without a
  restart, and a unit whose schedule did not change keeps its pending deadline, so reloading does
  not restart the clock on a daily backup. The swap is all-or-nothing: a reload that cannot fully
  resolve the config keeps the schedules already running and retries on its own. See
  [Live config reload](daemon.md#live-config-reload-sighup) for the reload messages.
- **A degraded start is visible and temporary.** If sources cannot be composed at startup, the
  daemon installs the locally-declared backups rather than none, says so in the banner, holds
  their first fire back until it has re-resolved, and keeps retrying. If the profile itself will
  not resolve, no timers are installed, and the banner names that cause instead:

  ```console
  ✓ Intervals: reconcile=300s, backups=2 scheduled (source composition unavailable)
  ✓ Intervals: reconcile=300s, backups=0 scheduled (profile unresolved)
  ```

  Either way the daemon recovers on its own, with no restart and no manual `SIGHUP`, and reports
  the recovery. A partial recovery (the profile parses again but sources are still unavailable)
  keeps the qualifier rather than reporting an all-clear:

  ```console
  ✓ Backup schedules restored: 3 scheduled
  ⚠ Backup schedules restored: 3 scheduled (source composition unavailable)
  ```
- **A unit never overlaps itself.** A unit's next fire is not evaluated while its own run is in
  flight. Fires that elapse during a long run are **skipped**, not queued: cfgd logs how many were
  passed over and arms the next one from now, so a backup that consistently outruns its own
  schedule runs back-to-back rather than piling up.
- **A failed run does not stop the timer.** The failure is recorded like any other, reported on the
  daemon's output, and the unit is re-armed for its next fire.
- **Shutdown is not held hostage by a hook.** `SIGTERM` / Ctrl-C reaches an in-flight `preBackup`
  or `postBackup` hook, so a `systemctl stop cfgd` during a backup does not wait out the hook's
  own timeout.

## Garbage collection

Changing a unit's [`destination`](#destination) leaves its existing snapshots where they were
written. The next run of that unit notices: retention walks the recorded runs, finds rows naming a
path outside the destination now in force, and re-classifies each `Orphaned` rather than deleting
it. The row is the only proof the payload was ever cfgd's, so it is kept, and the run closes on the
command that reclaims the bytes.

```console
$ cfgd backup run notes-db
Backup: notes-db
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Source   ~/.local/share/notes/notes.db
  Actions  1 planned

backup:notes-db
  ✓ snapshot notes.db.20260908T141604Z — 55 B
  ⚠ Run `cfgd backup gc notes-db` to remove the snapshot left outside the destination ~/backups/notes by a destination change

✓ Backup complete — 1 action succeeded (<0.1s wall)

$ cfgd backup list
Backups
Name      Source                         Schedule Owner  Retention  Snapshots  Orphaned  Status   Last Run
──────────────────────────────────────────────────────────────────────────────────────────────────────────
notes-db  ~/.local/share/notes/notes.db  cluster         7          1          1         Success  just now

$ cfgd backup gc
Collect
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Actions  1 planned

backup:notes-db
  ✓ remove notes.db.20260908T141604Z — 55 B, destination changed

✓ Collect complete — 1 action succeeded (<0.1s wall)

$ cfgd backup gc
Collect
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation

✓ Nothing to do — everything is up to date
```

`cfgd backup gc [name]` collects every declared unit when `name` is omitted, or the named one. It
is a run like any other: a `Collect` header, one `backup:<name>` group per unit that has something
to collect, and a rollup. For each orphaned record it removes the recorded path, then the record.

**What counts as an orphan:** a `backup_runs` record whose `destination_path` is not inside the
unit's `destination` as currently declared. That is the same containment gate retention prunes by
([`is_snapshot_within`](#retention)), so the two can never disagree about which snapshots are the
unit's own. Every run re-judges every record against the destination in force at that moment, and
writes the verdict both ways: point `destination` back at a path it held before and the next run of
that unit marks those records `Success` again, which puts their snapshots back in
`cfgd backup list <name> --snapshots`, back under retention, and out of reach of
`cfgd backup gc`.

**What is never touched:** anything the state store did not record. Nothing here lists a directory,
so a file you put in an old destination by hand is not cfgd's to find and not cfgd's to delete, and
an old destination left holding only strangers' files is left standing. A record whose payload
is already gone settles as a `∅` skipped row: the record is dropped, but nothing on the machine
changed. A removal that fails is a `✗` row carrying the I/O error, and its record stays, so the
next `cfgd backup gc` retries it.

**A `namePattern` change orphans nothing.** Retention counts records, not filenames: a snapshot
written under the old pattern is still inside the destination, still restorable, and still one of
the newest `retention` the unit keeps. It ages out through retention like any other.

An orphaned record is not a restorable snapshot. It is absent from `cfgd backup list <name>
--snapshots`, and `cfgd backup restore` and `cfgd backup rollback` cannot select it.

`cfgd backup gc` exits `0` when everything it set out to collect was collected (including a run
with nothing to collect), and `1` when a payload could not be removed, so a script can tell
"nothing left to collect" from "cfgd could not collect it". A unit whose recorded history cfgd
could not read at all is the third case and exits `1` too: it renders a `✗` row naming the unit and
the store's own reason, counts as a failure in the rollup, and is listed under `unreadable` in
`-o json`. Nothing can say what such a unit still holds, so the run never claims there was nothing
left to collect. `-o json` reports each record under `collected`, `skipped` or `failed`:

```json
{
  "collected": [
    {
      "name": "notes-db",
      "path": "/home/me/backups/notes-old/notes.db.20260908T141604Z",
      "sizeBytes": 55
    }
  ],
  "failed": [],
  "skipped": []
}
```

## Restoring

`cfgd backup restore <name>` puts a snapshot back where it came from. With no `--at` it picks the
**newest** snapshot. On a terminal it asks first, naming the snapshot and the path it is about to
overwrite:

```
? Restore 'notes-db' from snapshot notes.db.20260813T061322Z into
  ~/.local/share/notes/notes.db? (y/N)
```

`--yes` answers it up front, which is the form that fits in a script:

```console
$ cfgd backup restore notes-db --yes
Restore: notes-db
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Modules  notes, shell
  Source   ~/.local/share/notes/notes.db
  Actions  1 planned

◐ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)"
  0|0|0
✓ preBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA wal_checkpoint(TRUNCATE)" (0.1s)
◐ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check"
  ok
✓ postBackup: sqlite3 ~/.local/share/notes/notes.db "PRAGMA quick_check" (0.1s)

backup:notes-db
  ✓ restore ~/.local/share/notes/notes.db from notes.db.20260813T061333Z — 8.0 KB
  ◉ Previous contents backed up to ~/.local/share/notes/notes.db.cfgd-backup; put them back with `cfgd backup rollback notes-db`

✓ Restore complete — 1 action succeeded (0.3s wall)
```

```bash
cfgd backup restore notes-db                                  # newest snapshot
cfgd backup restore notes-db --at 20260730T120000Z            # by the timestamp portion
cfgd backup restore notes-db --at notes.db.20260730T120000Z   # or the full snapshot name
cfgd backup restore notes-db --to /tmp/notes.db --yes         # somewhere else, no prompt
```

`--to` redirects where the snapshot lands, and names the restored file or directory itself: the
snapshot of a file is written to `/tmp/notes.db`, and a `--to` that is an existing directory is
[refused](#what-a-restore-refuses). A path outside the backup's source leaves the live
source untouched and takes no safety copy; a path at or inside the source is a restore-to-source
in all but spelling, and behaves like one.

`--at` matches the full snapshot name first, then any snapshot name **containing** the value,
which is what lets a bare timestamp reach `notes.db.20260730T120000Z` without you knowing the
unit's `namePattern`. A value matching more than one snapshot is refused rather than resolved to
the newest match: a restore overwrites live data, so an ambiguous selection is never guessed at.
An unknown value lists every available snapshot and exits `6`, the same treatment an unknown
backup name gets.

**Confirmation is required.** `--yes` (or `CFGD_YES=1`) skips the prompt. Where cfgd *cannot*
prompt (piped stdin, a CI runner, or `-o json`), a restore without `--yes` is an **error**, not a
silent "aborted": you asked for a restore and did not get one.

### What a restore does

```
acquire the unit's lock, re-resolve the selected snapshot under it
      │
      ▼
stage the selected snapshot into a temp dir beside the target
      │                                  (beside the source for a target inside it)
      │
      ▼
preBackup hooks                          (CFGD_OPERATION=restore)
      │
      ├──fail──►  safety copy + overlay SKIPPED──────┐
      │ ok                                           │
      ▼                                              │
safety copy of the CURRENT target        (skipped when the target is not the source,
      │                                   or the source is gone; no hooks of its own)
      ▼                                              │
overlay the staged snapshot onto the target          │
      │                                              │
      ▼                                              ▼
postBackup hooks     ← always attempted, on every path above
      │
      ▼
staging removed      ← on every path, success or failure
```

- **Overlay, not mirror.** Every file the snapshot holds overwrites its counterpart; files present
  only in the target are **left alone**, so a restore never deletes a *name* the snapshot does not
  contain. Use `--to` and copy by hand if you want an exact mirror.
- **A name the snapshot owns is taken back, whatever occupies it.** If the snapshot holds a file at
  a name the target now holds as a directory (or a symlink), that directory is **removed**, with
  everything under it, and replaced by the snapshot's file. It is inside the restore target, so
  the safety copy captured it and is the recovery.
  The kind check in [What a restore refuses](#what-a-restore-refuses) guards the **top-level**
  target only; nested kind swaps are resolved in the snapshot's favour rather than refused, because
  a restore that stops halfway through a tree is worse than one that completes.
- **File modes come across** on Unix, the same way the backup carried them in. Snapshots hold no
  symlinks by construction (the writer skips them), so a link living in the target at a name the
  snapshot does **not** own survives untouched. A link sitting at a name the snapshot **does** own
  is **removed and replaced** by the snapshot's own file or directory, never written through.
  Following it would truncate a file, or populate a whole tree, outside the restore target and
  outside what the safety copy captured.
- **The overlay is not atomic as a whole.** Each file is replaced atomically (temp file + rename),
  but a directory restore interrupted halfway leaves the target part old and part new. The safety
  copy is what recovers it; a single-file backup has no such window.
- **The safety copy is a sidecar, not a snapshot.** It is the same `<path>.cfgd-backup` copy cfgd
  leaves beside any file it displaces (see [Safety](safety.md)): written beside the **source**, never
  into the unit's `destination`, so it is not in `backup list`'s count, not in `--snapshots`, not
  subject to `retention`, and not a `backup_runs` row. `backup list` never reports it as the unit's
  **Last Run**, and the daemon never re-anchors **Next Run** on it, so restoring a unit does not push
  its schedule out. Its path is reported as `safetyCopy` in `-o json` and as a `◉` note row in
  human output, worded the way an adoption row words the same copy: `Previous contents backed up to
  <path>`, or `Previous contents already backed up at <path>` when a sidecar already holding exactly
  the current bytes was reused (`safetyCopyReused` in `-o json`). A note row is a row the run
  leaves under its owner, so `spec.output.usageHints` cannot take it away. A sidecar holding different bytes is kept and the new copy lands at a stamped
  `<path>.cfgd-backup.<stamp>` name instead, so an older copy is never overwritten. If the copy
  cannot be written, the restore is **abandoned**: cfgd will not overwrite data whose current
  contents were not captured.
- **It is skipped on the target, not on the flag.** `--to` pointing back at the source, or at a
  path inside it, overwrites exactly what a plain restore would, so it still takes one. Only a
  target genuinely outside the source (or a source that does not exist yet) skips it.
- **The unit's `preBackup` / `postBackup` hooks run exactly once**, wrapped around the whole
  restore including the safety copy. The safety copy does not open a second envelope of its
  own: the unit declares one hook list, and running it twice around a source the restore has
  already quiesced breaks any hook that is not idempotent. Hooks see
  `CFGD_OPERATION=restore` to tell the two directions apart.
- **A `preBackup` failure skips the safety copy and the overlay**, exactly as it skips the
  snapshot during a run: the hook exists to quiesce the target, and neither snapshotting nor
  overwriting it after the hook failed is trustworthy. `postBackup` still runs.
- **One at a time.** A restore takes the same per-unit lock a run does, so it can never interleave
  with a scheduled fire or an apply of the same backup.

### What a restore refuses

| Refused | Why |
|---|---|
| a target inside the backup's `destination` | restoring there would overwrite the snapshot store |
| a **top-level** snapshot/target kind mismatch (file over directory, or the reverse) | publishing a file over a directory would delete the whole directory on the way to the rename. Nested names inside a directory overlay are replaced instead of refused — see above |
| a snapshot that vanished since it was listed | a concurrent prune, or a hand-deleted destination — re-checked *after* the lock is taken, so the window a confirmation prompt opens is covered |
| a failed safety copy | the current contents were not captured |

**Restores are not recorded.** The `backup_runs` table is the ledger retention walks, and a
restore produces no artifact for it to prune; the safety copy it takes is a sidecar beside the
source, outside the ledger too — the primary sidecar (the first displacement, never pruned) plus
at most one stamped copy (the newest displacement) survive, and the newest is what
[`cfgd backup rollback`](#rolling-back-a-restore) puts back, never `spec.backups[].retention`.
`cfgd rollback` covers cfgd's own file writes and is unrelated to both.

### Rolling back a restore

Every time cfgd displaces a file it copies the current contents aside first, as the
`<path>.cfgd-backup` sidecar beside them — a restore leaves one before it overlays, and so does
`cfgd apply` when it adopts a file it did not write. `cfgd backup rollback` puts that copy back,
which is how a restore of the wrong snapshot is undone:

```console
$ cfgd backup rollback notes-db --yes
Rollback: notes-db
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  workstation
  Modules  notes, shell
  Source   ~/.local/share/notes/notes.db
  Actions  1 planned

backup:notes-db
  ✓ rollback ~/.local/share/notes/notes.db from notes.db.cfgd-backup — 8.0 KB
  ◉ Previous contents backed up to ~/.local/share/notes/notes.db.cfgd-backup.20260101T120000Z; put them back with `cfgd backup rollback notes-db`

✓ Rollback complete — 1 action succeeded (0.2s wall)

→ Run `cfgd backup run notes-db` to take a snapshot of what was just put back
```

With no name it lists what it could put back and leaves the machine alone:

```bash
cfgd backup rollback                     # what has a copy beside it
cfgd backup rollback notes-db            # put notes-db's copy back (asks first)
cfgd backup rollback notes-db --yes      # ...without the prompt
cfgd --output json backup rollback       # the same listing, as an array
```

The rollback runs through the same envelope a restore does: the unit's lock, its one
`preBackup` / `postBackup` hook list (with `CFGD_OPERATION=rollback`), the same confirmation, and
the same safety copy. The contents the rollback displaces are copied aside as their own sidecar
first — regular files, directory structure and symlinks alike — so work written after the restore
is never lost and the rollback is itself reversible: rolling back twice returns the source to
where it started. A rollback whose safety copy fails is refused before anything is written, the
same row of [What a restore refuses](#what-a-restore-refuses) that governs a restore.

**The primary sidecar plus at most one stamped copy are retained per source.** The primary
`<source>.cfgd-backup` — the first displacement, from before cfgd ever touched the source — is
never pruned. When a later displacement writes a new stamped copy, the older stamped sidecars for
that path are pruned, so at most one stamped copy survives alongside the primary and a rollback
always undoes the *most recent* displacement. Only names cfgd itself would have written are
pruned; anything else beside the source is left alone — and the same rule decides what a rollback
will put back, so a file cfgd never wrote is never published over your live source either.

A unit with no copy beside its source is refused, exit `6`, pointed at the read-only surfaces
instead of the restore that would create one:

```console
$ cfgd backup rollback notes-db
✗ Backup 'notes-db' has no copy to roll back to

→ A copy is left beside a source by `cfgd backup restore <name>`, and by any file `cfgd apply` adopts; see `cfgd backup list notes-db` for its snapshots
```

### Restoring by hand

A snapshot is an ordinary file or directory, so nothing stops you from doing it yourself. That
is the right call when you want mirror semantics (`rsync --delete`) rather than an overlay:

```bash
# file snapshot
cp ~/.local/state/cfgd/backups/notes-db/notes.db.20260813T061306Z ~/.local/share/notes/notes.db

# directory snapshot
rsync -a --delete ~/.local/state/cfgd/backups/journal/journal.20260813T061306Z/ ~/Documents/journal/
```

## Limitations

- A missed **cron** occurrence is skipped, not caught up: a daemon that was stopped over a `0 3 * * *`
  fire takes the next 3am, not the one it slept through. (Interval schedules do resume from the last
  recorded run; see [`schedule`](#schedule).)
- Snapshots are full copies: no incremental, deduplicating, or compressed modes.
- Symlinks inside a directory source are skipped rather than recreated **in a snapshot**. On
  restore, a symlink occupying a name the snapshot owns is replaced by the snapshot's own entry.
  The `.cfgd-backup` sidecar is the other way round: it recreates them, because it is the copy
  [`cfgd backup rollback`](#rolling-back-a-restore) puts back and a link it dropped is one the
  overlay could never replace. A host that will not create symbolic links at all — Windows
  without Developer Mode or an elevated shell, where even a `mklink /J` junction reads back as a
  link — refuses the sidecar rather than dropping the entry, naming the link inside the source
  and how to grant the privilege.
- Neither a directory restore nor a directory rollback is atomic as a whole; see
  [What a restore does](#what-a-restore-does). A rollback interrupted partway leaves a mixed tree,
  and the complete pre-rollback contents are in the sidecar its own row names — run the verb again.
- Concurrent runs of one backup are refused, not queued: the second caller is told who holds the
  unit (see above).
- `cfgd backup restore` overlays; it never deletes a name the snapshot does not contain, but it
  does replace one it *does* contain, even when the target now holds a directory there. Restore
  with `--to` and mirror by hand when you need the target to match the snapshot exactly.
- `spec.backups[]` is available on the YAML/TOML profile path only; CRD parity is not implemented.
