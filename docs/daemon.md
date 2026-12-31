# Daemon

The daemon runs as a long-lived process that watches for drift and optionally auto-corrects it. For the complete daemon configuration field reference, see the [Config spec reference](spec/config.md#specdaemon).

## What It Does

1. **File watching**: uses the OS's file change notification system (inotify on Linux, FSEvents on macOS) to detect when managed files change. Rapid changes are batched (500ms window), so saving a file in your editor does not trigger three reconciles. A tick woken this way re-checks only the module whose file moved, so it dates that module's scope and leaves the machine-wide scan stamp for the interval tick (see [What dates a verdict](reconciliation.md#what-dates-a-verdict)).

2. **Reconciliation loop**: on a configurable interval (default 5 minutes), diffs the entire desired state against actual state and reports or fixes drift.

3. **Sync loop**: pulls from the git remote on interval. Optionally auto-commits and pushes local changes. When using [multi-source config](sources.md), syncs each source independently.

4. **Backup timers**: runs each `spec.backups[]` entry that declares a `schedule`, on its own interval or cron. An entry with no `schedule` is copied by the reconcile loop instead, just before it applies drift under `driftPolicy: Auto`, on a per-module tick as on a whole-profile one. See [Declarative Backups](backups.md#daemon-scheduling).

5. **Update check**: on a daily tick, runs the automatic cfgd update check (gated by `spec.update.interval`) under `spec.update.policy`, read from the config file on every tick so an edit takes effect without a restart. A foreground daemon started with `--update-policy` (or `CFGD_UPDATE_POLICY`) uses that posture instead for as long as it runs: `cfgd --update-policy manual daemon` never checks. An installed service carries neither the flag nor the installing shell's variable, so it follows the file (see [Service Management](#service-management)). See [Update behavior](configuration.md#update-behavior-specupdate).

![an edit committed on machine A landing on machine B through the daemon's sync and reconcile loops](../demo/cfgd-sync.gif)

## Architecture

```
                 ┌─────────────┐
                 │ daemon main │
                 └──────┬──────┘
        ┌──────────┬────┴─────────┬──────────────┐
┌───────▼──────┐ ┌─▼──────────┐ ┌─▼────────────┐ ┌▼───────────────┐
│ file watcher │ │ sync timer │ │ backup timers│ │ health API     │
└───────┬──────┘ └─┬──────────┘ └─┬────────────┘ │ (unix socket)  │
        └────┬─────┘              │              └────────────────┘
     ┌───────▼─────┐      ┌───────▼───────┐
     │ reconcile   │      │ backup engine │
     │ + notify    │      └───────────────┘
     └─────────────┘
```

The daemon runs as a single tokio async runtime. Shutdown is graceful via SIGTERM/SIGINT (Unix) or the Windows Service control manager stop signal (Windows).

The signal handlers are installed **before** the `daemon: running` line is logged: a supervisor that starts cfgd and signals it immediately gets the clean shutdown path, not an abrupt kill.

## Configuration

```yaml
spec:
  daemon:
    enabled: true
    reconcile:
      interval: 5m          # drift check interval
      onChange: true        # reconcile immediately on file change
    sync:
      autoPull: true        # pull from remote on interval
      autoPush: false       # auto-commit and push local changes
      interval: 5m           # sync interval
    notify:
      drift: true
      method: Desktop        # Desktop | Stdout | Webhook
      webhookUrl: https://hooks.example.com/cfgd
```

### Sharing one config repository

With `autoPull` and `autoPush` on, several machines can edit one repository. Each sync commits
what changed in the config directory, pulls, and pushes every commit the remote does not have,
including one an earlier sync could not push:

- When another machine pushed first, the local commits are rebased onto its commits and pushed
  again, up to three pushes per sync. The next sync goes on from there.
- A commit whose change the remote already holds is dropped. Machines on the same cfgd version
  that add the same fields to `cfgd.yaml` end on one commit.
- `autoPush` without `autoPull` fetches before it pushes, and brings in the remote's commits only
  when they stand in the way of a push.

When two machines change the same lines, the second one keeps its commit and its files as they
are, commits nothing further, and logs one row on every sync until the conflict is settled:

```
14:32:12  WARN sync: nothing was pulled or pushed, run `git pull --rebase --autostash origin main` in /home/you/.config/cfgd and resolve the conflict source=local reason=local commits conflict with the remote: cfgd.yaml
```

Finish with `git rebase --continue`, and the next sync pushes the result. While a merge or rebase
is unfinished, the daemon leaves the repository alone.

A merge commit or a signed commit of yours is never rebased, because the merge or the signature
would be lost. While the remote has commits it does not, the row names the commit and a pull that
merges them, and the sync after that pull pushes the result:

```
14:32:12  WARN sync: nothing was pulled or pushed, run `git pull --no-rebase --autostash origin main` in /home/you/.config/cfgd to merge the remote's commits source=local reason=cannot fast-forward — remote has diverged: local commit 4c701b3b4615 is signed, which a rebase would undo
```

Before the daemon keeps a new commit of a [config source](sources.md), it checks that an apply would
accept it together with the other subscribed sources, with the same check as `cfgd sync`. A commit
with which a source breaks its own [constraints](sources.md#source-constraints) is refused: the checkout returns to the commit accepted
before it, and the log gives the reason:

```
14:32:12 ERROR sync: pulled commit refused, no apply would accept it source=acme commit=4f2a8c1d9e07 reason=source 'acme' writes to '~/.bashrc', which its constraints.allowedTargetPaths does not allow (the source's author can add the path to that list in cfgd-source.yaml, or change the target)
14:32:12  WARN sync: rolled the checkout back to the last accepted commit source=acme commit=9b1c3d4e5f60
```

## Auto-Apply Policies

When the daemon is running with `autoApply: true` and a source pushes an update, new items need decisions. The `policy` block controls this behavior:

```yaml
spec:
  daemon:
    reconcile:
      autoApply: true
      policy:
        newRecommended: Notify    # Notify | Accept | Reject
        newOptional: Ignore       # Notify | Ignore
        lockedConflict: Notify    # Notify | Accept
```

When `policy` is omitted entirely, the defaults are:

| Setting | Default | Meaning |
|---|---|---|
| `newRecommended` | `Notify` | New recommended items create a pending decision and send a notification |
| `newOptional` | `Ignore` | New optional items are silently skipped |
| `lockedConflict` | `Notify` | Conflicts with locked items create a pending decision |

When `autoApply: false`, policies have no effect: no decision row is created and every source item applies.

Setting `lockedConflict: Accept` causes the daemon to automatically remove your local overrides when they conflict with a locked item from a source. This is destructive: your local value is replaced without confirmation. The `Notify` default is safer: cfgd flags the conflict and waits for you to resolve it with `cfgd decide`.

See [sources.md](sources.md#automatic-apply-decisions) for the full decision workflow.

## What a Tick Prints

A foreground `cfgd daemon` reports a reconcile tick with the same header, phase and owner
tree, and rollup that `cfgd apply` prints, so a tick and a manual run read the same way.
Only the title differs, and the header gains a `Trigger` row naming what woke the tick:

```console
$ cfgd daemon
14:32:05  INFO daemon: starting cfgd 0.9.0
14:32:05  INFO daemon: health endpoint at /run/user/0/cfgd/cfgd.sock
14:32:05  INFO daemon: running — reconcile every 5s
◉ Press Ctrl+C to stop
14:32:10  INFO watch: config changed profiles/driftdemo.yaml
14:32:10  INFO reconcile: drift detected in 1 resource

Reconcile
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  driftdemo
  Trigger  drift (1 resources)
  Phases   Files
  Actions  1 planned

Phase: Files
  profile:driftdemo
    ✓ update ~/.gitconfig

✓ Reconcile complete — 1 action succeeded (0.1s wall)
14:32:10  INFO reconcile: complete — 1 action succeeded
```

Every line the daemon logs is `HH:MM:SS  INFO <subsystem>: <sentence>` in local time, with
`daemon:`, `sync:`, `reconcile:` and `watch:` the four subsystems that speak. Operands are
spelled into the sentence rather than appended as `key=value`; the field form lives on the
`debug!` event beside each info line, so `-v` still gives a machine-parseable stream. The
`Press Ctrl+C to stop` row is the one piece of the startup that is not a log line: it is
printed only when a terminal is attached, because a service under systemd has no keyboard,
and it is a note row, so `spec.output.usageHints` cannot take away the
only statement of how to stop a foreground run.

The `tracing` lines around it are unchanged, so existing log consumers keep working; the
tree is strictly additional. Under `driftPolicy: NotifyOnly` (or `Prompt`, which has no
terminal to prompt at in daemon context) the same header renders with the *preview* tree
(what drifted, never what was done) and closes on
`⚠ Drift detected — N actions; policy is notify-only, nothing applied` instead of a
completion rollup. Daemon lifecycle events (startup, SIGHUP reload, shutdown) are `daemon:` log
lines rather than parts of the tree: they describe the process, not a run over a plan.

A tick that cannot resolve every module the profile declares is skipped, because without that
module its env entries and tracked state would read as no longer wanted. Two things cause it:

- a module that does not load, for example one whose `module.yaml` does not parse
- a package with a `minVersion` whose manager is not installed yet, so no version can be checked

A skipped tick logs the failure and changes nothing on the machine: no file, package, env entry,
tracking row or drift finding. The review of the sources' `autoApply` policy runs before the
modules are resolved, so decisions on source items may still be recorded. Compliance snapshots and
check-ins wait the same way, and the next tick after the cause is gone runs as usual.

A module that its source's [constraints](sources.md#source-constraints) forbid also skips the
tick, but snapshots and check-ins still go out. They report the violation and describe the rest of
the machine: that module and every module depending on it are left out.

Any failure that skips a tick (a config that does not load, a source that does not compose, a
source that delivers something its constraints forbid, a module that does not resolve) is kept as
the daemon's last error until the next tick reconciles:

```console
$ cfgd daemon status -o json | jq .lastError
{
  "message": "config load failed: ...",
  "since": "2026-05-14T10:00:00Z"
}
```

`cfgd daemon status` shows it as a warning under `Daemon running`. `cfgd status` shows the same
warning, and carries it as `daemonError` in `-o json`, when the running daemon was started on the
config it reports on. `module` is present when the skipped tick belongs to a module on its own
reconcile interval. Where the cause sends a notification, it is sent once, and again only if the
cause comes back after a good tick.

Scheduled `spec.backups[]` fires render the same way, as a `Backup` run over a `Backups`
group per unit; see [Declarative Backups](backups.md#daemon-scheduling).

## Drift Hooks

When the daemon detects drift, it runs any `onDrift` scripts defined in the active profile before deciding how to handle the drift (`autoApply`, notify, or prompt). This fires regardless of the drift policy: `onDrift` is observability, not remediation.

```yaml
# In your profile
scripts:
  onDrift:
    - scripts/notify-slack.sh
    - run: scripts/snapshot-state.sh
      timeout: 30s
      continueOnError: true
```

Environment variables available to onDrift scripts: `CFGD_CONFIG_DIR`, `CFGD_PROFILE`, `CFGD_CONTEXT=reconcile`, `CFGD_PHASE=onDrift`. See the [Profile spec reference](spec/profile.md#specscripts) for the full script entry schema, timeout defaults, and `continueOnError` behaviour.

They run before the reconcile header, under a `Drift Hooks` group with one owner group
per declaring thing, so a hook is attributed the same way a planned action is:

```
Phase: Drift Hooks
  profile:driftdemo
    ✓ onDrift: scripts/notify-slack.sh   (0.1s)
  module:nvim
    ✓ onDrift: scripts/snapshot-state.sh (0.1s)
```

The heading is styled as a phase even though no plan holds it, so hook work reads as
part of the same tree: an apply's `onChange` hooks open a `Change Hooks` group the same
way. An `onDrift` failure renders as a warning, never as a run failure.

With no home directory set, a tick checks every hook it will run before it runs any of
them, and a `~/` `workdir` or `creates` guard on one of those stops the tick, as does the rest
of the `~/` work `apply` refuses for. Which hooks a tick runs depends on its drift policy and
its scope:

- `onDrift` hooks run when the tick finds drift: every drifted module's, and the profile's
  on a whole-profile tick.
- `preReconcile`, `postReconcile` and `onChange` hooks run only under `driftPolicy: Auto`, so
  a `NotifyOnly` or `Prompt` tick never checks them and keeps reporting drift.
- A per-module tick checks only that module's hooks (plus the profile's `onChange`, which an
  applying tick runs whenever anything changed).

A stopped tick runs nothing, records no drift, and logs one `warn` line naming the slot:

```
WARN cfgd_core::daemon::reconcile: reconcile: tick refused, no home directory resolves a path it would use slot="script workdir" error=config error: cannot expand ~/x for the script workdir: no home directory found (HOME unset); set HOME or give an absolute path
```

## Drift Accounting

The `driftCount` reported by `cfgd daemon status` is the **current** number of managed targets diverging from desired state, not a lifetime total. It rises when targets drift and returns to `0` once everything is healed or clean:

- A reconcile tick that finds **no drift** resets the count to `0`.
- With `driftPolicy: Auto`, a successful heal applies the fix and drives the count back to `0` in the same tick. A partial-failure heal leaves only the still-diverging targets counted.

Only a managed target diverging **out-of-band** (edited or removed outside cfgd) counts as drift. Changes to your config **sources** (the git-synced config directory: `.git/`, `profiles/`, `files/`, `cfgd.yaml`) are desired-state updates: they *trigger* a reconcile (the GitOps pull-then-apply path) but are never counted as drift themselves.

The `/status` endpoint's `driftCount` and the `/drift` endpoint's events list always reflect the same current set of unresolved drift, so the count and the event detail stay consistent.

The daemon records the same drift rows the CLI's own checks do (see [what a drift row names](reconciliation.md#what-a-drift-row-names)), so a `cfgd apply` you run by hand clears what the last tick found, and the next tick reports a converged machine rather than re-finding work that is already done.

A row the daemon records for a module, system setting, managed file, script or env surface states no `expected`/`actual` pair: the divergence has no two sides to name, and the row reads as `drift detected` wherever a cause is rendered. In `cfgd status -o json`, the `/drift` endpoint and the daemon's health IPC, both fields are `null` on such a row (they carried the literal `"drift detected"` in the `actual` field before). A row another producer worded keeps that producer's operands: a tick re-affirming it never blanks them.

## Reconcile Patches

Override reconcile settings for specific modules or profiles. Patches live in your `cfgd.yaml`: you control your machine's sync behavior regardless of what upstream profiles or modules recommend.

```yaml
spec:
  daemon:
    reconcile:
      interval: 5m
      driftPolicy: NotifyOnly
      patches:
        - kind: Module
          name: certificates
          interval: 1m
          driftPolicy: Auto
        - kind: Module
          name: shell-theme
          interval: 1h
          autoApply: false
        - kind: Module
          interval: 30s
        - kind: Profile
          name: base
          autoApply: true
```

Each patch targets by `kind` (`Module` or `Profile`). When `name` is provided, the patch applies only to that entity. When `name` is omitted, the patch applies to all entities of that kind (kustomize semantics). Named patches take priority over kind-wide patches. Override any combination of `interval`, `autoApply`, and `driftPolicy`. Omitted fields inherit from the next level up.

### Precedence

Most specific wins, fields resolve independently:

```
Named Module patch > Kind-wide Module patch > Named Profile patch > Kind-wide Profile patch > Global
```

When multiple Profile patches match the inheritance chain (e.g., `base` and `work`), the leaf profile (the active one) wins, consistent with how profile inheritance resolves other conflicts.

### Conflict resolution

| Scenario | Result |
|---|---|
| Module patch and Profile patch both set `autoApply` | Module patch wins |
| Two Profile patches in inheritance chain set `interval` | Leaf profile wins |
| Module patch sets `driftPolicy: Auto`, global is `NotifyOnly` | Module patch wins |
| Same module patched twice in the list | Last entry wins (warning logged) |
| Patch references a module/profile that does not exist | Silently ignored |

## Notifications

When drift is detected, the daemon notifies via:

- **Desktop** (default): native OS notification APIs
- **Stdout**: logs to stdout (useful under systemd, which captures journal output)
- **Webhook**: POSTs a JSON payload to a configured URL

## Health API

The daemon exposes a health endpoint on a per-user Unix socket. The socket is
placed in the first writable runtime directory:

- **Linux**: `$XDG_RUNTIME_DIR/cfgd/cfgd.sock` (typically `/run/user/<uid>/cfgd/cfgd.sock`),
  falling back to `~/.cache/cfgd/cfgd.sock` if `$XDG_RUNTIME_DIR` is unset.
- **macOS**: `~/Library/Application Support/cfgd/cfgd.sock`.
- **Windows**: named pipe `\\.\pipe\cfgd` (per-session in the kernel namespace).

The parent directory is created with mode `0700`, and the socket is bound at a
hidden sibling name no longer than its own file name, set to `0600` there and
renamed onto the socket path, so the path never names a socket with a wider
mode and the IPC surface is reachable only by the daemon's own user. The rename
replaces a socket a daemon that died left behind. A socket file name of one or
two bytes leaves no room for a sibling name, so that socket is bound in place
and set to `0600` right after. Set `CFGD_DAEMON_IPC_PATH` to
override the path for advanced setups (test harnesses, multi-instance
isolation).

On Windows the endpoint is a named pipe. Any user signed in to the machine can
read the pipe of the Windows Service (or of a daemon started elevated), so
`cfgd daemon status` answers from an ordinary prompt; only `LocalSystem` and
Administrators can serve it. The pipe of a daemon you start unelevated is yours.

Query with `cfgd daemon status` to get:

- Whether the daemon is running
- The config file and profile the loop was started against, and the modules that profile resolves to (`modules` in `-o json`), the same header rows `cfgd status`, `cfgd diff`, `cfgd sync` and every run header open with. The module list is written by the reconcile tick, so it is absent until the first one completes; `moduleReconcile` is a different array, listing only the modules whose resolved reconcile settings earned them a dedicated timer
- How long ago the last reconcile ran (`2m ago`; the stored ISO 8601 instant stays in `-o json`)
- The reconcile and sync intervals the loop is currently on (`reconcileIntervalSecs` / `syncIntervalSecs` in `-o json`), so a SIGHUP reload can be confirmed without reading the log
- Drift count
- Why the loop is skipping its reconcile, and since when (`lastError` in `-o json`, absent while it reconciles)
- Per-source sync status in the same `Sources` table `cfgd source list` renders, each row with its own `Last Sync` age and the commit the daemon's last pull landed on (`Commit`, shortened; the full id is `sources[].lastCommit` in `-o json`). The implicit `local` layer declares no origin, priority or signing demand, so those cells read `-` beside a declared source and the columns are left off when it is the only row

## CLI Commands

```sh
cfgd daemon                # run in foreground (default)
cfgd daemon run            # run in foreground (explicit)
cfgd daemon install        # install as launchd (macOS), systemd (Linux), or Windows Service
cfgd daemon status         # check running state, last reconcile, drift count
cfgd daemon uninstall      # stop the running daemon and remove the service
```

`uninstall` is the exact inverse of `install`: it stops and disables the
running service (`systemctl --user disable --now` on Linux, `launchctl bootout`
on macOS, `sc.exe stop` on Windows) **before** removing the unit/plist/registration,
so no orphaned daemon process is left running. The stop step is best-effort: if
the session cannot reach its service manager (a headless SSH login with no user
systemd), or the stop fails, `uninstall` still removes the file, prints a
warning plus the manual stop command, and does not report the service stopped
(`"stopped": false` under `-o json`). A service that was not running is no
failed stop: on macOS the uninstall asks `launchctl print` first and boots out
only a job launchd has loaded (or whose state it could not read, where a bootout
answering that there is nothing to unload counts as stopped), on Linux a
`disable --now` answering that the unit is not loaded counts as stopped, and on
Windows `sc.exe stop` answering 1062 (not running) or 1060 (not installed) does.

## Live config reload (SIGHUP)

Sending `SIGHUP` to the running daemon reloads the **reconcile and sync timer
intervals, the scheduled-backup timer set, the watched file targets and the
per-module reconcile tasks**. `SIGHUP` is a Linux, macOS and FreeBSD signal; on
Windows, restart the service from an elevated PowerShell to run the changed config:

```powershell
Restart-Service cfgd
```

`Restart-Service` waits for the old daemon to stop before it starts the new one. `sc.exe stop`
returns while the daemon is still stopping, and an `sc.exe start` right after it is refused. For a
daemon started with `cfgd daemon` in a terminal, press Ctrl+C there and run it again.

The `SIGHUP` reload is intentionally narrow:

```sh
kill -HUP "$(cfgd daemon status --output json | jq .pid)"
# → log: "daemon: reloading configuration (SIGHUP) — timer intervals, backup
#         schedules, the watch list and per-module reconcile tasks only;
#         other fields require restart"
# → log: "daemon: timer intervals reloaded: reconcile=300s, sync=600s
#         (other field changes require restart)"
# → log: "daemon: backup schedules reloaded: 1 added, 0 removed, 1 rescheduled"
```

Fields that **do** reload on SIGHUP:
- `daemon.reconcile.interval`
- `daemon.sync.interval`
- `backups` (add, remove, or reschedule a `spec.backups[]` entry; a unit whose
  `schedule` did not change keeps its pending deadline rather than restarting
  the clock)
- the selected profile's `files.managed` targets (what a file-watch event is
  judged against) and `daemon.reconcile.patches` (the per-module reconcile
  tasks; a task kept across the reload keeps its last run)

The same re-derivation runs without a signal when a reconcile tick selects a
different profile than the one before it: after an edit to `spec.profile`, or
after `cfgd host bind` or an apply writes a `spec.hostProfiles` binding. From
that tick on, the watched targets, the per-module reconcile tasks and the
backup timers follow the new profile, and when `spec.compliance` is set a
compliance snapshot is taken under it, so the next check-in reports the new
profile. A tick that selects no profile reconciles nothing and checks in
nothing: it empties the watch list, drops the per-module reconcile tasks and the
backup timers, and compliance snapshots skip, while the profile-wide reconcile
timer keeps firing, so the first tick that selects a profile again picks every
task back up. Under a config declaring no `spec.hostProfiles`, such a tick
creates no `state.db`.

`daemon.reconcile.driftPolicy` needs neither: the profile-wide reconcile reads
it from the config on every tick, and a per-module task built from
`daemon.reconcile.patches` picks it up on SIGHUP or a profile move.

The backup-timer swap is all-or-nothing. A reload whose config does not fully
resolve (a profile saved mid-edit, a source cache being rewritten) keeps the
schedules already running and retries on its own, rather than swapping in a
partial set:

```sh
# → status: "Backup schedules NOT reloaded: config did not fully resolve —
#            keeping the 2 running schedules, retrying automatically"
```

The same retry covers startup: a daemon that boots while its profile is
unreadable starts with no backup timers, reports `backups=0 scheduled (profile
unresolved)` in its banner, and re-resolves on its own. With no timers running
there is nothing to protect, so the first resolution that produces a set is
adopted even if sources are still unavailable. That adoption is reported as a
warning naming what is still missing, never as an all-clear:

```sh
# → status: "Backup schedules reloaded: 1 added, 0 removed, 0 rescheduled
#            (source composition unavailable)"
```

Fields that **require a daemon restart** to take effect:
- `daemon.sync.autoPull` / `autoPush`, and the `sources` list with each
  source's `sync.interval`, `sync.autoApply` and signed-commit requirement
  (`subscription.requireSignedCommits`, or the source's own manifest): the
  sync tasks are built at startup, so a source added later, or one with no
  cache when the daemon started, is not pulled until a restart
- `spec.security.allowUnsigned`, which every sync task copies at startup
- `daemon.reconcile.onChange` and the `daemon.notify` block
- `spec.compliance` block

Restart with `cfgd daemon` (foreground) or the service-manager equivalent
(`systemctl --user restart cfgd`, `launchctl kickstart -k gui/$UID/com.cfgd.daemon`,
`Restart-Service cfgd` in an elevated PowerShell).

> Why do these need a restart? The sync tasks (one per source, with its
> settings), the notifier, the on-change switch and the compliance timer are
> built once when the daemon starts, and SIGHUP does not rebuild them.
> Everything listed above as reloading is swapped between ticks: the intervals
> and backup deadlines in place, the watch list and per-module tasks by
> re-deriving them, so none of it changes under a running reconcile.

## Service Management

`cfgd daemon install` creates a native service definition:

- **macOS**: LaunchAgent plist in `~/Library/LaunchAgents/`. The install loads it with `launchctl bootstrap`, which starts the daemon, then marks it enabled with `launchctl enable`; when only the enable fails the daemon is running, and the warning names `launchctl enable gui/$(id -u)/com.cfgd.daemon` (`system/com.cfgd.daemon` at `--scope system`). On a reinstall, while launchd still has the job loaded (`launchctl print gui/<uid>/com.cfgd.daemon` answers), the install boots the job out by that service target before the bootstrap, so launchd loads the plist just written and the install reads as a first install does; a bootout that fails for another reason is a warning, and the bootstrap still runs. launchd unloads a booted-out job after `launchctl bootout` returns, so the install waits up to 20 seconds for `launchctl print` to answer that the job is gone before it bootstraps; a job still loaded after that is a warning, and the bootstrap is still attempted. When the bootout did not unload the job (it failed, or the job was still loaded after 20 seconds) and the bootstrap then fails, the install asks `launchctl print` again: a job still loaded is still running its previous definition, so the warning says so and names `launchctl bootout gui/$(id -u)/com.cfgd.daemon` (`system/com.cfgd.daemon` at `--scope system`) and then `cfgd daemon install`, and `-o json` reads `"started": false` and `"runningPrevious": true`; a job no longer loaded is a failed bootstrap and nothing more. After any failed bootstrap the install asks `launchctl print` once more, and when that answers that the job is not loaded it reads `launchctl print-disabled gui/<uid>` (`print-disabled system` at `--scope system`); a `"com.cfgd.daemon" => disabled` line there (`=> true` on releases before macOS 13) means launchd has the job marked disabled, which fails the bootstrap with the same `Bootstrap failed: 5: Input/output error` it gives a job already loaded. That is a refused start, whether it is a first install, a job whose state `launchctl print` could not tell before the bootstrap, or a reinstall whose bootout unloaded the earlier job: the bootstrap at the next login fails the same way, so the warning says the job is marked disabled and names `launchctl enable gui/$(id -u)/com.cfgd.daemon` (`system/com.cfgd.daemon` at `--scope system`) and then `cfgd daemon install`, no `launchctl bootstrap` command is printed, and `-o json` reads `"startRefused": true`. A job listed `=> enabled` (`=> false` before macOS 13), a job not listed (a line for another label that merely starts with `com.cfgd.daemon` is another job), and a `print-disabled` that cannot be read are no refusal. A `launchctl print` that answers neither loaded nor not found leaves the job's state unknown: no bootout runs and the bootstrap is attempted, and if that bootstrap fails with exit 5 while the next `launchctl print` still cannot tell, or answers that the job is loaded, the warning says launchd may already have the job loaded and names the same bootout and install. After a bootout that did not unload the job, a `launchctl print` that cannot tell after the failed bootstrap says launchd may still have the earlier job loaded, with the same bootout and install, and is never read as a refusal. `cfgd daemon uninstall` boots a loaded job out by its plist; when `launchctl print` answers neither loaded nor not found, it boots the job out by its service target, `launchctl bootout gui/<uid>/com.cfgd.daemon`, which unloads a loaded job (exit 0) and answers `No such process` (exit 3) when nothing was running. With no plist there (it was deleted by hand), `cfgd daemon uninstall` runs `launchctl bootout gui/<uid>/com.cfgd.daemon`: a job launchd still had loaded is stopped and named, and launchd answering that it has no such service means nothing was running.
- **Linux**: systemd user unit in the per-user configuration directory the user's systemd manager loads units from, read off `systemctl --user show --property=UnitPath` (`~/.config/systemd/user/`, or `$XDG_CONFIG_HOME/systemd/user/` when the manager itself runs with `XDG_CONFIG_HOME` set). The manager is given 10 seconds to answer. When its answer names no per-user configuration directory first, the unit goes to the first directory on that path that is `~/.config/systemd/user/` or `~/.local/share/systemd/user/`, the two per-user directories under the home that systemd.unit(5) lists for a user manager; any other directory under the home that ends in `systemd/user` (a flatpak export, a nix profile) is passed over. The manager's own `XDG_CONFIG_HOME` and `XDG_DATA_HOME` spellings of those directories cannot be read off its answer once `SYSTEMD_UNIT_PATH` replaces the default path, so only the two home spellings count. Reinstalling and uninstalling find the unit there through the same rule. A reinstall over a service the manager is running (its `show -p LoadState,ActiveState,FragmentPath` answer reads `active`, `activating` or `reloading`) runs `systemctl --user daemon-reload`, `systemctl --user enable cfgd.service` and `systemctl --user restart cfgd.service` (without `--user` at `--scope system`), so the daemon runs the unit just written; `enable --now` would leave it on the unit it loaded. When `daemon-reload` or `enable` fails before that restart, or the restart fails while the manager still answers `ActiveState=active`, the service is still running its previous definition: the install warns with the failure, says `cfgd.service` is still running its previous definition, and names, in order, the step that failed and every step after it to run once the failure is fixed (without `--user` at `--scope system`): `systemctl --user daemon-reload`, `systemctl --user enable cfgd.service` and `systemctl --user restart cfgd.service` after a failed `daemon-reload`; the last two after a failed `enable`, which leaves the unit unenabled for boot; `systemctl --user restart cfgd.service` alone after a failed restart, and `-o json` reads `"started": false` and `"runningPrevious": true`. Any other install runs `daemon-reload` and `enable --now`. When no directory on the path qualifies, the unit goes to `~/.config/systemd/user/`, the install prints a warning that the manager will not load it, followed by the command that lists the directories it does load (`systemctl --user show -p UnitPath`), and the daemon is not started (`"started": false` under `-o json`). When the manager cannot be asked (no user session bus, no `systemctl`, no answer in time), the unit goes to `~/.config/systemd/user/` whatever `XDG_CONFIG_HOME` cfgd's own environment exports, and the install prints one line after its heading naming the directory and the reason. A `systemctl` from systemd 245 or older prints `[unprintable]` in place of a directory holding a space (systemd 246 quotes it); cfgd reads that answer as one the manager could not give. A unit an earlier cfgd wrote to `~/.config/systemd/user/` is removed by the next install or uninstall only when the manager does not load units from there and the file is byte for byte a unit cfgd renders; its `default.target.wants` link goes with it, and a `cfgd.service.d/` drop-in directory is left in place. A symlink, or a file someone edited, is kept and named in a warning. When the manager loads units from both `~/.config/systemd/user/` and `~/.local/share/systemd/user/`, `cfgd daemon uninstall` also removes a copy of the unit cfgd wrote in the one it did not place the unit in, with its link, since a reload would load that copy again; a copy cfgd did not write is kept and named in a warning. `cfgd daemon uninstall` disables the service through its unit only when a unit is there that the manager loads, so an uninstall that finds nothing, or finds only a copy the manager never loaded, runs no `systemctl disable`. When no unit file is there (it was deleted by hand) and the manager answered, the uninstall asks it what it holds for the service (`systemctl --user show -p LoadState,ActiveState,FragmentPath cfgd.service`, without `--user` at `--scope system`) and runs `systemctl --user stop cfgd.service` only when the manager still has the unit loaded from a unit file cfgd writes that is now gone, no other `cfgd.service` remains in a directory the manager loads units from (the `UnitPath` the user manager answered, or at `--scope system` the one the system manager answers to `systemctl show --property=UnitPath`, which names its control, transient, attached and generator directories too), and the service is running; the uninstall then says so on its own line. The unit file the manager reports is compared by its file name and the real path of its directory, so a home reached through a symlink (`/home` linked to `/var/home` on Fedora Silverblue) still matches. A `cfgd.service` there that is a mask (a symlink to `/dev/null`, as `systemctl mask` writes it, or an empty file, which systemd.unit(5) also loads as masked) does not count. A manager that answers no unit path cannot say the unit is gone, so the service is left running. A copy of the unit cfgd wrote in the other home directory, which the uninstall removes, is removed before that question and does not count either; a copy it keeps (edited, or a symlink) does. So a packaged unit that `systemctl edit --full` copied to `/etc/systemd/system/` keeps running when that copy is deleted, since the next reload loads the packaged file again. A unit loaded from any other file, such as the `/usr/lib/systemd/system/cfgd.service` the deb and rpm packages install and enable, is never stopped, and neither is a deleted unit that is not running. A manager that cannot answer leaves nothing to stop and adds no line. On a host not booted with systemd (no `/run/systemd/system` directory, where a symlink to one counts: a container, a chroot, WSL1), `--scope system` runs no `systemctl`: the uninstall removes the unit file and a `multi-user.target.wants` link left dangling, and the install says the host was not booted with systemd and names `systemctl enable cfgd.service`, which starts the unit on a later boot under systemd. It also removes a `default.target.wants/cfgd.service` link (`multi-user.target.wants` at `--scope system`) left pointing at a unit file cfgd writes that no longer exists, names it, and reloads the manager; a relative target is read from the wants directory's real path, as the kernel reads it, and compared by its file name and the real path of its directory, the same way. Only when neither that path nor the target as written can be resolved is the target compared as written, with `.` and `..` folded. A dangling link naming any other file is kept. A mask is the administrator's. Before it writes anything, `cfgd daemon install` asks the manager what it holds for the service (the same `show -p LoadState,ActiveState,FragmentPath` question) and refuses when it answers `LoadState=masked`, wherever the mask sits on its search path (`systemctl mask --runtime`, `~/.local/share/systemd/user/`, `/run/systemd/system/`), since a unit written to a directory the manager searches first would override the mask; the error names the mask file the manager reports when that file is a `cfgd.service` mask. systemd 245 and older report `/dev/null` in its place, so the install then looks for the mask in the directories it searches when the manager cannot be asked; when it finds none, the error names no file and points at `systemctl --user status cfgd.service` (`systemctl status cfgd.service` at `--scope system`). A mask in the unit's own place is refused whatever the manager answers. When the manager cannot be asked, the install looks for a mask in the directory it would write to and, at user scope, in every directory on the manager's unit path and in both `~/.config/systemd/user/` and `~/.local/share/systemd/user/`. `cfgd daemon uninstall` leaves a mask in the unit's own place, disables and stops nothing, counts it as no removal and names it on a line of its own. A mask in the other home directory the manager loads is left and named the same way, and so is one in an earlier `~/.config/systemd/user/` the manager does not load, whose line says it masks nothing. The install's error and each of those lines say how to remove the mask, by the directory it is in: `systemctl --user unmask cfgd.service` (`systemctl unmask cfgd.service` at `--scope system`) only for the configuration directory that command acts on (the per-user configuration directory the manager's unit path names, or `/etc/systemd/system/`); `systemctl --user unmask --runtime cfgd.service` (`systemctl unmask --runtime cfgd.service`) for the runtime directory (`$XDG_RUNTIME_DIR/systemd/user/` as the manager's unit path names it, or `/run/systemd/system/`); anywhere else, deleting the file it names, since `unmask` leaves a mask in any other directory in place. A stopped service, a second copy and a dangling link each count as a removal. It reports `Found no daemon service to remove` (`"removed": false` under `-o json`) when there was nothing to remove, and when the manager could not be asked it also names the one directory it looked in and why. Every line about the placement, an earlier unit, starting or stopping the service is printed under the command's heading, after the line reporting the install (an uninstall's lines read in this order: a mask it left, what it stopped, what became of a second copy or an earlier unit, then the dangling links it removed); when the install, the start or the removal then fails, the lines collected before the failure still print under the heading, above the failure. The closing line naming the command that starts the service (`systemctl --user enable --now cfgd.service`, without `--user` at `--scope system`) prints only when the service is not running and no line above already names what to run. A start that failed always names what to run: at user scope the lingering command, at `--scope system` `systemctl status cfgd.service` and `journalctl -u cfgd.service`, so the closing line never repeats a command a line above reported failing.
- **Windows**: Windows Service registered via `sc.exe`, running as `LocalSystem`. The install runs `sc.exe config cfgd` with the arguments a first install passes to `sc.exe create`, and `sc.exe create cfgd` with the same arguments when `sc.exe config` answers that the service is not installed (1060), so a reinstall updates the service in place. Before `sc.exe config`, `sc.exe queryex cfgd` reads the state and the process id the service runs under; when that read fails, the install fails with nothing changed. After a successful `sc.exe config`, `sc.exe queryex cfgd` reads them again, and that second read decides whether a stop is needed. A process id both reads name is the process that was running before the command line changed; one the service manager started between the reads (a recovery action, a start from another tool) shows as a different process id, or as none in one of the reads, and then no process id is kept, so cfgd never takes a process started on the new command line for the earlier one. When the second read fails, the registration has already been rewritten, so the install goes on: a warning says the registration was updated and the service's state could not be read again (with why), the first read decides the stop, and no process id is kept. When that first read found the service not running, no stop is issued, and a process the service manager started before `sc.exe config` would still run the previous command line: a `sc.exe start` that succeeds started the service on the new command line and is reported started, while one answering 1056 or 1061 whose wait then reads `RUNNING` is reported as running on a command line cfgd could not tell, with `Restart-Service cfgd` (from an elevated PowerShell) named and the boot line kept, and `-o json` reads `"started": false`, `"runningPrevious": false` and `"startRefused": false`. A running service is then stopped, waited on until it reports `STOPPED` (up to 20 seconds), and started again, so it runs the new command line and the install reads as a first install does. A stop is done when `sc.exe stop` succeeds and the service then reports `STOPPED`, or when `sc.exe stop` answers that the service is not running (1062) or not installed (1060). Any other `sc.exe stop` error is a refusal, a service still running after 20 seconds did not stop in time, an sc.exe that cannot be run means Windows was never asked, one that does not answer within 2 minutes may have delivered the stop (its warning says the service may still be stopping and names `sc.exe query cfgd`), and a `sc.exe query` that fails while the stop is waited on ends the wait at once with a line saying the state could not be read and why; each is a warning carrying its reason. After any of those, a start that does not succeed is followed by one `sc.exe queryex cfgd`. When it answers `STOPPED`, the earlier process has exited since the start was asked, so an answer such as 1061 or 1056 came from that process: the install runs `sc.exe start cfgd` again and settles that start as a first start, described below, so a refusal such as 1069 is reported from that second start with its own error, and the stop's warning stays above it. When it answers `RUNNING`, the process id tells the two processes apart. The process id both reads of the install named means the old process is still running on its previous command line: the install reports `Installed the cfgd service`, a warning that the service is still running its previous command line (with what `sc.exe start` answered, when that adds anything), the line saying the new command line takes effect when it next starts, as it does when Windows restarts, with no command named, since the stop that would put it there was just refused or did not finish, and the line saying it starts on boot. Any other process id is a process started after the install changed the command line, so the service is reported started, and `-o json` reads `"started": true`. When no such process id is known, or the one after the start could not be read, the install says the service is running and that cfgd could not tell whether it runs the new command line, and keeps the boot line: after a stop Windows refused, the next line says the new command line is in effect from the service's next start at the latest, as it is after Windows restarts, and names no stop; after a stop that timed out, went unanswered or could not read the state, it names `Restart-Service cfgd` (from an elevated PowerShell), which puts it on the new one. `-o json` reads `"started": false` and `"runningPrevious": false`, since neither was observed. When it answers `START_PENDING` under a process id other than the one both reads named, the new command line is starting, and the install waits for it as for a first start (below); under the same process id, or with either process id unread, it is a state that could not be read. When it answers `STOP_PENDING`, the old process is still stopping on its previous command line: the warning says so (with what `sc.exe start` answered, such as 1061) and points at `sc.exe query cfgd` to see when it has stopped, then `sc.exe start cfgd`. Under `-o json` a service still running under its earlier process id or still stopping reads `"started": false` and `"runningPrevious": true`. Any other answer, or none, is a state that could not be read, reported as such. Otherwise a start ends one of these ways. When `sc.exe start` succeeds (or, with no failed stop before it, answers 1056, already running, or 1061, unable to take the control while the service passes through a state such as `START_PENDING`), the install waits up to 20 seconds for `sc.exe query cfgd` to answer `RUNNING` or `STOPPED` (each `sc.exe query` during a stop or start wait is given what is left of those 20 seconds, and at least 1 second, so a query that hangs ends the wait about 1 second after the 20 have passed): a service that reports `RUNNING` is reported started (after an `sc.exe start` that answered 1056 or 1061 behind a registration whose state could not be read again, it is reported as running on a command line cfgd could not tell, as above), and one that started and stopped (a missing config file, say) ends the wait at once, and the install says it started, names the exit code it stopped with (the service-specific code when `WIN32_EXIT_CODE` is 1066), and points at `sc.exe query cfgd` and the service log. When `sc.exe start` answered 1056 or 1061 and the wait then reads `STOPPED`, the run that stopped may not be one cfgd started, so the warning says the service stopped with that exit code, without saying cfgd started it, and carries what `sc.exe start` answered. A `sc.exe query` that fails during that wait ends it at once with a line saying the state could not be read, and why, and points at `sc.exe query cfgd`. When Windows refuses the start (`sc.exe start` fails with any error but 1056 and 1061, such as 1058 for a disabled service or 1069 for an account that cannot log on), nothing is waited on: the install says Windows refused to start the service, gives the error, names `sc.exe start cfgd` for once that cause is fixed, and leaves out the line saying the service starts on boot, since the same cause stops that start too; `-o json` reads `"startRefused": true`. An sc.exe that cannot be run is not a refusal: the install says it could not ask Windows to start the service, gives why, names `sc.exe start cfgd`, and keeps the boot line. One that does not answer within 2 minutes may have delivered the start: the install says sc.exe did not answer and the service may still be starting, names `sc.exe query cfgd`, and keeps the boot line. Every sc.exe call outside a stop or start wait is given 2 minutes to answer. Only a service that reaches neither state within 20 seconds is reported as not yet running; when `sc.exe start` had answered 1056 or 1061, the install reports `Installed the cfgd service`, then a warning that the service is not yet running carrying what `sc.exe start` answered, and the line pointing at `sc.exe query cfgd` and the service log. Under `-o json` every ending but a running service reads `"started": false`, and `"started"` is `true` only when the service runs the definition this install wrote. An error reads as its number and Windows' own message for it (`error 1058: The service cannot be started, ...`), in the system's language; a failure that names no number, or one Windows has no message for, shows what sc.exe printed. `cfgd daemon uninstall` stops the service the same way, waiting up to 20 seconds, then deletes it with `sc.exe delete cfgd`. A stop that was not done does not keep the delete from running, but Windows only marks a running service for deletion: the uninstall warns why the stop was not done, its last line says the service keeps running until it stops and Windows removes it then, and `-o json` reads `"removed": true` and `"stopped": false`. A service Windows had already marked for deletion before the run (`sc.exe delete` answers 1072, or the stop ends its process and Windows removes it, so `sc.exe delete` answers 1060) is reported removed, with one line saying Windows had already marked it (after a stop that was not done, that same line says it keeps running until it stops), and stopped when this run's stop finished. A reinstall over such a service (`sc.exe config` or `sc.exe create` answers 1072) fails with a step chosen by what `sc.exe query cfgd` answers next: a service still running names `sc.exe stop cfgd`, then `cfgd daemon install` again once it has stopped; one already stopping (`STOP_PENDING`, which answers a stop with 1061) is removed by Windows once it has stopped, and `cfgd daemon install` runs again after that; one still starting (`START_PENDING`) is removed once it has stopped too, with `sc.exe stop cfgd` to run if `sc.exe query cfgd` then reads `RUNNING`; any other state is named, with the same removal and stop; a state `sc.exe query cfgd` does not name, or one it cannot read, names every step; one that is not running is removed by Windows when the last handle to it closes or when Windows restarts, and `cfgd daemon install` runs again after that.

The service is configured to start at login (macOS/Linux) or at system boot (Windows).

### Which profile the daemon runs

Every tick selects its profile the way `cfgd apply` does, in this order:

1. `--profile` baked into the service invocation, then `CFGD_PROFILE`;
2. under `spec.hostProfiles`, the entry this machine is bound to, then the entry matching its short
   hostname (a match is recorded as the binding, as a writing run records it);
3. `spec.profile`.

`cfgd daemon install` bakes `--profile` into the unit only when you pass the global `--profile`
yourself (`cfgd --profile work daemon install`), and so does `cfgd init --install-daemon`.
Otherwise the daemon reads the selection from the config on every tick, so `cfgd host bind`,
`cfgd profile switch` or an edit to `spec.hostProfiles` reaches it at its next tick.

### System scope

Pass `--scope system` (or `CFGD_SCOPE=system`) to install cfgd as a privileged,
machine-wide daemon using FHS paths. This is the right choice for servers, k8s nodes,
and any host where cfgd is managed by infrastructure tooling rather than a personal login.

```bash
sudo cfgd --scope system daemon install    # install the system service
sudo cfgd --scope system daemon uninstall  # stop and remove it
cfgd --scope system daemon status          # check state (no root needed)
```

`install` and `uninstall` require root (`sudo` on Linux/macOS). Running without root
prints a clear error and the exact `sudo` command to re-run. `daemon status` never
requires root.

On **Linux** the service is written to `/etc/systemd/system/cfgd.service` and activated
with `systemctl enable --now cfgd`. The unit includes
`ConfigurationDirectory=cfgd`, `StateDirectory=cfgd`, `StateDirectoryMode=0700`,
`CacheDirectory=cfgd`, and `RuntimeDirectory=cfgd` directives; systemd creates and owns those directories and
injects `$CONFIGURATION_DIRECTORY`, `$STATE_DIRECTORY`, `$CACHE_DIRECTORY`,
`$RUNTIME_DIRECTORY` into the process environment. cfgd reads them in preference to
the FHS defaults, so any systemd override (`SystemdConfigurationDirectory`,
`TemporaryFileSystem`, `BindPaths`) is fully honored.

On **macOS** the plist is written to `/Library/LaunchDaemons/com.cfgd.daemon.plist`
and loaded with `launchctl bootstrap system`. Logs go to `/var/log/cfgd.log` and
`/var/log/cfgd.err`.

The generated service bakes `--scope system` into `ExecStart` (Linux) and `ProgramArguments`
(macOS), so the daemon and any `cfgd --scope system <command>` admin-CLI invocations resolve
the same roots. Any `--state-dir` / `--runtime-dir` / `--cache-dir` the install itself ran under
is baked in the same way: the installed service is a fresh process with none of the invoking shell's flags, so
without that the daemon would write its state somewhere the CLI never looks:

```bash
sudo cfgd --scope system --state-dir /srv/cfgd/state daemon install
# ExecStart=/usr/local/bin/cfgd --config /etc/cfgd/cfgd.yaml --scope system \
#           --state-dir /srv/cfgd/state --quiet daemon
```

The installed daemon checks for updates under `spec.update.policy`, re-read from the config on
every version-check tick, so set the posture in the config.

Path defaults under system scope:

| Root | Linux | macOS |
|---|---|---|
| Config | `/etc/cfgd` | `/Library/Application Support/cfgd` |
| State | `/var/lib/cfgd` | `/Library/Application Support/cfgd/state` |
| Cache | `/var/cache/cfgd` | `/Library/Caches/cfgd` |
| Runtime | `/run/cfgd` | `/Library/Application Support/cfgd/runtime` |

All four roots can still be relocated with `--<role>-dir` flags or `CFGD_<ROLE>_DIR`
env vars, or via the systemd `$*_DIRECTORY` injection described above. Use
`cfgd --scope system paths` to confirm the resolved roots on any host.

### Headless installs on Linux

On Linux the unit is a systemd **user** unit, so `cfgd daemon install`
(and `cfgd init --install-daemon`) starts it with `systemctl --user`, which
needs the per-user bus at `$XDG_RUNTIME_DIR`. A non-interactive bootstrap (ssh
non-login shell, CI, container, provisioning script) usually has no
`XDG_RUNTIME_DIR`. cfgd detects this and self-sets `XDG_RUNTIME_DIR` to
`/run/user/<uid>` when that directory exists, noting it in the output. If no
user session bus exists at all, cfgd installs the unit, reports that it could
not start it, and points you at lingering. Enable it so the user service can
run without an active login:

```bash
loginctl enable-linger $USER
cfgd daemon install
```

### Windows Service

On Windows, `cfgd daemon install` registers cfgd as a Windows Service named `cfgd`, running as `LocalSystem`, or updates the registered service in place. The service starts automatically on boot. When the daemon fails (a missing or unreadable config file, say), the service stops and reports `SERVICE_STOPPED` with service-specific exit code 1, which `sc.exe query cfgd` shows as `WIN32_EXIT_CODE : 1066` and `SERVICE_EXIT_CODE : 1`; a daemon that panics stops the service the same way. cfgd configures no recovery actions for the service; any the administrator sets (`sc.exe failure cfgd`) see that exit code.

```sh
cfgd daemon install    # register and start the Windows Service
cfgd daemon status     # show service state, last reconcile, drift count
cfgd daemon uninstall  # stop and remove the Windows Service
```

Requires running in an elevated (Administrator) prompt for install and uninstall. `cfgd daemon status` works without elevation.

#### Logging on Windows

cfgd writes daemon logs to a file by default and can mirror them into the Windows Event Log on demand. Both sinks are supported; pick whichever fits how you operate the host.

**File log (default).** The service writes its structured `tracing` stream (every daemon log line) to the service account's `%LOCALAPPDATA%\cfgd\daemon.log`; anything printed to stdout or stderr outside that stream is not captured, since a Windows service has no console. `cfgd daemon install` registers the service as `LocalSystem`, so the file is `%SystemRoot%\System32\config\systemprofile\AppData\Local\cfgd\daemon.log` (`C:\Windows\...` on a default install); the install prints that path and reports it as `path` under `-o json`. Open with `Get-Content`, `notepad`, your editor, or stream over PSRemoting:

```powershell
Get-Content -Wait -Tail 200 $env:SystemRoot\System32\config\systemprofile\AppData\Local\cfgd\daemon.log
```

Change the service's logon account (Services → cfgd → Properties → Log On) if you want logs under that account's profile instead; the log then moves to that account's `%LOCALAPPDATA%\cfgd\daemon.log`.

**Event Log (opt-in).** Mirror the same stream into Event Viewer / Windows Event Forwarding / SIEM ingestion by setting:

```yaml
# cfgd.yaml
spec:
  daemon:
    windowsEventLog: true
```

Then run `cfgd daemon install` (or `uninstall` then `install`, if the service was already registered). Install does two things when the flag is set:

1. Bakes `--enable-event-log` into the service binPath, so the daemon installs a second `tracing` Layer that writes to the `cfgd` Event Log source on every event.
2. Creates `HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\cfgd` pointing `EventMessageFile` at `%SystemRoot%\System32\EventCreate.exe`, which is what makes Event Viewer show your messages cleanly instead of "The description for Event ID 1 cannot be found." Both writes require elevation; `cfgd daemon install` already runs elevated, so no extra step is needed.

Once the service is reinstalled, find cfgd events in:

```
Event Viewer → Windows Logs → Application → Source: cfgd
```

…or query from the command line:

```powershell
Get-WinEvent -LogName Application -ProviderName cfgd -MaxEvents 50
```

`Get-WinEvent` works against remote machines too (`-ComputerName host`), which is why this path matters for fleet ops.

**Mode switching.** The flag is read at install time. Flip it by editing `cfgd.yaml` and running:

```sh
cfgd daemon uninstall
cfgd daemon install
```

For ad-hoc testing without reinstalling, set `CFGD_WINDOWS_EVENT_LOG=1` in the running process's environment: the daemon consults both the CLI arg and the env var on every start.

`cfgd daemon uninstall` removes the Event Log registry source automatically, so reverting to file-only is also a single command pair.

| Need | Sink |
|---|---|
| Solo developer machine, `Get-Content` workflow | File only (default) |
| Enterprise fleet → SIEM ingest | File + Event Log |
| WEF central collector | File + Event Log |
| Admins look at Event Viewer for service health | File + Event Log |

The two are additive: enabling Event Log never disables the file appender, so file-based diagnostics keep working even if the Event Log channel is full or filtered upstream.
