# Reconciliation Model

cfgd follows the same pattern as Kubernetes controllers: declare desired state, diff against actual state, generate a plan, apply it, watch for drift. You never tell cfgd "install ripgrep": you declare "ripgrep should be installed" and cfgd figures out what needs to change.

![cfgd catching and healing drift](../demo/cfgd-drift.gif)
*A file edited outside cfgd is caught by `cfgd status`, explained by `cfgd diff`, and healed by `cfgd apply`.*

## Phases

Apply runs in a fixed phase order:

1. **Modules**: modules skipped because they do not apply to this host (a `platform:` gate that excluded it), reported before any work starts
2. **Pre-Scripts**: `preApply` or `preReconcile` hooks (context-dependent)
3. **Bootstrap**: everything the run needs before it can install anything. Refresh the index of each package manager that keeps one, provision the managers that are missing (and install the tools their installers shell out to), then write env vars, shell aliases, and the PATH entries cfgd recorded as its own for a package manager (bootstrapped by cfgd, or a prefix cfgd created for it during an install) to `~/.cfgd.env`, and inject shell rc source lines
4. **Packages**: install/uninstall across all package managers
5. **Files**: copy, template, set permissions
6. **System**: shell, macOS defaults, launch agents, systemd units, gsettings, kdeConfig, xfconf, environment, Windows registry, Windows services, sysctl, kernelModules, containerd, kubelet, apparmor, seccomp, certificates
7. **Secrets**: decrypt SOPS files, resolve external provider references
8. **Post-Scripts**: `postApply` or `postReconcile` hooks, `onChange` hooks

**A module's work applies in the phase whose kind it is.** A module's packages are in
`Packages` beside the profile's, its files in `Files`, its lifecycle scripts in
`Pre-Scripts`/`Post-Scripts`. The `Modules` phase holds only the modules that were skipped,
so `cfgd apply --phase files` deploys module-sourced files, and `--phase packages` installs
module-declared packages.

**Files precedes System** so a file is on disk before anything that consumes it: a unit file
deployed through `files:` exists before `systemctl enable` names it.

Within a phase, work is grouped by **owner** (the thing that declared it), and each group
is labelled `kind:name`:

| Owner | Means |
|---|---|
| `profile:<name>` | declared by the active profile |
| `module:<name>` | declared by that module |
| `cfgd:managers` | package-manager work cfgd runs on its own initiative: an index refresh, a manager it provisions, a tool that provisioning needs |
| `cfgd:env` | the env files cfgd writes whole (`~/.cfgd.env`, `environment.d`, the macOS LaunchAgent) |
| `cfgd:shell` | the source lines cfgd plants in the shell rc files you own |
| `cfgd:session` | the live-session refresh |

Groups read profile-first, then `cfgd:`, then modules by name. cfgd's own four groups
read producer-before-consumer: `cfgd:managers` creates the binaries, `cfgd:env` writes the
files that say where they live, `cfgd:shell` plants the line that reads those files into a
shell you own, `cfgd:session` broadcasts it. **Execution order in `Packages` is
deliberately not the displayed order**: module-owned package work runs first, then
profile-owned package work, so a module's dependency is present before a module's own
hooks need it. `Bootstrap` is the other exception: its `cfgd:managers` group is a
graph, described below. In `Files`, an edit runs after whatever writes the same file whole:
when a profile or a module deploys a file and another `strategy: Patch` entry changes it, the
content is written first and the patch is applied to it. The source line of an rc file your
config also deploys runs there too, still under `cfgd:shell` and still picked by
`bootstrap.shell`. Everywhere else, execution follows the displayed order.

Those three tiers are also a barrier: a tier starts only once every action in the tier
above it has *finished*. Inside a tier, package work runs **concurrently, one lane per
package manager family**, so `brew install` and `apt install` proceed at the same time
while a single manager still runs one operation at a time. Each row's `(23.8s)` is that
lane's own span; the closing line's total is wall-clock time and says so (`(278.2s wall)`),
which is why the rows of a concurrent phase can add up to more than the run took. A *family* is the managers
sharing one binary: `brew`, `brew-tap` and `brew-cask` are three names for one `brew`, so
they share a lane and cfgd never runs two `brew` processes at once. Three more rules narrow
that:

- A module's packages wait for the packages of every module it `depends` on.
- An action for a manager cfgd has to install first drains the phase: it runs alone, and
  nothing else starts until it finishes, because the install changes `PATH` for everything
  after it.
- An owner already holding a lane takes a second one only after every other owner with
  ready work has taken one, so two modules share the machine rather than one filling it.
  A lone owner still fills every lane.

The concurrency bound is the number of distinct manager families with work in the phase.
There is nothing to tune: a machine that declares only `brew` packages still runs one
`brew` at a time, and one that declares `brew`, `apt` and `cargo` runs three.

Index refreshes and manager provisioning are actions in the `Bootstrap` phase, named in
the plan and reported where they ran; see [packages.md](packages.md#index-refresh). A run
that filters that phase out does not refresh behind your back: the refresh belongs to the
phase you excluded, and a run narrowed some other way (a per-module daemon tick, a
package awaiting a source decision) keeps only the refreshes its surviving work reads.
A refresh that fails is a warning and never fails the run.

Those actions are a **graph**, not a list, and they run across the same family lanes: an
index refresh, a tool the provisioning shells out to, and the provisioning itself are
edges cfgd plans (`apt(index) → curl(tool) → brew → npm`), and everything whose edges are
satisfied runs at once. The "runs alone" rule above does NOT apply here: it exists to
serialize around an install that changes `PATH` mid-`Packages`, and a manager that is
missing is exactly what this phase is for. What still holds is one operation per manager
family, so two nodes never drive one binary at once. **A node whose dependency failed
never runs**: it is reported as a failure naming the root cause (`did not run — brew
failed earlier in this phase`), never as a silent success. `cfgd:env`, `cfgd:shell` and
`cfgd:session` run after that group finishes, in order, because they publish what it created.

On a terminal the live region **is** the phase's tree, drawn while it happens: each
action takes a row the moment the scheduler has something to say about it, and that row
then changes state in place (waiting, running with its command's output beneath it,
settled) without ever moving.

```text
Phase: Bootstrap
  cfgd:managers
    ✓ refresh apt index                       (9.5s)
    ⠹ provision brew via homebrew installer
        ==> Downloading and installing Homebrew…
    ○ provision pipx via apt — waiting on refresh apt index
```

A row held back is dimmed and names the row holding it, with a verb that names the relation.
A row behind something it needs is `waiting on` it: a node it depends on (`provision npm via
brew — waiting on provision brew via homebrew installer`), or its family's source
registration, which runs first because the formula may only exist in the repository the tap
adds (`brew install shelly-cli — waiting on brew-tap install tj-smith47/tap`). A row that only
needs its family's lane is `queued behind` the action occupying it (`brew-cask install
firefox — queued behind brew install neovim`), depending on nothing that action produces. A node held behind more than one edge
names the last of them to finish, so the line never has to take back what it said. A line
with no action in front of it (`waiting on modules`) stands for its whole group, held by
the tier barrier. Waiting is a live state only: it is never logged, never in `-o json`,
and never in the scrollback a settled row leaves behind.

Rows are appended in dispatch order and settle in place, so **the order you read is the
order the work started**, whatever order it finished in. What scrolls into the permanent
scrollback reads in exactly the order the screen did.

On a terminal too short for the phase, settled rows give up their screen lines so the
running rows at the foot stay visible. A single muted line at the top says how many are
in that state:

```text
  … 5 settled rows held for commit
  cfgd:managers
    ⠹ brew install neovim
    ⠹ cargo install just
```

No line is lost: every held row is still written to the scrollback, in dispatch order,
once the rows ahead of it commit, and the count falls as they land. Running rows and
group headings are never given up, and the count also covers an action that never got a
line at all, such as one swept before it ran by a failed dependency. Each group's heading
is written once: it opens as that group's first action is dispatched and stays open until
the group can gain no more rows, so a late-arriving row is still filed under its owner.

Off a terminal (a pipe, a log, `-o json`, `--quiet`) nothing is drawn live; the phase
writes its tree in plan order when it closes.

Each phase can be applied independently with `cfgd apply --phase <name>`; `--phase modules`
selects every module-owned action in every phase. A phase-scoped apply only touches the
surfaces that phase owns: manager provisioning and index refresh both belong to the
`Bootstrap` phase, so `--phase packages` performs no manager work at all: an install
whose manager is not yet available is reported as blocked on it rather than bootstrapping
it on the spot.

A full apply needs no second run for that: the plan already folds a to-be-provisioned manager's
declared PATH directories into the `Bootstrap` phase's `~/.cfgd.env` write, so for most
managers the file is correct before `Packages` even runs. The one manager whose install location
is only knowable once its bootstrap finishes (npm's global prefix) still converges inside the same
apply: cfgd re-derives the file once every phase completes and the real directory is recorded.

**What a `postApply` script sees in the env files.** The `Bootstrap` phase runs long before
`Post-Scripts`, so every `spec.env` value cfgd could resolve up front is already in `~/.cfgd.env`
when a post-script reads it. The re-derivation described above is the exception: it runs after
*every* phase, `Post-Scripts` included, because its two inputs only exist once the phases have run
(a value resolved from a `secrets:` reference, decrypted in the `Secrets` phase, and a package
manager's real install directory when it differs from what the plan declared).
A `postApply` script that reads `~/.cfgd.env`, `~/.config/environment.d/cfgd.conf` or a shell rc
file for one of those two therefore observes the file as it was *before* this run's re-derivation,
and sees the new value only from the next run on. Read a secret-backed variable in a post-script
through the secret itself rather than through the generated env file.

## Apply vs Reconcile Context

cfgd distinguishes between user-initiated apply and daemon-initiated reconciliation:

- **Apply context** (`cfgd apply`, `cfgd plan`): runs `preApply`/`postApply` hooks
- **Reconcile context** (daemon auto-reconcile): runs `preReconcile`/`postReconcile` hooks

Both contexts run `onChange` hooks when actions produce changes. `onDrift` hooks fire only in the daemon's drift detection path, before any reconciliation plan is generated.

The context also reaches `spec.backups[]` hooks as `$CFGD_CONTEXT`: a backup fired by the daemon's [schedule timer](backups.md#daemon-scheduling), or taken before the daemon applies drift, sees `reconcile`, one run by `cfgd apply` or `cfgd backup run` sees `apply`. The engine itself is the same either way.

Use `cfgd plan --context reconcile` to preview what the daemon would run.

## Plan Output

`cfgd plan` (or `cfgd apply --dry-run`) shows the full plan before any changes. Use `-o json` for structured output in CI pipelines.

```
Plan
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  work
  Modules  nvim
  Phases   Bootstrap, Packages, Files, System, Post-Scripts

Backups (run on apply)
  ◉ mydata

Phase: Bootstrap
  cfgd:managers
    - refresh brew index
    - provision nix via nix installer

Phase: Packages
  profile:work
    - brew install extra-tool
    - nix install hello
  module:nvim
    - brew install neovim (0.12.4)

Phase: Files
  profile:work
    - create ~/.gitconfig
  module:nvim
    - deploy 2 files
      ~/.config/nvim/init.lua      — symlink
      ~/.config/nvim/lua/opts.lua  — symlink

Phase: System
  profile:work
    - set sysctl.net.core.somaxconn: 4096 → 8192
  module:nvim
    - set git.core.editor: vim → nvim

Phase: Post-Scripts
  module:nvim
    - postApply: nvim --headless "+Lazy! sync" +qa

◉ 10 actions planned
```

The header block states the scope every line below is read against: which
config and profile produced the plan, which modules are in play, which phases
hold in-scope work, and, on an executing run (`cfgd apply`), an
`Actions  N planned` row in place of the closing count.

That row is a promise made before the first action runs, so it can only ever
state what the plan knew. A run may discover work on the way: a secret whose
value resolved mid-apply, the PATH directory a package manager only reports once
its install finished, an `onChange` hook whose condition is whether this very run
changed anything. That work is not folded into the promised count, which would
leave the header and the rollup reporting two different numbers; it is a class of
its own, stated after the planned ones, and split the same three ways they are:
what changed the machine, what changed nothing, and what failed, one line each at
its own role.

```console
✓ Apply complete — 1 action succeeded (0.4s wall)
✓ 3 env surfaces converged after the plan
∅ 1 env surface changed nothing after the plan
✗ 1 onChange hook failed after the plan
```

An env surface is one file or one rc source line your shells read, plus the live
session itself, so one late variable reaches the machine as several surfaces: the
count is of surfaces rewritten, not of variables resolved.

The `Packages` bullets are the group order in miniature: the profile's own
installs, then `module:nvim`. Execution reverses those two (see the note above).

### The saved plan (`savedPlan`)

An unfiltered `cfgd plan` (or `cfgd apply --dry-run`) under any structured format
(`-o json`, `-o yaml`, and the `jsonpath`/`template` projections over them)
records one more key, `savedPlan`: the plan itself plus the four facts that say
whether it still describes this machine. `-o name` prints the context name on its
own line and exposes no payload key, so it projects nothing of this one.

| Field | What it holds |
|---|---|
| `plan` | The reconciler's own action graph, typed and serialized whole. `phases[]` is the rendered contract a reader scans; this is cfgd's own format, written for cfgd to read back. It spells its variants the way Rust tags them (PascalCase, externally tagged), where the rest of the payload uses camelCase. Build a `jq` expression on `phases[]`. |
| `configInputs` | Every file the derivation opened, each with the modification time and size it carried. A file that has since moved (or appeared, or gone) makes the plan stale. An entry carrying `"unreadable": true` is a directory the derivation could not list (or an entry whose type it could not read): nothing beneath it was stamped, so it always reads as moved and the plan is refused. The key is absent from every other entry. |
| `serial` | The id of the last apply recorded on this machine, or `0` when none has run. A later apply means the machine is no longer the one the plan was taken against. |
| `storeId` | The identity of the state store the plan was derived against, a UUID minted once when the store was created and kept inside it. A replay that opens another store (another `--state-dir`) is refused; the same store copied or moved to another directory keeps its identity. A plan made with no `state.db` present records `00000000-0000-0000-0000-000000000000` and replays against any store that has recorded no apply. |
| `profile` | The profile the run selected: `--profile`, `CFGD_PROFILE`, this machine's `spec.hostProfiles` entry, or `spec.profile`, in that order. A replay that selects another profile is refused. |

A filtered run records nothing here, and the key is absent (no null): the
plan file would otherwise state a scope a second time, once in its actions and once
in the flags that produced them. A run scoped by `--phase`, `--only`, `--skip`,
`--skip-scripts` or `--module` is therefore not recorded.

Neither is a run holding a withheld source decision, whatever flags it was given.
A pending, declined or rejected decision prunes actions out of the plan, and
answering it with `cfgd decide` writes decision rows only: no config file changes
and no apply is recorded, so none of `configInputs`, `serial` and `storeId` moves. A plan
recorded under a pending decision would otherwise replay after the answer with the
accepted resource silently missing. Answer the decisions, then plan again.

`savedPlan.plan` carries everything the plan carries, the generated env file's body
included. Treat a saved plan as exactly as sensitive as the config it was derived
from.

`cfgd apply --plan <file>` reads the payload back and runs it: see
[Applying a saved plan](cli-reference.md#applying-a-saved-plan). The four fields
above are what it refuses on, so the window a saved plan is good for is exactly
"nothing has changed, nothing has been applied, and the replay opens the same
store under the same profile". `configInputs` answers one more question first: the config file the replay
resolved has to be among the paths it lists, or the file is a plan written for
another machine picture.

## Filtering

```sh
cfgd apply --phase packages              # single phase
cfgd apply --phase modules               # every module-owned action, in every phase
cfgd apply --phase bootstrap.managers  # one owner group within a phase
cfgd apply --module nvim                 # nvim + deps, isolated from the profile
cfgd apply --module nvim --with-profile  # full profile PLUS nvim
cfgd apply --only packages.brew          # dot-notation filter (the brew manager)
cfgd apply --only packages.module:nvim   # a module's package work
cfgd apply --skip module:nvim            # one module, every phase
cfgd apply --skip cfgd:managers          # every index refresh and manager cfgd provisions
cfgd apply --skip bootstrap.shell    # write the env file, touch no rc file
cfgd apply --skip bootstrap.session  # skip the live-session broadcast
cfgd apply --skip bootstrap.brew     # skip one manager (family-collapsed)
cfgd apply --skip system.sysctl          # skip specific items
```

The owner segment (`module:nvim`) is what keeps a module named `brew` distinct from the
`brew` package manager: `--only packages.brew` selects the manager, `--only
packages.module:brew` selects the module. The pre-routing spellings `modules` and
`modules.<name>` still work and print a deprecation naming their replacement, as do
the phase's earlier spellings, `prerequisites` and `env`, which both still select
`bootstrap`.

`--phase`/`--skip`/`--only` also take the dotted grammar one level up, scoped to a
single phase: `<phase>.<selector>`, where the selector names an owner group
(`managers`, `env`, `session`: the three `Bootstrap` always carries), a
manager (family-collapsed, so `bootstrap.brew` also covers `brew-tap`/`brew-cask`,
but never a prerequisite tool a manager's installer merely depends on), or that
tool itself: `curl` is keyed on its own name, `bootstrap.curl`, not on
whichever manager needed it.
`bootstrap.managers` is the whole-group equivalent of `cfgd:managers`, scoped to
that one phase. Managers one mediator delivers by an ordinary package install share
a single node (`provision npm, pipx via apt`), and a manager selector still names
exactly one of them: `--skip bootstrap.npm` leaves `provision pipx via apt`
behind, `--phase bootstrap.pipx` provisions `pipx` alone. A selector is only valid scoped to `bootstrap`; naming one after
any other phase (`--phase packages.brew`) errors rather than silently matching
nothing, and points at the phase the selector actually belongs to.

Skipping a manager's bootstrap (`bootstrap.managers`, `bootstrap.brew`,
`cfgd:managers`) leaves the installs that needed a provisioned manager in the plan:
cfgd cannot drop those on your behalf, so it strands them, warns, and prints the
`--skip packages.<manager>` flags that would drop them too. A prerequisite tool that
existed only for the skipped manager's own bootstrap is pruned along with it, silently.
The opposite direction is silent too: dropping the last package install that named a
manager prunes that manager's now-purposeless bootstrap node with no warning, since
nothing in the plan needs it anymore.

`--only` never prunes for lack of consumers, in either case above: an `--only`
selector is explicit selection, so `--only bootstrap.managers` (the recovery
command the stranding warning itself prints) keeps every manager bootstrap node
even though it empties `Packages` of every install that used to justify them. The
consumer-prune is a `--skip`-side behavior only.

## Failure Handling

Failed actions within a phase do not abort the entire apply. They are logged, skipped, and reported at the end. A broken Homebrew tap does not prevent your SSH config from being placed.

## State Store

cfgd tracks state in a SQLite database at `~/.local/state/cfgd/state.db` (Linux; see the file-locations table in `configuration.md` for macOS/Windows). This is what lets cfgd detect drift, show history, and know what it is responsible for.

cfgd keeps the database readable by its owner only (on Windows also by `LocalSystem` and
Administrators, who can read every file): every command that opens it for writing takes other
users' access away, and warns with the file and the reason when it cannot. A command that cannot
read another user's database says so, and whose it is where the system tells.

**What cfgd tracks:**

| Category | What's stored | Used for |
|---|---|---|
| **Apply history** | Timestamp, profile, status (success/partial/failed), summary | `cfgd log`, rollback context |
| **Drift events** | What changed, expected vs actual value, whether it was resolved | `cfgd status`, daemon notifications |
| **Managed resources** | Every file, package, and setting cfgd is responsible for | Knowing what to diff on next reconcile |
| **Module state** | Per-module install time, package/file hashes, git source commits | Detecting when a module is outdated |
| **Source tracking** | Per-source fetch time, commit, version, sync status | Multi-source sync and conflict history |
| **Pending decisions** | Unresolved recommended/optional items from source updates | `cfgd decide`, daemon policy |
| **Scan stamps** | When the whole machine was last checked, and when each scoped (`--module`) check ran | Dating every `Synced` verdict a report renders |

### What dates a verdict

A `Synced` verdict is a claim about the machine, so a report may only make it
where a check actually covered the owner. cfgd keeps two stamps for that:

| Stamp | Written by | Covers |
|---|---|---|
| Machine-wide (`last_scan`) | `cfgd diff`, `cfgd verify`, `cfgd status --scan`, a profile-wide daemon tick | Every owner: modules, cfgd's env surfaces, the profile |
| Scoped (`scoped_scans`) | `cfgd diff --module`, `cfgd verify --module`, `cfgd status <module> --scan`, a per-module daemon tick (the module file-watch) | Every module of the chain that check resolved, keyed `module:<name>` |

An owner neither stamp covers reads `Applied` — the record's own fact, that
the last apply completed and nothing has looked since — rather than `Synced`.
A scoped check stamps its own chain and deliberately leaves the machine-wide
stamp alone: one module's files and packages are not evidence the machine was
checked, and `cfgd:env`, `cfgd:shell` and `profile:*` stay uncovered by it.
`cfgd:session` is covered by neither: no check re-reads a live session's
environment, so that row states `Applied` however recently you scanned. The daemon
answers the same way: a tick woken by one module's file watch dates that
module's scope, and only a profile-wide tick dates the machine.


### What a drift row names

Every producer of a drift row (the daemon's reconcile tick, `cfgd status --scan`,
`cfgd diff`, `cfgd verify`) writes the same identity for the same finding, and an
apply clears the rows for the work it just did. One row stands for one thing you
can check:

| Kind | Row identity | Example |
|---|---|---|
| Module file | `<module>/<target>` | `nvim/home/u/.config/nvim/init.lua` |
| Package | `<manager>:<package>` | `brew:ripgrep` |
| System setting | `<configurator>.<key>` | `sysctl.net.ipv4.ip_forward` |
| Managed file | the target path | `/etc/hosts` |

A module that declares five files has five rows, not one: a row that stood for a
whole module could never be cleared by a per-file check, so a module you had just
deployed kept reporting drift. A module's packages are rows of the package kind
for the same reason, spelled exactly as a package you declared in a profile is:
the check that clears them is the same one. The package row is spelled in the
manager's own naming (a Go package `rsc.io/2fa` is `go:2fa`, the name `go list`
reports), so the producer that records the row and the check that clears it always
agree.

Scripts record no row either, a module's lifecycle hooks and a profile's own
lifecycle steps alike. Nothing checks a script body, so a planned script is work
the run is about to perform rather than a finding about the machine, and an owner
that declares only scripts reads as converged instead of drifted on every tick.
The script is still drawn as an action row under its own phase, and an apply that
runs it records its `Managed Resources` row. A tick whose whole plan is scripts
logs no drift, sends no drift notification and runs no `onDrift` hook; under
`driftPolicy: Auto` it still runs them, because applying a plan is work rather
than a finding.

### Rows an older daemon wrote

Before cfgd settled on the identities above, a reconcile tick could record a
whole-module row (`module|nvim`), a batched package row
(`package|brew:jq,ripgrep`), a row for a module's lifecycle hooks
(`module|nvim:script`), or a row for a profile's own lifecycle script
(`script|<body>`). Nothing writes any of those spellings now, and no check
can re-find one, so `cfgd status`, `cfgd diff` and `cfgd verify` leave them standing
rather than clearing a finding they never looked at — rendered beside the live
findings under their stored `expected`/`actual`, which keeps `cfgd status
--exit-code`, `cfgd diff --exit-code` and `cfgd verify --exit-code` all at `5`.
A `--module` run leaves standing only the rows its own scope owns (a bare
module id matching the module chain, a package id the module's own resolved
set claims); a row outside that scope is neither rendered nor priced by the
narrower check. The script rows are the exception, in both shapes: cfgd resolves
them when it opens a state store written by an older version, so nothing has to
clear them by hand. A
running daemon clears the rest on its next tick (the rows it can
no longer account for are resolved with the plan it just ran). On a machine
that never runs `cfgd daemon`, start it once in the foreground and stop it
after its first tick:

```bash
cfgd daemon run    # ctrl-c after the first reconcile
```

A block cfgd skipped (a package manager that is not available, a system
configurator this host does not have) keeps its row through an apply: the run did
not converge it, so nothing about it was proven. The next reconcile that can check
it is what clears it.

A module skipped whole (a platform gate) records no row at all, because nothing
under it was probed: the skip says
something about the host, not about a resource that diverged. Neither tree draws
a block for it: the header's `Modules` row names it and the reason
(`Modules  git, nvim (mac skipped: platform not matched (requires: macos))`),
so a daemon tick's closing count names only rows you can see. It is counted
nowhere either: the header's `Actions N planned`, the apply's rollup clauses and
that closing count all price the actions this run will attempt, and a module
skipped whole is not one. `-o json` still lists the skip under its phase, with
its kind and reason.

A module whose FILE work is refused is the opposite case, and reads differently
on purpose. When an entry declares `encryption.mode: Always` under a `Symlink`
or `Hardlink` strategy, or its source is not encrypted with the declared
backend, or the encryption check cannot run, cfgd will not deploy that module's
files — but the module itself is fine and its other phases proceed. That is a
finding you have to act on, so it is an action row like any other: counted by
`Actions N planned`, drawn under `Phase: Files` in both trees with its reason,
and settled by the apply as a warning-roled skip the rollup counts.

```
Phase: Files
  module:ssh
    ⚠ cannot deploy files — file ~/.config/cfgd/modules/ssh/id_rsa requires encryption (backend: sops) but is not encrypted
```

It still records nothing: cfgd refused to write the files rather than finding
them diverged, so there is no `Managed Resources` row and no drift row under it.
`-o json` spells it as its own action kind (`refuse`). The module counts as
drifted for as long as the refusal stands, so a daemon tick fires its `onDrift`
hook every interval until the source is encrypted (or its strategy stops
demanding encryption): the declared files are not on the machine and no tick
will put them there, which is the standing divergence the hook exists to
announce.

The same holds for an action this host declined outright — the live-session
publish on a box with no session manager. It is drawn in the plan and apply
trees with its reason, but it put nothing on the machine, so it leaves no
`Managed Resources` row and `cfgd status` lists no `cfgd:session` owner there.

## Provenance Tracking

When using [multi-source config](sources.md), every action carries an `origin` field so the
plan shows where each change comes from. A source-delivered action ends with ` <- <source>`;
your own declarations carry no suffix, because "local" is the absence of a source rather
than a source of its own:

```
Phase: Packages
  module:dev-tools
    - brew install ripgrep (15.2.0) <- team
  module:localmod
    - brew install jq (1.8.2)
```

The suffix is carried by each action rather than by the owner heading, so a plan mixing
local and source-delivered work reads its provenance line by line.
