# CLI Reference

Complete command reference for `cfgd`. All commands respect [global flags](configuration.md#global-flags).

**Every top-level command has an entry here**, and each entry is the same depth: what the command
does in a sentence, a synopsis of its subcommands and arguments, the flags that are specific to it,
and a link to the topic document when one exists. Global flags are listed once, in
[Configuration](configuration.md#global-flags), and are never repeated per command. Semantics
(what a backup run does when a hook fails, how a source's constraints are enforced) live in the
topic document, which links back here; this file does not restate them. `cfgd help <command>` and
`cfgd <command> --help` print the same synopsis from the binary itself.

The closing `→` pointers in the transcripts below are usage hints, and they render only when
`--hints`, `CFGD_USAGE_HINTS=true` or `spec.output.usageHints: true` asks for them (see
[Configuration](configuration.md#global-flags)). A refusal's remediation, the next step a run
closes on when it did not fully succeed, and the note rows a run leaves behind render either way.

## Core Commands

### `cfgd generate`

AI-guided configuration generation. Interactively scans your system and generates organized cfgd profiles and modules.

#### Usage

```sh
cfgd generate                      # Full flow: scan, propose structure, generate all
cfgd generate module <name>        # Generate a module for a specific tool
cfgd generate profile <name>       # Generate a profile
```

#### Flags

| Flag | Description |
|---|---|
| `--model <model-id>` | Override AI model (default: from config or `claude-sonnet-5`) |
| `--provider <name>` | Override AI provider (default: claude) |
| `--scan-only` | Only scan dotfiles and shell config; print findings without AI generation |
| `--shell <name>` | Shell to scan for aliases and exports (default: auto-detect from `$SHELL`) |
| `--home <path>` | Home directory to scan (default: `$HOME`) |

The AI scans your installed packages, dotfiles, shell config, and system settings, then proposes a cfgd module and profile structure. Each generated file is shown to you for review before it is written. You can accept, reject, or give feedback. The session ends when all modules and profiles have been written or you exit.

Requires `ANTHROPIC_API_KEY` set in your environment, or `spec.ai.apiKeyEnv` in `cfgd.yaml` to name the environment variable holding the key.

See [ai-generate.md](ai-generate.md) for the full walkthrough, MCP server setup, and troubleshooting.

### `cfgd mcp-server`

Start the MCP server for AI editor integration. Exposes cfgd's scan, inspect, and write tools over the Model Context Protocol (JSON-RPC stdin/stdout).

```sh
cfgd mcp-server
```

The server runs until stdin is closed. Configure your AI client to launch it automatically rather than running it directly. See [ai-generate.md](ai-generate.md#mcp-server-setup) for Claude Code and Cursor setup.

### `cfgd mcp`

Serve cfgd's own CLI as MCP tools, so an assistant can run cfgd rather than only write config for it. Distinct from `cfgd mcp-server`, which serves the generation toolset.

```sh
cfgd mcp claude enable       # register with Claude Desktop (also: vscode, cursor, zed)
cfgd mcp start               # stdio
cfgd mcp stream --port 8080  # streamable HTTP
cfgd mcp tools               # export the tool list to mcp-tools.json
cfgd mcp tools --groups      # list the command groups
```

Serves the `core` group (12 reconcile tools) by default. `--group` / `--command` / `--tool` widen it, the matching `--hide-` flags narrow it, and `--all` serves every group. `cfgd mcp tools --groups` lists the groups and their tool counts. See [Serving the CLI itself](ai-generate.md#serving-the-cli-itself).

### `cfgd init`

Initialize a new cfgd configuration repository.

```sh
cfgd init                                          # interactive setup in current directory
cfgd init ~/dotfiles                               # scaffold in specific directory
cfgd init --from you/config                        # GitHub shorthand for owner/repo
cfgd init --from git@github.com:you/config.git     # clone and scaffold
cfgd init --from https://gitlab.example.com/you/config.git  # any git host
cfgd init --from ~/existing/config                 # use local config directory
cfgd init --from <source> --branch dev                # specify branch
cfgd init --from <source> --apply-profile work-mac    # clone, activate profile, apply
cfgd init --from <source> --host-profile laptop       # clone, bind this machine to an entry
cfgd init --from <source> --apply-module nvim         # clone, apply one module
cfgd init --from <source> --apply --yes --install-daemon  # full one-liner bootstrap
cfgd init --from <source> --apply --yes --on-conflict fail  # stop at the first stranger
```

`--from` accepts any git URL, a local path, or the GitHub shorthand `owner/repo`,
all equally supported. Only a bare `owner/repo` is expanded, and an existing path
always wins over the shorthand: run inside a directory that holds `you/config`,
`--from you/config` means that directory. A first segment carrying a dot
(`gitlab.example.com/you/config`) is a URL for that host and is passed through
untouched; a dotless first segment cannot be told from a GitHub owner by the
value alone, so name a host like `gitserver` with a scheme
(`http://gitserver/config`). The same rule applies everywhere cfgd takes a
repository reference: `cfgd apply --from`, `cfgd plan --from`,
`cfgd source add`, `cfgd source replace` and `cfgd module registry add`.

| Flag | Description |
|---|---|
| `[path]` | Target directory (default: current directory) |
| `--from <url\|owner/repo\|path>` | Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path to an existing config directory holding a `cfgd.yaml` or `cfgd.toml` (an existing path wins over the shorthand) |
| `--branch <name>` | Git branch to clone (default: the remote's default branch) |
| `--name <name>` | Config name in metadata (default: directory name) |
| `--apply` | Apply configuration after scaffolding. It asks first; without a terminal, or under `-o json`, pass `--yes`, or `init` exits `1` (`confirmation_required`) before it clones or writes anything |
| `--dry-run` | Print what the run would clone or create, and with `--apply`/`--apply-profile`/`--apply-module` what it would apply, without doing any of it. A `--from` repository is cloned into a temporary directory the run removes, and the preview reads it there; nothing is created at the destination. The preview plans against the profile `--apply-profile` names and leaves an existing config document as it was: neither the fields the running build would add nor `--name` / `--theme` are written. It creates no `state.db`, and `--install-daemon` installs nothing under it |
| `--apply-profile <name>` | Activate and apply a specific profile (implies --apply, exits `6` if not found). Under `spec.hostProfiles` it sets the entry this machine runs, as `cfgd host set` does, and leaves `spec.profile` alone. As with `cfgd apply`, a file cfgd deployed that the config no longer declares is [taken back](safety.md#files-taken-out-of-the-config) |
| `--host-profile <entry>` | Bind this machine to the `spec.hostProfiles` entry named (matched case-insensitively). An entry the config does not declare is refused with the ones it does (`not_found`, exit `6`), and a config declaring no `hostProfiles` is refused as `no_host_profiles` |
| `--apply-module <name>` | Apply a specific module (repeatable, implies --apply, errors if not found) |
| `--on-conflict <ask\|backup\|overwrite\|skip\|fail>` | What the `--apply` step does with a target that already holds a file cfgd never wrote (default `ask`; see [`cfgd apply`](#unmanaged-files-at-a-managed-target)) |
| `--install-daemon` | Install daemon service after init. The unit carries `--profile` only when the global `--profile` was given, as `cfgd daemon install` does; otherwise the daemon selects the profile from the config on every tick |
| `--theme <name>` | The global flag: on `init` it is also written to the config's `spec.output.theme`, an override on an existing or cloned config, on either side of `init` (default, dracula, solarized-dark, solarized-light, nord, monokai, adventure-time, catppuccin-mocha, gruvbox-dark, tokyo-night, one-dark, minimal). An exported `CFGD_THEME` themes the run and is not written |

A `--branch` the remote does not have is refused (`not_found`) and leaves no clone
behind, so the next run can name another.

`init` never writes over a config directory that already has a `cfgd.yaml` or
`cfgd.toml`: it reports `Already initialized at <dir>` and neither clones nor
re-scaffolds. With `--from` and a named destination, the run continues to the
`--apply` / `--apply-module` step against the existing config; `--name` /
`--theme` are applied as overrides.

Under `spec.hostProfiles`, `init` settles which entry this machine runs before
the `--apply` step reads the config. `--host-profile` names it. Without the flag,
an entry the machine is already bound to, or the one its short hostname matches,
is used; when nothing matches and a terminal can be asked (no `--yes`), `init`
asks which entry this is; otherwise it binds nothing, runs `spec.profile` and says
how to bind:

```
⚠ no spec.hostProfiles entry matches this machine's hostname (mbp-2), so it runs spec.profile; bind it with `cfgd host bind <entry>`
```

The binding is recorded once the run has opened its state store, after a refusal
could still stop it, so a refused run writes no `state.db`. Under `--dry-run` the
named entry chooses the profile for the preview and nothing is recorded.
`--host-profile` with `--apply-profile` binds the entry, then sets it to the
profile named. Under `-o json` the payload carries the entry this machine runs as
`hostProfile` beside `targetDir`. `--apply-profile` on a machine running no entry is refused
(`host_unbound`): there is no entry to set.

A repository or directory carrying a `cfgd.toml` is read and written as TOML at
every step: outside `--dry-run`, `--name`, `--theme` and the profile
`--apply-profile` activates are written into that file, in the order it declares
its keys, and no `cfgd.yaml` is created beside it.

Once the config is on disk, `init` aligns it to the running build before its
`--apply` step reads it, by the same check and rules as
[`cfgd config migrate`](#cfgd-config-migrate) describes: `--yes` writes each field
the document does not declare, an interactive run is asked, and a run with no
terminal reports them. A document `init` has just cloned is left as committed: the
fields it lacks are reported, `--yes` or not. Under `--dry-run` the check adds no field to the document,
whatever the policy or `--yes`, answering `Prompt` and `Update` the way `Warn`
does.

With `--from` and **no** destination named, the config lands in the default
config directory:

| Platform | Default config directory |
|---|---|
| Linux, FreeBSD | `~/.config/cfgd` |
| macOS | `~/.config/cfgd` when it exists, else `~/Library/Application Support/cfgd` |
| Windows | `%APPDATA%\cfgd` |

`$XDG_CONFIG_HOME/cfgd` takes its place on every platform when that variable is
set. cfgd refuses when the directory is already somebody's: it holds a
`cfgd.yaml` or `cfgd.toml`, it is a symlink, or it holds anything besides the
state and runtime directories cfgd itself keeps there (macOS). The clone leaves
those as they are:

```
✗ Refusing to write into the default config directory ~/.config/cfgd: it already holds a cfgd.yaml.

→ Name a destination, or point --config at the config you want this run to use:
  $ cfgd init <dir> --from <source>
  $ cfgd apply --from <source> --config <dir>/cfgd.yaml
```

The refusal exits `1` and covers every verb that materialises a config from
`--from`: `cfgd init`, `cfgd apply` and `cfgd plan`. `--config <dir>/cfgd.yaml`
names the destination for the latter two, whether or not that file exists yet.
The question is asked about the directory rather than the path: a `--config`
that walks back into the default directory (`~/.config/cfgd/../cfgd/cfgd.yaml`)
or names what it is a symlink to is refused under the same rule.

Under `-o json` it carries the stable kind `config_dir_occupied`:

```json
{
  "destination": "~/.config/cfgd",
  "error": "config_dir_occupied",
  "finding": "it already holds a cfgd.yaml",
  "name": "~/.config/cfgd"
}
```

See [bootstrap.md](bootstrap.md) for the full init flow.

### `cfgd apply`

Apply the configuration plan.

```sh
cfgd apply                              # apply with confirmation
cfgd apply --dry-run                    # preview without applying
cfgd apply --yes                        # skip confirmation (required without a terminal, or under -o json)
cfgd apply --phase packages             # single phase
cfgd apply --phase modules              # every module-owned action, in every phase
cfgd apply --phase bootstrap.managers   # one owner group within a phase
cfgd apply --module nvim                # nvim + deps, isolated from the profile
cfgd apply --module nvim --module tmux  # union of both, still isolated
cfgd apply --module nvim --with-profile # full profile PLUS nvim
cfgd apply --only packages.brew         # dot-notation filter (the brew manager)
cfgd apply --only packages.module:nvim  # a module's package work
cfgd apply --skip module:nvim           # one module, every phase
cfgd apply --skip cfgd:managers         # every package-manager bootstrap
cfgd apply --skip bootstrap.shell       # write the env file, touch no rc file
cfgd apply --skip bootstrap.session     # skip the live-session broadcast
cfgd apply --skip bootstrap.brew        # skip one manager (family-collapsed)
cfgd apply --skip system.sysctl         # skip specific items
cfgd apply --skip-scripts               # apply without running any hooks
cfgd apply --yes --on-conflict backup   # copy every stranger aside, then write
cfgd apply --yes --on-conflict fail     # refuse to touch a file cfgd never wrote
cfgd apply --plan plan.json             # run the plan `cfgd plan -o json` recorded
cfgd apply --from acme/cfgd-config --host-profile laptop --yes  # bind to an entry
```

| Flag | Description |
|---|---|
| `--from <url\|owner/repo\|path>` | Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path to an existing config directory holding a `cfgd.yaml` or `cfgd.toml` (an existing path wins over the shorthand). The run reads the config document a local directory holds in place; after a clone it reads the `cfgd.yaml` or `cfgd.toml` the repository brings, unless `--config` names a file of another name |
| `--host-profile <entry>` | With `--from`: bind this machine to the `spec.hostProfiles` entry named in the config the run materialises. An unknown entry is refused with the ones the config declares (`not_found`, exit `6`) before any state is written. Under `--dry-run` the entry chooses the profile for the preview and no binding is recorded |
| `--dry-run` | Preview changes without applying (supports `-o json`) |
| `--phase <name>` | Apply only a specific phase; takes a dotted `<phase>[.<selector>]` path (see below) |
| `--module <name>` | Resolve and apply ONLY this module and its dependencies, isolated from the active profile: the profile's packages, files, system settings, secrets and scripts are left out. When this module declares a variable or an alias, the env files are written whole: they carry the variables and aliases of the profile, its modules and any module applied by name that the files already hold, and a secret's variable keeps the value it has there. With no profile selected they carry those of every module you have applied, until it is deleted. When the selected profile does not load, a warning names it and the error, and the files keep every other variable they hold. A config file that does not load ends the run with exit code `4`. The profile's schedule-less [backups](backups.md#cli) still run before the first change. A source's constraints are checked on the modules the run takes; what its profile delivers does not stop the run. Repeatable: unions several modules |
| `--with-profile` | Apply the active profile and the `--module` names together. An error without `--module` |
| `--skip <path>` | Skip items by dot-notation path (repeatable) |
| `--only <path>` | Apply only items matching dot-notation paths (repeatable) |
| `--skip-scripts` | Skip all script hooks (pre/post/onChange) |
| `--context <ctx>` | `apply` (default) or `reconcile` — selects which hooks run |
| `--shell <auto\|sh\|bash\|zsh\|pwsh\|cmd>` | Force every *inline* lifecycle script under this interpreter, overriding each entry's own `shell:`. File and shebang scripts are unaffected. For debugging a script that behaves differently under another shell |
| `--on-conflict <ask\|backup\|overwrite\|skip\|fail>` | What to do with a managed target that already holds a file cfgd never wrote (default `ask`) |
| `--plan <file>` | Run the plan `cfgd plan -o json` recorded, with no second planning pass (see [Applying a saved plan](#applying-a-saved-plan)). Every flag that would narrow or re-aim the run is refused with it: `--from`, `--host-profile`, `--phase`, `--skip`, `--only`, `--module`, `--with-profile`, `--skip-scripts`, `--context` |

#### What the closing rollup accounts for

The header's `Actions  N planned` row is what the plan promised, and the rollup's
`succeeded` / `skipped` / `failed` counts partition exactly that number. Some work
only the run can discover: a secret whose value resolved during the apply, the PATH
directory a package manager reports once its install finished, an `onChange` hook
whose condition is whether this very run changed anything. None of that is in the
plan, so it is never folded into the promised count; it states itself after the
planned classes, split the same three ways they are (changed the machine, changed
nothing, failed), one line each at its own role.

```console
Phase: Change Hooks
  profile:work
    ✓ onChange: scripts/reload.sh (0.1s)

✓ Apply complete — 1 action succeeded (0.4s wall)
✓ 3 env surfaces converged after the plan
∅ 1 env surface changed nothing after the plan
✓ 1 onChange hook ran after the plan
```

The hooks themselves render in a `Change Hooks` group between the planned phases and
the rollup, styled as a phase even though no plan holds them, each under the owner
that declared it, the same way the daemon's `onDrift` hooks open a `Drift Hooks` group.

`-o json` prices it the same way: `total` is the planned count, `succeeded`,
`skipped` and `failed` partition it, `notAttempted` and `afterPlan` sit outside it.
`afterPlan` is the whole class, and because that mode prints no rollup the split
travels with it as `afterPlanSkipped` and `afterPlanFailed`; the remainder
converged. Each of the three is absent on a run that had none of that outcome, so
a clean apply carries no after-plan field at all.

`status` (and the `Last Apply` result `cfgd status` and `cfgd log` show) is one of:

| `status` | Meaning |
|---|---|
| `success` | No action failed. |
| `partial` | At least one action was applied and at least one failed. |
| `failed` | At least one action failed and none was applied, or a hook ended the run. An action that found nothing to change does not count as applied. |
| `aborted` | A signal stopped the run between two actions. |

A run that ends early keeps everything it did: the files, packages and settings it
applied are recorded as managed, so `cfgd status` lists them and `cfgd rollback` can
undo them. The stored summary counts the actions it never reached (`notRun`) and names
the hook that ended it (`stoppedBy`), as `cfgd log` shows:

```text
2 succeeded, 1 after the plan (stopped by onChange: make reload)
```

A module whose work the run did not finish keeps the state the run before it left.

A [backup unit](backups.md#cli) that fails on an otherwise successful apply makes it `partial`. One
whose source is unchanged, or does not exist until this apply creates it, does not.
Both `partial` and `failed` exit `7`.

#### Unmanaged files at a managed target

A target that already exists but that cfgd has never written (your own `.zshrc`,
a config another tool dropped) is a **conflict**. `--on-conflict` decides what
happens to it:

| Policy | What happens |
|---|---|
| `ask` (default) | Prompt per file. With `--yes`, under `-o json`, or with no terminal at stdin, resolves to `backup` |
| `backup` | Copy the file to `<target>.cfgd-backup`, then write the managed version. A file over 10 MB that cfgd manages is copied too when no record says what cfgd left there; see [File Backups](safety.md#file-backups) |
| `overwrite` | Write the managed version, keeping no copy beside it. A file `cfgd rollback` could not put back (unreadable or over 10 MB) is left as it is and that action fails; see [File Backups](safety.md#file-backups) |
| `skip` | Leave the file alone — content *and* permissions; the action is reported as skipped |
| `fail` | Abort the apply (exit `1`) without touching anything |

The prompt offers the same four outcomes, so nothing is reachable only by
re-running with a flag:

```console
$ cfgd apply
⚠ Target exists as unmanaged file: ~/.zshrc
? How should cfgd handle this file?
> Backup (copy to <target>.cfgd-backup, then overwrite)
  Overwrite (replace it, keeping no copy)
  Skip (leave the file untouched)
  Abort (stop the apply without touching the file)
```

Interrupting that prompt (Ctrl-C, or Esc) aborts the run; it is never read as
"nobody to ask" and resolved to `backup`.

The copy is reported on the action row that displaces the file, not as a line of
its own ahead of the run: one row per action, naming where the copy landed.

```console
$ cfgd apply --yes
...
    ✓ update ~/.config/app/app.conf — backed up to ~/.config/app/app.conf.cfgd-backup

$ cfgd apply --yes --on-conflict fail
✗ target exists as unmanaged file: /home/u/.config/app/app.conf (--on-conflict fail)
```

A target that already holds **exactly** the bytes cfgd would write is not a
conflict under any policy: nothing is prompted, nothing is copied aside, and
nothing is rewritten. See [File Safety](safety.md#unmanaged-file-adoption) for
what the backup copy guarantees.

`cfgd init --apply` takes the same flag and runs the same pass: the first apply
on a machine is the one that meets the most files cfgd never wrote. The daemon's
auto-apply runs the same pass under the `backup` policy — it cannot prompt, so
every unmanaged target it meets is copied aside before it is displaced; see
[File Safety](safety.md#what-the-daemon-does-with-a-conflict).

`apply` reconciles exactly what `plan` previews, so a [source item awaiting a
decision](sources.md#automatic-apply-decisions) is not installed by `apply --yes` either.
`cfgd decide` is the only command that resolves one. The same holds for an item your
auto-apply policy declines outright (`newRecommended: Reject`): `plan`, `apply` and the
daemon read one policy, so a manual apply cannot install what the daemon skips. A `Notify`
item (the default) is withheld from the first run that sees it, before any row exists;
`apply` records the row so `cfgd decide` can answer it without waiting for a daemon tick,
while `plan` withholds it read-only.

`cfgd apply --dry-run` under a structured format records the same `savedPlan` key
`cfgd plan` does, on the same terms: see [`cfgd plan`](#cfgd-plan) and
[The saved plan](reconciliation.md#the-saved-plan-savedplan).

#### Applying a saved plan

`cfgd apply --plan <file>` runs the plan a `cfgd plan -o json` recorded, with no
second planning pass and no confirmation prompt. The file is the approval, which
is what makes it reviewable: hand it to whoever signs off, and apply the bytes
they read. Nothing else in the run is asked either. The recording answered every
question once, a `minVersion` no available manager meets included, so a replay
takes what the file carries and neither re-asks nor refuses over an answer it
already holds. What runs is the file's actions, and only those.

```console
$ cfgd plan -o json > plan.json
$ cfgd apply --plan plan.json
Apply
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  tiny
  Phases   Files
  Actions  1 planned

Phase: Files
  profile:tiny
    ✓ create ~/.config/app/hello.txt (<0.1s)

✓ Apply complete — 1 action succeeded (<0.1s wall)
```

Four facts decide whether the file still describes this machine, and all four are
refusals (exit 1). The replay has to select the profile the plan was taken for
(`--profile`, `CFGD_PROFILE`, a `spec.hostProfiles` binding, then `spec.profile`):

```console
$ cfgd --profile work apply --plan plan.json
✗ plan.json is stale: it was planned for profile `tiny`, and this run selects profile `work` — run `cfgd plan -o json` under the profile this run selects
```

A plan file written by a cfgd that did not record the profile yet names none:

```console
$ cfgd apply --plan plan.json
✗ plan.json is stale: it was written before cfgd recorded the profile a plan was derived for (it records none, and this run selects profile `tiny`) — run `cfgd plan -o json` again
```

Under `-o json` both carry the `stale` kind, this run's profile as `profile`
and the file's as `recordedProfile` (`null` when it names none).

The state store the replay opened has to be
the one the plan was derived against. A plan taken under one `--state-dir` and
replayed under another names a different store:

```console
$ cfgd --state-dir /srv/cfgd/state apply --plan plan.json
✗ plan.json is stale: it was derived against state store c7e8f094-c6a9-46e4-89b1-a73bcd8354fc, and this run opened store a1789f12-9519-40c8-8141-462f356868bd, so it does not describe the machine this store records — run `cfgd plan -o json` against this store
```

The identity is minted once when a store is created and lives inside the database,
so a store copied or moved to another directory keeps it and still replays its plans.
A plan taken on a machine with no `state.db` creates none and records the identity
`00000000-0000-0000-0000-000000000000`. It replays against any store that has
recorded no apply.
A plan file written by a cfgd that did not record the store yet names none, and is
refused the same way:

```console
$ cfgd apply --plan plan.json
✗ plan.json is stale: it was written before cfgd recorded the state store a plan was derived against, and this run opened store c7e8f094-c6a9-46e4-89b1-a73bcd8354fc, so run `cfgd plan -o json` again
```

Under `-o json` both carry the `stale` kind, this run's store as `storeId`
(`00000000-0000-0000-0000-000000000000` on a machine with no `state.db`) and the
file's as `recordedStoreId` (`null` when it names none):

```json
{
  "error": "stale",
  "file": "plan.json",
  "name": "plan",
  "recordedStoreId": "c7e8f094-c6a9-46e4-89b1-a73bcd8354fc",
  "storeId": "a1789f12-9519-40c8-8141-462f356868bd"
}
```

An apply recorded since it was written:

```console
$ cfgd apply --plan plan.json
✗ plan.json is stale: apply #1 has run since it was written (it recorded #0), so it no longer describes this machine — run `cfgd plan -o json` again
```

Or any file the derivation read carrying a different stamp:

```console
$ cfgd apply --plan plan.json
✗ plan.json is stale: /home/you/.config/cfgd/profiles/tiny.yaml changed since it was written, so it no longer describes this config — run `cfgd plan -o json` again
```

Under `-o json` this refusal carries the `stale` kind and the file as `changed`. When
the refusal is over a directory cfgd could not list (below), `changed` names that
directory and `"unreadable": true` sits beside it; the key is absent otherwise.

The stamped files are every file the derivation read:

- the config document, every profile and module document, both lockfiles and every
  declared package manifest (a `Brewfile`, a `package.json`)
- every managed-file source, templates and encrypted sources included, whatever its
  strategy
- every module file source, local or from a module's git checkout
- every secret source the plan decrypts
- every systemd `unitFile` the plan installs
- every script file a patch names in its `run`, and every script file a lifecycle hook
  (`preApply`, `postApply`, `preReconcile`, `postReconcile`), the profile's or a
  module's, names in its `run`

A directory source is stamped with every file beneath it except a `.git` entry and
what lies under it, so an edit to a nested file alone refuses the replay.

A directory beneath a stamped source that cfgd could not list when the plan was written
refuses the replay too, naming that directory: nothing beneath it was stamped, so cfgd
cannot tell whether it changed.

Three shapes are refused ahead of those: a payload carrying no `savedPlan` (its run
was filtered, or held a source decision back), one whose phases were reordered or
duplicated by hand, and one whose derivation never read the config this run resolved.
The last is what a global `--config` beside `--plan` runs into: a plan file names no
config of its own, so without that question the recorded actions would run against a
second machine picture.

A replay never writes the fields a config document behind this build's schema leaves
undeclared: under `Prompt` and `Update` it reports them the way `Warn` does, and the
next plain `cfgd apply` writes them (see [`cfgd config migrate`](#cfgd-config-migrate)).

```console
$ cfgd apply --config /etc/cfgd/other.yaml --plan plan.json
✗ plan.json is not a plan cfgd wrote for this config: nothing its derivation read was /etc/cfgd/other.yaml, so the actions in it were priced against another machine picture — run `cfgd plan -o json` under this config
```

There is no `--force` over any of these refusals. A plan the machine has moved past is
replaced by a new one: the file is the approval, and forcing it would
approve actions nobody looked at.

Per-action safety is unchanged. The replay runs the same unmanaged-file sweep a fresh
apply does, under its own `--on-conflict`, so a target holding bytes cfgd never wrote
is still backed up, skipped or refused exactly as it would be without a plan file.

The file carries everything the plan carries, the generated env file's body included,
so it is exactly as sensitive as the config it was derived from: see
[The saved plan](reconciliation.md#the-saved-plan-savedplan).

The replay still resolves this machine's config for itself, because two planner
inputs live outside the plan format (the manager a `prefer` list names, and a
package's `minVersion`). It fetches nothing: refreshing a source mid-run would
move the very stamps the staleness refusal above compares against. Both planner
inputs have to come from a module that still resolves the same way, so a plan
naming a module this run no longer resolves, or naming a `manager:package` pair a
module no longer routes that way, is refused (`plan.json does not describe this
host: ...`) with the same next step: run `cfgd plan -o json` again. A package
installed by hand between the plan and the replay is the usual cause, since it
moves the manager the resolver picks while every recorded stamp still matches.
`--dry-run`, `--yes` and `--on-conflict` stay legal, since they say how the run
behaves. What the run does comes from the file.

### `cfgd plan`

Preview the reconciliation plan without applying. This is the canonical preview command; `apply --dry-run` is a convenience that delegates to the same logic. Neither creates `state.db` when there is none: the plan is made as for a machine with no history.

```sh
cfgd plan                               # preview with default (apply) context
cfgd plan --context reconcile           # preview what the daemon would run
cfgd plan --module nvim                 # nvim + deps, isolated from the profile
cfgd plan --module nvim --with-profile  # full profile PLUS nvim
cfgd plan --phase bootstrap.managers    # one owner group within a phase
cfgd plan --skip bootstrap.shell        # write the env file, touch no rc file
cfgd plan --skip bootstrap.session      # skip the live-session broadcast
cfgd plan --skip-scripts                # exclude all script hooks
cfgd plan -o json                       # structured plan output
```

| Flag | Description |
|---|---|
| `--from <url\|owner/repo\|path>` | Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path to an existing config directory holding a `cfgd.yaml` or `cfgd.toml` (an existing path wins over the shorthand). The run reads the config document a local directory holds in place; after a clone it reads the `cfgd.yaml` or `cfgd.toml` the repository brings, unless `--config` names a file of another name |
| `--phase <name>` | Show only a specific phase; takes a dotted `<phase>[.<selector>]` path (see below) |
| `--module <name>` | Resolve and plan ONLY this module and its dependencies, isolated from the active profile: the profile's packages, files, system settings, secrets and scripts are left out. When this module declares a variable or an alias, the env files are written whole: they carry the variables and aliases of the profile, its modules and any module applied by name that the files already hold, and a secret's variable keeps the value it has there. With no profile selected they carry those of every module you have applied, until it is deleted. When the selected profile does not load, a warning names it and the error, and the files keep every other variable they hold. A config file that does not load ends the run with exit code `4`. The preview still lists the profile's schedule-less [backups](backups.md#cli), which the apply runs before its first change. A source's constraints are checked on the modules the run takes; what its profile delivers does not stop the run. Repeatable: unions several modules |
| `--with-profile` | Plan the active profile and the `--module` names together. An error without `--module` |
| `--skip <path>` | Skip items by dot-notation path (repeatable) |
| `--only <path>` | Plan only items matching dot-notation paths (repeatable) |
| `--skip-scripts` | Exclude all script hooks from the plan |
| `--context <ctx>` | `apply` (default) or `reconcile` — selects which hooks to include |

A module delivered by a [ConfigSource](sources.md) is tagged with its origin
exactly as source-delivered files and packages are: the human plan line ends with
` <- <source>`, and each action in the `-o json`/`-o yaml` payload carries an
`origin` field (omitted for consumer-local modules).

A module's work is planned into the phase whose kind it is, beside the
profile's: packages in `Packages`, files in `Files`, lifecycle scripts in
`Pre-Scripts`/`Post-Scripts`. The `Modules` phase holds only the modules that
were skipped. `dev-tools` below is delivered by the source `team`; `localmod`
is consumer-local and carries no origin.

```sh
$ cfgd plan
Plan
  Config   ~/.config/cfgd/cfgd.yaml
  Sources  team
  Profile  work
  Modules  dev-tools, localmod
  Phases   Bootstrap, Packages, Post-Scripts

Phase: Bootstrap
  cfgd:managers
    - refresh brew index

Phase: Packages
  module:dev-tools
    - brew install ripgrep (15.2.0) <- team
  module:localmod
    - brew install jq (1.8.2)

Phase: Post-Scripts
  module:localmod
    - postApply: jq --version

◉ 4 actions planned
```

`--phase modules` selects every module-owned action wherever it was planned, so
it stays the way to preview the modules alone.

Dot-notation paths give the owner its own segment, so a module named `brew` and
the `brew` package manager never collide:

| Pattern | Selects |
|---|---|
| `packages.brew` | the brew package manager's work |
| `packages.module:nvim` | the `nvim` module's package work |
| `module:nvim` | everything the `nvim` module declares, in every phase |
| `profile:work` | everything the `work` profile declares |
| `cfgd:managers` | every package-manager bootstrap |

`--phase`/`--skip`/`--only` all accept the same dot-notation one level up,
scoped to a single phase: `<phase>.<selector>`, where the selector is either
an owner group (`managers`, `env`, `shell`, `session`: the four `Bootstrap`
always carries), a manager name (family-collapsed, so `bootstrap.brew`
also covers `brew-tap`/`brew-cask`), or a prerequisite tool a registered
manager's installer shells out to (`bootstrap.curl`). A selector is only valid on
`bootstrap`: a group or manager name after any other phase errors,
naming the input and the legal shapes; `--phase packages.brew` errors
pointing at `--phase bootstrap.brew` instead, since manager work lives in
`Bootstrap`, not `Packages`:

| Pattern | Selects |
|---|---|
| `bootstrap.managers` | every provisioned/refreshed package manager, INCLUDING any prerequisite tool a manager's own installer depends on (equivalent to `cfgd:managers`, scoped to `Bootstrap`) |
| `bootstrap.env` | the env files cfgd writes whole (`~/.cfgd.env`, `~/.config/environment.d/cfgd.conf`, the macOS LaunchAgent) |
| `bootstrap.shell` | the source lines cfgd plants in the shell rc files you own (`~/.bashrc`, `~/.zshenv`, `~/.profile`) |
| `bootstrap.session` | the live-session broadcast (`RefreshLiveSession`) |
| `bootstrap.brew` | only the brew manager's own node — NOT a prerequisite tool brew's installer shells out to (e.g. `curl`), which is keyed on its own name (`bootstrap.curl`) rather than on whichever manager's installer happens to need it |

A manager name still selects exactly one manager when several share a node.
Managers one mediator delivers by an ordinary package install collapse onto a
single node (`provision npm, pipx via apt`; see
[Package Managers](packages.md)), and every selector still addresses them one
at a time: `--skip bootstrap.npm` leaves `provision pipx via apt` behind,
and `--phase bootstrap.pipx` provisions `pipx` alone.

`modules` and `modules.<name>` still work and print a deprecation naming their
replacement. So do the phase's earlier spellings, `prerequisites` and `env`:
both still select `bootstrap`, on `--phase`, `--skip` and `--only` alike, and
each says once per run that it is on the way out.

Skipping a manager's **bootstrap** (`bootstrap.managers`, `bootstrap.brew`,
`cfgd:managers`) leaves the package installs that needed it in the plan:
`cfgd` cannot know whether you meant to drop those too, so it strands them,
warns with `printer.alert(...)`, and prints the `--skip packages.<manager>`
flags that would drop those too. A prerequisite tool that existed only to
satisfy the skipped manager's own bootstrap (`curl` for `brew`, say) is
silently pruned along with it: nothing still depends on it, so there is
nothing to strand. Skipping the other direction, the last package install
that named a manager (`--skip packages.brew.ripgrep` when it's the only brew
package left), silently prunes that manager's now-purposeless bootstrap node
instead: nothing in the plan needs it anymore, so there is nothing to warn
about.

**`--only` never prunes for lack of consumers.** `--only bootstrap.managers`
(the recovery command the alert above prints) keeps every manager bootstrap
node even though it drops every package install that used to justify them:
an `--only` selector is explicit selection, and a node you named directly is
its own justification. The consumer-prune described above applies to the
`--skip` direction alone; `--only cfgd:managers` and `--only
bootstrap.managers` both keep the full manager set with an empty
`Packages` phase, never an empty plan.

The `-o json` payload carries the same axes the tree draws: a phase holds owner
groups, each group holds its actions. `token` is the rendered owner label, so a
consumer never rebuilds the `kind:name` grammar itself, and groups arrive in the
same order the tree prints them (`profile` before `cfgd` before `module` before
`backup` before `source`, then by name).

The payload is the complete inventory, so it holds one phase the tree does not
print: `Modules`, carrying the platform-gated skips that the human render folds
into the header's `Modules` row instead. A consumer diffing plans across hosts
therefore sees that a module was gated out on one of them.

```jsonc
// cfgd plan -o json  →  phases[].groups[]
{
  "phase": "Packages",              // the kind phase; module work routes here too
  "groups": [
    {
      "owner": { "kind": "module", "name": "dev-tools" },
      "token": "module:dev-tools",  // exactly what the tree prints
      "actions": [
        {
          "type": "install",
          "description": "brew install ripgrep (15.2.0) <- team",
          "targets": ["ripgrep"],
          "origin": "team"
        }
      ]
    }
  ]
}
```

An action that produces a count carries it as `detail`, the same string the
tree hangs off the row after the em-dash (`- deploy 6 files — 5 already
deployed`, `- write ~/.cfgd.env — 3 vars, 1 alias`); `description` names the
subject alone and never folds the count in. A `Files` deploy's subject is
always a count of the files it writes, never their names — each target
enumerates as its own child row beneath the action, `<target> — <method>`,
naming the resolved `symlink`/`copy`/`template`/`hardlink`/`patch` strategy.
A subset counts against the module's declared set (`5 already deployed`); a
full deploy carries no count at all, its subject already stating how many it
writes.

A `Bootstrap` action carries a structured `manager` sub-object beside its
`description`, so a consumer classifies a manager's state without parsing the
sentence: `state` is `present` (an already-installed manager's index refresh),
`provisioned` (a manager this run installs, `via` naming its bootstrap method),
`prerequisite` (a tool a provision's installer shells out to; `manager` names
the tool, `via` names the installer), `refused` (a manager that can't be
provisioned, `reason` naming why: a refusal is still something the run
decided, so `-o json` carries it), or `held`
(a manager this host already has, below the `minVersion` a module declared for
it; `floor` carries that floor and `reason` names the modules that declared it).
A `held` action installs nothing: it re-reads the manager's own binary when the
run reaches it, and fails that one step when the floor is still unmet.
A provision a floor confirmation produced also carries `floor`, the
`minVersion` the question was asked for; it is absent from every other
provision, so a plan that asked nothing carries exactly what it always did.
`requires` holds the full node ids of the actions this one depends on,
resolving one-to-one against a sibling action's own `description`:

```jsonc
// cfgd plan -o json  →  phases[] entry for Bootstrap
{
  "phase": "Bootstrap",
  "groups": [
    {
      "owner": { "kind": "cfgd", "name": "managers" },
      "token": "cfgd:managers",
      "actions": [
        {
          "type": "refresh",
          "description": "refresh brew index",
          "manager": { "manager": "brew", "state": "present" }
        },
        {
          "type": "provision",
          "description": "provision pipx via pip install pipx",
          "manager": {
            "manager": "pipx",
            "state": "provisioned",
            "via": "pip install pipx",
            "requires": ["manager:prereq:curl"]
          }
        },
        {
          "type": "provision",
          "description": "provision nix via nix installer (minVersion 99.0)",
          "manager": {
            "manager": "nix",
            "state": "provisioned",
            "via": "nix installer",
            "floor": "99.0"
          }
        },
        {
          "type": "refuse",
          "description": "cannot provision snap — no available system manager",
          "manager": {
            "manager": "snap",
            "state": "refused",
            "reason": "no available system manager"
          }
        },
        {
          "type": "check",
          "description": "check cargo against minVersion 99.0 — declared by rust",
          "manager": {
            "manager": "cargo",
            "state": "held",
            "floor": "99.0",
            "reason": "declared by rust"
          }
        }
      ]
    }
  ]
}
```

A run that composed one or more [sources](sources.md) names them, in layering order,
in a `sources` array beside `totalActions` (omitted when the run was purely local).
The human header carries the same list as a **Sources** row under **Profile**:

```jsonc
{
  "sources": [
    { "name": "team", "profile": "team" },
    { "name": "infra" }
  ]
}
```

A [source](sources.md#automatic-apply-decisions) item still awaiting `cfgd decide` (or one
you rejected) is withheld from the plan: it is absent from the phases, from
`totalActions`, and from what `apply` executes (with `--yes` or with the
confirmation prompt). Both states are named rather than silently missing: the
human render lists them under **Pending Decisions (1 item, not included in this
plan)** and **Declined Decisions (1 item, not included in this plan)** (the same
title `cfgd decide` and `cfgd status` render, with the plan's qualifier beside the
count), and the payload carries
the same rows as `pendingDecisions` and `rejectedDecisions`, each omitted when
empty, so a structured consumer can tell "in sync" from "waiting on you" from
"you said no":

```jsonc
{
  "totalActions": 1,
  "pendingDecisions": [
    {
      "id": 1,
      "source": "acme-corp",
      "resource": "packages.brew.k9s",
      "tier": "recommended",
      "action": "install",
      "summary": "recommended packages.brew.k9s (from acme-corp)",
      "createdAt": "2026-08-09T17:04:11Z",
      "resolvedAt": null,
      "resolution": null
    }
  ],
  "rejectedDecisions": [
    {
      "id": 2,
      "source": "acme-corp",
      "resource": "packages.brew.stern",
      "tier": "recommended",
      "action": "install",
      "summary": "recommended packages.brew.stern (from acme-corp)",
      "createdAt": "2026-08-09T17:04:11Z",
      "resolvedAt": "2026-08-09T17:09:52Z",
      "resolution": "rejected"
    }
  ]
}
```

An `id` of `0` marks an item classified this run but **not yet recorded** in the
decision store: `plan` is read-only, so the row is minted later: by `cfgd
decide` when you answer it, or by the `cfgd apply` / daemon tick that follows.
Every other field carries the same shape either way, and the item is withheld
identically; only a recorded row has a real (non-zero) `id`. The same
discriminator reaches the other two read surfaces: `cfgd status -o json`
(`pendingDecisions`) and the bare `cfgd decide -o json` listing (`decisions`)
fold in the same classified-but-unrecorded rows, `id: 0` included.

A `Notify`-tier package the machine **already satisfies** never lands in
`pendingDecisions` at all: the run's own package enumeration answers the
question and the item is [auto-accepted](sources.md#edge-cases): previewed as
included by `plan`, recorded as a resolved row with resolution `auto-accepted`
by the writing paths. "Satisfies" is judged against the version the manager's
listing reports (an entry with no version spec is satisfied by any installed
version; `tool@v1.2.3` pins with caret semantics, i.e. `^1.2.3`). A version
conflict instead stays pending with the conflict annotated in the row's
`summary` (e.g. `… — installed 13.0, source wants ^14`), on the recorded row
and the `id: 0` shape alike; a manager whose listing reports no version reads
`installed (version unknown), source wants ^14`.

In the human render, an unrecorded item keeps the usual *Answer each pending
decision:* instruction and its `$ cfgd decide [accept|reject] <resource>` block
line only where that command could actually record it. On a config that cannot mint the row (a
foreign `--config` without `--state-dir`) the hint says so instead (*Not yet
recorded — answer from the machine's own config, or pass --state-dir*); a
recorded row resolves without a mint, so its instruction holds on every config.

Only a source you are still subscribed to can withhold anything: a decision
whose source has been removed from `spec.sources` is inert, and a real `cfgd
apply` discards it, unless you pointed that run at a FOREIGN config (a
`--config`, `--config-dir`, or `CFGD_CONFIG` that resolves somewhere other
than the default config location) while leaving `--state-dir` at its default,
in which case the rows are left alone because they belong to another config's
picture of the machine. Ownership follows the resolved path, not the spelling:
`--config ~/.config/cfgd/cfgd.yaml` names the machine's own config (the same
`--config` every installed service unit bakes into its invocation) and still
discards. The default location is the **run's scope's**: a user-scope run does
not treat `/etc/cfgd/cfgd.yaml` as its own config, because the store it opened
is the per-user one and the system picture's subscription list must not sweep
it (and vice versa for a system-scope run). The store itself follows the same
scope: with no `--state-dir`, a `--scope system` run opens the machine-wide
state root (Linux `/var/lib/cfgd`, macOS `/Library/Application Support/cfgd/state`,
Windows `%ProgramData%\cfgd\state`) rather than the per-user one, so the store
a run judges ownership against is always the store it opened.

An unfiltered run carries one further key, `savedPlan`, holding the typed action
graph, the files the derivation read with their stamps, the id of the last
recorded apply, the identity of the state store it was derived against, and the
profile the run selected (`profile`); every structured format carries it, `-o json` among them. A scoped
run (`--phase`, `--only`, `--skip`, `--skip-scripts`, `--module`) omits it, and so
does a run holding a withheld source decision. See
[The saved plan](reconciliation.md#the-saved-plan-savedplan).

### `cfgd status`

Show configuration status, drift, and pending decisions.

![the status surfaces: component health, a recorded drift finding, and the wide table at one row per resource](../demo/cfgd-drift.gif)
*A converged machine, a file sabotaged from outside cfgd, the scan that records it, `cfgd status` reading that record back with no scan of its own, the heal, and `cfgd status -o wide` at one row per deployed file, declared env var and alias.*

```sh
cfgd status                                 # human-readable table
cfgd status -o json                         # full status as JSON
cfgd status -o jsonpath='{.drift}'          # extract drift events
cfgd status --module nvim                   # status for a single module (no profile required)
cfgd status --module nvim -o wide           # itemized inventories instead of counts
cfgd status --module nvim --show-values     # inventories with declared env values (implies -o wide)
cfgd status --scan                          # live scan of this machine right now
cfgd status --scan --module nvim            # live scan of one module
cfgd status --module nvim --exit-code       # live scan: exit 5 if the module has drifted
```

The header's `Profile` row names what chose the profile whenever something other than
`spec.profile` did, on `status` and on every other surface opening with the header (`plan`,
`apply`, `diff`, `sync`, `daemon status`): `Profile  work (hostProfiles: laptop)` for a bound
entry, `(hostProfiles: laptop, matched by hostname)` for an unbound match, `(--profile)` or
`(CFGD_PROFILE)` for an override. `status -o json` and `daemon status -o json` carry the profile
as `profile` and what chose it as `profileReason` (`flag`, `env`, `hostProfiles:<entry>`,
`hostProfiles:<entry> (unbound)`, `spec.profile`). With no profile selected, `status` refuses
(exit `4`) and `daemon status` reports without either key.

While a daemon started on the same config is skipping its reconcile ticks, the fleet-wide report
says so under the header and gives the cause; `-o json` carries it as `daemonError` (`message`,
`since`, and `module` for a module on its own interval). See [Daemon](daemon.md).

`cfgd status` (fleet-wide and `--module`) is a fast RECORDED-drift dashboard by
default: it reads what a prior `apply`/`diff`/`verify`/`status --scan`/daemon run
already wrote to state, so on a host with no daemon and no prior scan it reports no
drift however far the machine has actually drifted. `-o json`'s `drift` array and
`driftCheckedLive` flag say which of those two you are holding.
`driftCheckedLive: false` means `drift` is only what was previously recorded, not a
claim about the machine right now:

```jsonc
{
  "driftCheckedLive": false,
  "drift": []
}
```

The recorded dashboard dates itself on the verdicts the date qualifies: the
Component Health heading carries `checked 6m ago` (`drift never checked` when
no scan is on record, `checked live now` after `--scan`), the freshest of the
machine-wide scan stamp, the scoped scans' own stamps, and the recorded rows'
timestamps, since a scoped scan stamps its own chain rather than moving the
machine-wide stamp. A row reads `Synced` only where one of those checks
covered that owner: an owner nothing has checked reads `Applied`, the
record's own fact, so a verdict can never claim an answer no check produced.
A scoped scan covers the modules it resolved and nothing else — `cfgd:env`,
`cfgd:shell` and `profile:*` need a machine-wide check, and `cfgd:session`
is reached by no check at all (nothing re-reads a live session's
environment), so it reads `Applied` however recently you scanned. Each unresolved recorded finding
nests under the health row of the owner it belongs to, stating its terse
cause, and the owner's verdict flips to `Drifted` with the shortfall as its
parenthetical:

```
Component Health (checked 6m ago)
  ⚠ module:nvim — Drifted (1 of 6 files)
    ~/.config/nvim/init.lua — content differs
  ✓ module:git  — Synced (1 file)
```

Once that freshest evidence passes the daemon's default reconcile interval the
report closes on a hint pointing at `cfgd diff`, so a stale dashboard says so
rather than reading as a clean machine. `-o json` carries the stamp itself as
`lastScanAt` (an ISO 8601 timestamp, absent when there has been no
machine-wide scan), the scoped stamps as `scopedScans` (an object keyed
`module:<name>`, absent when no scoped scan has run) and each row's
`timestamp` beside them, with the findings as the flat `drift` array.

A recorded `env-var` or `alias` row is re-read against the machine before it is
shown. If the declared line is the line the managed env file now holds, the row
healed since it was recorded and is not reported at all (state clears it on the
next apply or scan). If it still differs, the human row shows the real operands
(`want: export EDITOR="vim" …, have: missing` — a reader healing drift needs
the declared value in front of them), and `-o json` adds the same pair as
`want` and `have` beside the row's stored `expected` and `actual`. The stored pair keeps the bytes the row was written with (the opaque
`current` / `missing or changed` markers a keyed record describes itself by); the
additive pair carries what the re-read found. Both additive fields are omitted
when nothing was re-read, which includes every live `--scan` finding: those are
minted by the scan itself, so their `expected` and `actual` already are the
re-read.

`--scan` performs the live, read-only scan `diff`/`verify` do and folds its
findings into the display: `driftCheckedLive` flips to `true` and `drift`
reflects what the scan actually found. A fleet-wide `--scan` also records the
scan, so its `lastScanAt` is the stamp this run wrote; `--scan --module`
writes no machine-wide stamp — a single module's check is not evidence the
machine was scanned — and stamps every module of the chain it resolved under
`scopedScans` instead, which is what dates that module's own verdicts. It composes with `--module` (scanning that one module) and with
`--exit-code`. `--exit-code` / `-e` implies `--scan` and additionally exits `5`
when the scan found drift, or `1` when a check itself failed (a system
configurator's probe, a pinned package whose manager reports no version, or a
package manager that cannot list what it holds): the same split `cfgd diff --exit-code` and `cfgd verify --exit-code`
report, since an unknown state outranks a known one (see
[Exit Codes](#exit-codes)); `--scan` on its own never changes the exit code.
A failed check is never silently dropped: the report renders it as its own
row (`gpgKeys: error checking drift — keyring unavailable`) and `-o json`
carries it in `systemErrors` (the same `{key, error}` entries `cfgd diff` and
`cfgd verify` report), so an empty `drift` array beside a non-empty
`systemErrors` reads as "unknown", not "clean". The live scan costs real time
(each run is a full package/file check, roughly 10-15s per module in a
typical container), so reach for it deliberately rather than in an
interactive dashboard refresh.
`status --module <name> --scan` scans that module's own files, missing
packages, and the env vars and aliases its chain owns (the same per-item check
`cfgd diff --module` runs, so a scoped workflow records AND heals its own
shell rows): it does not evaluate the module's system-config contribution
(`effective_system_map` folds that into the profile-wide scan) or manager
drift. A scoped scan whose env probe itself fails (the managed env file exists
but cannot be read) reports the same `error checking drift` row, exits `1`
under `--exit-code`, and its `-o json` carries the failure in `systemErrors` —
the same `{key, error}` entries the fleet payload uses for the same fact.
`cfgd diff --module` shares the whole scope (see [`cfgd diff`](#cfgd-diff)).

The fleet report's `Managed Resources` table names an owner per row, in the same
vocabulary the plan and apply trees head their groups with and `cfgd diff`
reports drift under: `profile:<name>` for a resource the profile declared,
`module:<name>` for one a module declared, and `cfgd:env` / `cfgd:shell` /
`cfgd:session` for what cfgd manages on its own behalf (the env files cfgd
writes whole; the source lines cfgd plants in rc files you own; the
live-session publish).

The rows are ordered by owner the way a plan or apply tree orders its groups:
the profile first, then cfgd's own groups in the order they run, then the
modules. Within one owner the table sorts by type and resource.

```
Managed Resources
  Type     Owner         Resource                   Source
  ────────────────────────────────────────────────────────
  file     profile:work  ~/.bashrc                  local
  package  profile:work  brew: bat, ripgrep         local
  env      cfgd:env      ~/.cfgd.env                local
  rc       cfgd:shell    ~/.bashrc                  local
  session  cfgd:session  live session               local
  env var  module:nvim   EDITOR                     local
  file     module:nvim   ~/.config/nvim (12 files)  local
  package  module:nvim   brew: neovim               local
  system   module:nvim   git.core.editor            local
```

When the profile and a module declare the same setting, env var, alias or
package, the owner is the module, whose value wins. An apply writes the owner
of every row from the config it resolved, so a row follows a declaration you
move between the profile and a module, and the next `cfgd apply` corrects one
recorded by an older cfgd.

A package a module installs is recorded twice, in the row for the module's
install and in a row of its own that a later removal reads. The table and the
counts name it once; `-o json` lists both rows, each with the module as its
`owner`.

The `Source` column is a different fact from `Owner`: it names the layer the
last apply recorded the row under, which is `local` for something you declared
yourself and the source name for something a subscription delivered. It is the
column `cfgd source remove` looks a subscription's resources up by, so
removing a source can offer to keep them (they become `local`) or take them off
the machine. `-o json` carries it as `source` on every `managedResources[]` row.

Each `managedResources[]` row also carries two facts the table prints:

- `kind`: what the row is, the fact the `Type` column words (`package`, `file`, `env`, `env-rc`,
  `env-session`, `env-var`, `alias`). It uses the same words as `drift[].resourceType`, so a drift
  row and the resource it is about match on it. `resourceType` names the engine that recorded the
  row (`module`, `env`) and stays the key the row is stored under.
- `manager`: the package manager that installed a package row (`npm` for the row the table prints
  as `npm: cowsay`). A module's package row recorded before cfgd stored the manager carries the
  manager the module's declaration resolves to, the same one the table prints. A row that is not
  an installed package carries no manager.

```bash
cfgd status -o json | jq '.managedResources[] | select(.kind == "package") | {manager, resourceId}'
```

A generated env file, its rc line and the live session are surfaces cfgd writes
whole out of every layer, so those three rows record `local` whatever delivered
the entries in them. The entries themselves are separate rows: each env var is
an `env-var` row and each alias an `alias` row, named by the entry, recorded
under the layer that declared it. A `PATH` entry several layers contributed to
records all of them, comma-separated; `cfgd source remove` finds the row by any
one of those names, and keeping it copies that source's own segments into your
profile and leaves the rest named.

The default module report is a summary: one count per declared surface, then
what the scan found. `Status` leads the block. The report names no scope: you
named the module on the command line, so restating it tells you only what you
just typed; the scope the last run recorded stays in `-o json`. `Shell` is the total of
the module's declared aliases and env vars, broken down one indented row per
half. Nothing checks a script after the run that executes it, so this report
states nothing about a module's scripts; `cfgd module show` lists each hook and
its steps:

```
Status: nvim
  Status        Drifted
  Last Applied  3h ago
  Packages      27
  Files         6
  Shell         6
    Aliases     3
    Env         3

Drift
  ⚠ module:nvim:files ~/.config/nvim/stylua.toml — content differs
  ⚠ module:nvim:packages ripgrep                        — version mismatch
```

Without `--scan`, the module Drift section is the recorded read the fleet
dashboard performs, filtered to this module's chain (the module and its
transitive `depends`, minus platform-gated members), covering every
producer's recorded grammar: module-file rows whose owner is in the chain, the
daemon's whole-module rows (a bare `module:<name>` verdict with no file
granularity), package rows whose packages the chain declares under the
recorded manager, and `env-var`/`alias` rows attributed to the last chain
module declaring the name (the merge's own winner). The verdict carries the
same freshness vocabulary the fleet's Component Health heading does — `checked
2h ago`, dated by the freshest of the machine-wide stamp, this module's own
scoped stamp and the rows' own timestamps, or `No drift recorded — drift never
checked` when there is none — and the module
`-o json` payload carries the same `lastScanAt` and `scopedScans` the fleet
payload does. A
recorded module-file finding also marks its Deployed Files row `drifted`
rather than `not scanned`. A `--scan` replaces the recorded rows with what
the live check found; the payload's `lastScanAt` still names the recorded
machine-wide stamp, because a single module's scan never writes one — it
stamps its own chain under `scopedScans`.

`-o json` carries the per-hook step counts as `scriptCounts`, an ARRAY in
execution order rather than an object (a JSON object is a sorted map on the way out, and
alphabetical is not the order the hooks run in). The `scripts` field beside it
keeps the hook names it always carried:

```jsonc
{
  "scripts": ["preApply", "postApply"],
  "scriptCounts": [
    { "hook": "preApply", "count": 3 },
    { "hook": "postApply", "count": 6 }
  ]
}
```

Each drift row names the module, the `spec` block the finding is on, the item
itself, and the KIND of divergence (`content differs`, `version mismatch`,
`missing` for a declared file, `not installed` for a declared package,
`unmanaged file at target` for a target holding a file cfgd never wrote — see
[`--on-conflict`](#unmanaged-files-at-a-managed-target)). The
bytes themselves are `cfgd diff`'s job. Rows are grouped by surface
(files, then packages, then any other surface alphabetically) and sorted by
item within each group, so two runs that found the same drift render the same
section rather than reordering it by whatever the scan reached first.
`✓ No drift detected` is claimed only after `--scan`; without one the row says
nothing was checked.

`cfgd status -s` / `--show-scripts` and `cfgd status -a` / `--show-all` are
retired. Both spellings still parse, and a run that passes one is refused with
the command that replaced it: `cfgd module show <module>` lists a module's
hooks and their steps, and `cfgd status -o wide` renders the itemized
inventories `--show-all` used to add.

`-o wide` replaces the counts with the inventories, each row backed by a check
carrying its own verdict, and drops the `Drift` section: every finding is
already inline on the row for the thing it was found on. A row with no check
behind it (a Shell alias or env var without `--scan`) renders
as a bare declaration instead — a name, never a verdict it never earned:

```
Status: nvim
  Status        Drifted
  Last Applied  3h ago

Packages
  ✓ neovim  — brew
  ⚠ ripgrep — not installed (brew)

Deployed Files
  ✓ ~/.config/nvim/init.lua
  ⚠ ~/.config/nvim/stylua.toml — content differs
  ✗ ~/.gitconfig               — missing

Shell
  Aliases
    ✓ gs
  Env
    ✓ EDITOR
    ✓ PAGER
```

Packages, files, aliases and env vars list alphabetically. Aliases precede env
vars wherever the pair is named: the counts, these inventories, `cfgd module
show`'s sections, the profile inventory `cfgd profile show`, `cfgd source show`
and `cfgd source add` render, and `-o json`'s field order alike.
`--show-values` is the per-verb alias for the global `--mask-env-values none`
(and conflicts with it). It renders the same inventories with each declared alias and env
value beside its name, as the key/value rows `cfgd module show` lists them
under the same two headings; a row a check found drifted keeps its warning
glyph and its cause. This view lists no scripts either: `cfgd module show` is
where a module's hooks and their bodies are read.

A check that could not run renders on this view as a row under the section whose
items it is about: a failed env probe under `Shell`, a `minVersion` the manager
could not compare under `Packages`. Only the failed env probe withholds the
Shell verdicts (every alias and env var then reads `not scanned`), since a floor
nothing could read never looked at an alias.

Without `--scan` nothing has asked a manager and nothing has read a file's
content, so every package row and every present file reads `not scanned`
(absence is still definite: a file the module deployed and that is gone reads
`missing` either way). A package row names the manager it resolves to in every
state, the same one `cfgd module show` names, so two entries declaring one name
under two managers are told apart. Two kinds of row name none. A package the
module's own `platforms` gate rules out on this host reads
`skipped (platform filter)`, the same words `cfgd module show` uses for it:
nothing was ever going to install it, scan or no scan. And a package whose
declared `minVersion` no available manager meets, where a bootstrap could
deliver a manager that does, reads that route in place of a manager, because the
manager the entry would land on is not on this host yet:

```console
⚠ nix — snap offers nix 2.18.1, below the declared minVersion 99.0; provisionable via nix installer
```

`-o json` carries that clause as `packageState[].route.clause`, the same verdicts as
`packageState[].state` (`installed`, `notInstalled`, `notScanned`,
`platformSkipped`) and
`deployedFiles[].state` (`deployed`, `drifted`, `missing`, `notScanned`), and
is identical under every view: `-o wide` and `--show-values` change the human
render only.

The payload carries two words for the module itself. `status` is the token the
state store holds (`installed`, `error`, or one of the no-record spellings).
`state` is the verdict the human Status row shows, always present, one of
`Synced`, `Applied`, `Drifted`, `Unknown`, `Failed`, `NotApplied`. `Drifted`
needs a live scan: both words come from one derivation, so a `state` of
`Drifted` always has the findings under `drift` to back it, and a `state` of
`Unknown` always has the rows under `systemErrors` that say which check could
not run. `Applied` is the module's recorded fact with no check behind it:
neither `lastScanAt` nor a `scopedScans` entry for this module stands.

`pendingDecisions` lists the same rows `cfgd decide` offers, including
classified-but-unrecorded items with `id: 0` (see [`cfgd plan`](#cfgd-plan)).
The dashboard degrades rather than failing on that classification: if it cannot
be built (a malformed package manifest, say), status still renders everything
else and prints a warning naming what it could not read. Under `-o json` the
warning line is suppressed, so the degradation is part of the payload instead:
`classificationDegraded` is always present, and the code and reason fields
appear only when it is `true`, so a broken classification is never mistaken
for a clean machine with nothing pending:

```jsonc
{
  "classificationDegraded": true,
  "classificationDegradedCode": "manifestUnreadable",
  "classificationDegradedReason": "cargo manifest manifests/Cargo.toml: TOML parse error at line 1",
  "pendingDecisions": []   // recorded rows only; the unrecorded ones could not be read
}
```

`classificationDegradedCode` is the machine-stable half, a closed set a
consumer can branch on: `decisionStoreUnreadable` (fix the state directory /
database), `sourceUnreadable` (re-sync or inspect the source's cached
config), `manifestUnreadable` (fix the referenced Brewfile / `package.json` /
`Cargo.toml` / apt list), or `classificationFailed` (anything else). The
reason string is the human detail and carries no stability promise.

A source batch no decision row can name (packages under a
[dotted custom manager](sources.md#edge-cases)) is withheld fail-closed, and
the dashboard names it the same way `cfgd plan` does: the human render carries
the warning line, and the payload carries a `warnings` array (omitted when
empty) with the same strings the plan payload's `warnings` holds:

```jsonc
{
  "warnings": [
    "custom manager 'pip3.11' cannot carry source decisions — its name contains '.', which the decision path grammar splits on. Withheld from this run until the manager is renamed: requests (from acme-corp)"
  ]
}
```

The bare `cfgd decide -o json` listing carries the same fields (the
degradation pair and `warnings` alike) alongside its `decisions` array.

### `cfgd diff`

Show detailed file diffs with syntax highlighting.

```sh
cfgd diff                    # human drift report
cfgd diff --module nvim      # a single module's resources
cfgd diff --exit-code        # exit 5 on drift, for CI gating
cfgd diff -o json            # structured drift payload
```

The report is differences-only: a converged surface prints nothing at all, so what
is on screen is what needs fixing. Each drifted surface names its owner group: the
same coordinate the plan and apply trees would use to fix it:

```
Diff
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  work
  Modules  nvim

Files
  profile:work
    ◉ ~/.gitconfig (new file)
    [user]
    name = You
  module:nvim
    ◉ ~/.config/nvim/stylua.toml
    -# not mine
    +indent_type = "Spaces"

Packages
  profile:work
    ⚠ brew: not installed — extra-tool
    ⚠ nix: not installed  — hello
  cfgd:managers
    ⚠ pipx: not installed — can provision via pip install pipx
    ⚠ snap: not installed — cannot provision: no available system manager

Shell
  profile:work
    ⚠ alias: ll — want: alias ll="ls -la", have: alias ll="ls -lah"

System
  profile:work
    ⚠ sysctl.net.core.somaxconn — want: 8192, have: 4096
  module:nvim
    ⚠ git.core.editor — want: nvim, have: vim

⚠ Drift detected — 2 files, 2 packages, 1 shell item, 2 system settings
```

Surfaces render in a fixed order (files, packages, shell, system) and items sort
alphabetically within each, so two runs that found the same drift read the same
rather than reordering by whatever the check reached first.

The closing line carries the tally, and names the surfaces that were checked and
came back clean, the only place a converged surface is mentioned at all:

```
⚠ Drift detected — 1 file (packages, shell, system clean)
```

A surface whose check could not RUN is named by neither half; the reason it could
not is on the same line (`⚠ Drift detected — 1 file (packages, shell clean); a system
check could not run`). A run with nothing to report is a single line:

```
✓ No drift detected
```

`--module <name>` scopes the run to one module: its files, its declared
packages, and its own declared env vars and aliases (checked against the
primary managed env file the machine-wide Shell surface reads — the rc lines
and platform siblings stay the machine-wide walk's — attributed by the
declaring module). The heading carries it, and the header names the config and
the module the way `apply --module` does. The closing line never calls
`system` clean (a module run evaluates no system configurator), and never
calls `shell` clean either: the run checked only the entries its own modules
declare, not the whole surface. A scoped run records the env findings it can
vouch for but never heals a recorded env row: the deployed line is
machine-wide (a module outside this chain can own it), so only the
machine-wide check clears one. A profile-owned entry that has drifted is
invisible to a module run by design; `cfgd diff` reports it:

```
Diff: nvim
  Config  ~/.config/cfgd/cfgd.yaml

Files
  module:nvim
    ◉ ~/.config/nvim/stylua.toml
    -# not mine
    +indent_type = "Spaces"

⚠ Drift detected — 1 file (packages clean)
```

An isolated run still reads `cfgd.yaml`: the `Sources` row names what the config
subscribes to whether or not a profile resolved, so a missing or unparsable config
refuses the run exactly as it does for `apply --module`.

The Shell surface checks the declared `spec.env` vars and `spec.aliases` against the managed env
files cfgd owns (`~/.cfgd.env` and its platform siblings) and the rc source lines that load
them. It never reads a live shell session: a var or alias exported only by hand, outside those
files, is invisible to this check by design.

Per-item rows are labelled `env:` or `alias:` (`env: EDITOR`); the whole-file row
is labelled `env file:` (`env file: ~/.cfgd.env`), so the file and the
entries inside it do not read as one kind. The whole-file row is omitted whenever
the item rows below it already name which entry the file is missing, and the
closing tally counts only the rows the report showed. A drifted env var's
`want` / `have` is recomputed from the declaration, so it names the winning
block's value, which need not be the first line in the file that mentions the name (the
file holds one block per layer, so an outranked layer's line for the same name
is above it).

`cfgd:managers` reports package **managers** the plan itself would provision or
refuse: not something the profile declared missing, but something `apply` would
still change. It draws from the same planner the `Bootstrap` phase uses (see
[Reconciliation](reconciliation.md#phases)), so a manager never reads
"converged" here while `apply` still has work to do on it. A manager `apply` can
self-heal reads `not installed — can provision via <method>`; one it cannot reads
`not installed — cannot provision: <reason>`. The verb is the plan's own — the
`Bootstrap` phase provisions that manager — so the two surfaces name one act one way.

A file's body renders directly under the line that names it, so a hunk reads with
its target rather than above it.

The payload carries `files[]`, `packages[]`, `system[]`, `env[]`, and a `summary`. `files[]` lists only the managed files that do NOT match desired state, in the same shape `cfgd verify` reports a resource:

```json
{
  "files": [
    {
      "resourceType": "file",
      "resourceId": "/home/you/.config/acme/app.ini",
      "matches": false,
      "expected": "content satisfies patch spec",
      "actual": "cannot evaluate patch spec: patch script is blocked: source 'acme' is not allowed to run scripts (constraints.noScripts); allow them with `cfgd source update acme --allow-scripts`, which sets subscription.allowScripts: true",
      "unmanaged": false
    }
  ]
}
```

A file cfgd could not evaluate (an unparseable target, a filter that exited non-zero, a patch script a source is [barred from running](sources.md#noscripts)) appears with the reason as its `actual`, so the cause is visible without reading the terminal rendering.

Every file entry also carries `unmanaged` (a bool): `true` when the target holds a file cfgd has never written, in which case `actual` reads `unmanaged file at target` rather than `content differs`. The two are different problems with different fixes — one is resolved by [`--on-conflict`](#unmanaged-files-at-a-managed-target), the other by re-applying — so a consumer can tell them apart without matching on prose.

A managed file whose `source` cannot be found is reported as drift here and by `cfgd verify` / `cfgd status`: the desired content could not be determined, which is never the same as convergence.

`packages[]` entries carry `manager`, `shape` (`missing` | `extra` | `outdated` | `provision` | `refused`), and `packages` (empty for the two manager-drift shapes). `shape: "outdated"` is a package the machine HOLDS whose installed version is below the `minVersion` its declaration pins; it adds `expected` (the declared floor) and `actual` (the version the manager reports). `shape: "provision"` matches the machine vocabulary `plan -o json`'s `Bootstrap` phase already uses for the same fact (`type: "provision"`); the mechanism itself still keeps the "bootstrap" word, in `bootstrapMethod` and in the human render above. A `provision` entry adds `bootstrapMethod`; a `refused` entry adds `reason` instead: the same fields [`cfgd doctor`](#cfgd-doctor)'s manager checks use, so a script reading either surface for "can this manager self-heal" reads one field name:

```json
{
  "packages": [
    { "manager": "cargo", "shape": "missing", "packages": ["ripgrep"] },
    { "manager": "brew", "shape": "outdated", "packages": ["neovim"], "expected": "0.9", "actual": "0.8.3" },
    { "manager": "pipx", "shape": "provision", "bootstrapMethod": "pip install pipx" },
    { "manager": "snap", "shape": "refused", "reason": "no available system manager" }
  ]
}
```

`env[]` entries carry `kind` (`env-var` | `alias` | `env` | `env-rc`), `name`, `expected`, and
`actual`. `kind` matches `cfgd verify`'s `resourceType` for the same check byte-for-byte, so a
consumer joining this against a `cfgd verify` or recorded-drift row needs no second vocabulary.
`env-var` and `alias` are per-declared-item checks (a mismatched line in `~/.cfgd.env`); `env`
and `env-rc` are whole-file and rc-source-line checks that predate them. Both operands of a
per-item check are real values: `expected` is the line the declaration renders as, `actual` is
the line the managed file holds right now, or `missing` when no line in it claims that name:

```json
{
  "env": [
    {
      "kind": "alias",
      "name": "ll",
      "expected": "alias ll=\"ls -la\"",
      "actual": "alias ll=\"ls -lah\""
    }
  ]
}
```

### `cfgd verify`

Check that all managed resources match desired state.

```sh
cfgd verify -o json          # structured pass/fail results
cfgd verify --module nvim    # verify only a single module's resources (no profile required)
```

Each entry in `results[]` carries `resourceType`, `resourceId`, `matches`, `expected`, `actual`, and `unmanaged`, alongside the top-level `passCount` / `failCount`. `unmanaged` is `true` only for a `file` result whose target holds a file cfgd never wrote; see [`cfgd diff`](#cfgd-diff)'s `files[]`.

A system configurator whose check itself fails is reported as its own row
(`gpgKeys: error checking drift — keyring unavailable`) rather than aborting
the run: every other resource is still verified and recorded, `-o json`
carries the failure in `systemErrors` (the same `{key, error}` entries
`cfgd diff` and `cfgd status` report), and the closing tally counts it as its
own clause (`5 passed, 0 failed, 1 check could not run`). With `--exit-code`
such a run exits `1` ahead of `5`: an unanswered check reads as "unknown",
not "clean" (see [Exit Codes](#exit-codes)).

A package manager that cannot list what it holds (`pipx list --json` exiting
non-zero, an unreadable package database) is the same row, keyed by the
manager: `pipx: error checking drift — pipx failed to list installed
packages: ...`. Every package declared under that manager is left unanswered
rather than reported missing, one row stands for the manager however many
packages it holds, and every other manager's findings are reported as usual.

### `cfgd doctor`

Check what cfgd needs in order to run on this machine: config validity, required tools, secret
backends, declared package managers, module resolution, profile layout, cfgd's own state store,
and whether each configured source is cached.

```sh
cfgd doctor -o json   # structured health report
cfgd doctor --fix     # install the missing prerequisites, then report
```

`--fix` installs the tools the report would otherwise call missing — today `git`
and `sops` — through this host's own package manager, using the same routes an
apply takes (see [packages.md](packages.md#tools-cfgd-installs-for-you)). It
runs before the checks, so the rows below it report the machine as `--fix` left
it. A tool no manager on this host packages is reported with the managers that
would have installed it, and the run carries on.

The profile it judges is the one `apply` runs, composed with every
[config source](sources.md) already in the cache, so a package or module a source delivers is
checked like a local one. Sources that cannot be composed fail the verdict, and the rest of the
report covers the local profile. So does a source that delivers something its own
`policy.constraints` forbid, in its profiles or in the modules your profile uses from it, with the
sentence `apply` stops on. `-o json` carries both as
`sourceComposition`, absent when no source is declared or no profile resolved:

```json
"sourceComposition": {
  "error": null,
  "constraintViolations": [
    {
      "source": "acme",
      "kind": "scripts-not-allowed",
      "path": null,
      "detail": "source 'acme' carries a preApply script, but it is not allowed to run scripts (allow them with `cfgd source update acme --allow-scripts`, which sets subscription.allowScripts: true; the source's author can set constraints.noScripts: false)"
    }
  ]
}
```

`doctor` reads prerequisites, not managed state. It does not compare your managed files, env
vars, aliases or system settings against the machine, it does not ask whether a declared
package is installed, and it records nothing — use [`cfgd diff`](#cfgd-diff) or
[`cfgd status`](#cfgd-status) for that. Each module gets one row naming the managers its
declared packages resolve to on this host, and whether each one is here:

```
Modules
  ✓ nvim — brew, npm available
  ✗ jarvis — brew missing (14 packages route to it)
```

The `Package Managers` section reads the same resolution: a manager no `spec.packages` list
names still counts as used when a module routes to it (`brew: available (used by 3 modules)`),
and only a manager nothing reaches reads `(not used)`.

Exits non-zero when the verdict fails (a missing required tool, an invalid config, a config
missing at an explicitly-given `--config`/`CFGD_CONFIG`/`--config-dir` path, a module of the
active profile that is not declared or does not load, a locked module while the cache directory
does not resolve, or a hard-broken profile such as
[ambiguous layout forms](profiles.md#layout)), so `cfgd doctor && cfgd apply` stops before a
broken apply. A module the profile names by registry reference (`community/nvim`) is checked as
the module it installed (`nvim`), so the reference passes when that module loads. `git` is the one required tool,
because cfgd runs it to clone and fetch config sources: a machine without it fails the run,
and `-o json` reports it as `"git": false`. `sops` is needed only for secrets, so a missing
`sops` is a warning. A config missing at the *default* path is the fresh-machine state and
stays a warning (exit 0), as does a supported legacy-flat layout; warnings do not affect the
exit code. With `HOME` unset and nothing else to place the default path (`XDG_CONFIG_HOME`, or
systemd's `CONFIGURATION_DIRECTORY` under a service), the config check fails with
`cannot resolve home directory (HOME unset)` and so does the verdict, since every verb that reads
the config fails the same way there.

Under `spec.hostProfiles` the config section adds two rows: `Host Binding`, the entry this
machine is bound to (`(none)` when it is bound to none, which `-o json` shows by leaving
`hostBinding` out), and `Machine ID`, which reads `match` when the binding was recorded on this
machine's ID, `differs` when it was recorded on another, `unbound` when there is no binding and
`unknown` when either ID or the binding itself cannot be read. A binding recorded under another
machine ID, as on a disk cloned from another machine, is a warning naming the command that rebinds
it:

```
  ⚠ hostProfiles.laptop: bound under another machine ID — run `cfgd host bind laptop` if this machine is meant to run it
```

`-o json` carries the two facts as `config.hostBinding` and `config.machineId`.

A state store that cannot be opened also fails the verdict, because `apply` opens the same store
before it does anything else. The store is the one `--state-dir`, `CFGD_STATE_DIR` or `--scope`
names, or the default state directory, and the row reads `✗ State store: unavailable` with the
open error as its detail. `-o json` carries the same check as `stateStore`:

```json
"stateStore": {
  "accessible": false,
  "message": "cannot determine state directory: config error: cannot locate the per-user state directory: no home directory found (HOME unset); set HOME"
}
```

`message` is `null` when the store opened.

`doctor` opens an existing store read-only, and creates no store and no file beside one. On a machine no `apply` has run
on, the row reads `✓ State store: not created yet` with `` `cfgd apply` creates it `` as its
detail, and the verdict passes. `-o json` adds `"created": false` to `stateStore` in that case
only:

```json
"stateStore": {
  "accessible": true,
  "message": null,
  "created": false
}
```

The module cache is checked the same way, because `apply` and `plan` resolve it before they
open the state store: a cache with nowhere to go (`CFGD_CACHE_DIR`, `XDG_CACHE_HOME` and the
home directory all unset) refuses the run before any `state.db` is created, and fails the
verdict on a `✗ Cache directory: unavailable` row. `-o json` carries it as `cacheDir`, in the
same shape as `stateStore`.

With no home directory set, the `Home directory` row fails when the profile (composed with every
source already in the cache, since `doctor` fetches nothing), or a module it reaches, declares
work under `~/`:

- an env var or alias
- a `~/` file or secret target
- a `~/` source or destination of a backup unit with no `schedule` (one `apply` snapshots)
- a `~/` `workdir` or `creates` guard on a `preApply`, `postApply` or `onChange` script, or on
  a module package's install script
- a `~/` path a system configurator this host runs reads: an `sshKeys` key (one with no `path`
  defaults to `~/.ssh/`), a `systemdUnits` `unitFile`, a `kdeConfig` file (a bare name lives
  under `~/.config` when `XDG_CONFIG_HOME` is unset), or any `launchAgents` entry on macOS
- a secret decrypted with an age key under `~/`
- a package manager `PATH` entry cfgd recorded

`apply`, `plan` and `init --apply` fetch their sources and resolve their modules first, so a
source the cache did not hold yet counts too, and refuse that work before they open the state
store or run any action, writing nothing in its place. An existing
store is only read until then (`apply --plan` checks its saved plan against it the same way), so
a refused run neither migrates it nor recreates its `-wal` and `-shm` files. A replay with no
`state.db` has no store to check its plan against and is refused for the missing home; a store
cfgd cannot read without writing to it (a `-wal` file with no `-shm` beside it) refuses the run
naming that store, and `doctor` reports it on the `State store` row. The verdict fails
with them. With nothing declared there, the row is informational and the verdict passes.
`-o json` reports it as `home`:

```json
"home": {
  "resolved": false,
  "refusal": "cannot write the managed env file ~/.cfgd.env: no home directory found (HOME unset); set HOME"
}
```

`refusal` is `null` when a home is set or nothing declared needs one.

The other commands that need the home for part of their work settle it before they open the
state store too: `status`, `diff` and `verify`, `diff --module` and `status --module --scan`
(the module's env vars), `compliance` and `compliance export` (the file, secret and watch-path
targets, and the export directory), every `backup` verb (each unit's source and
destination), and `module create --apply` and `init --apply` / `--apply-profile` /
`--apply-module` (the plan they apply). A run they refuse for want of the home creates no `state.db`, and leaves an
existing one as it was.

An age key configured under `~/` (`spec.secrets.sops.ageKey`) has no location with no home set.
The `age key` row then reads `no location` with the refusal as its detail: `✗` when a declared
secret decrypts with it, `⚠` otherwise. `-o json` carries the refusal as `secrets.ageKeyError`,
which is absent when the key path resolves.

### `cfgd log`

Show apply history from the state store.

```sh
cfgd log                    # last 20 entries
cfgd log -n 50              # last 50 entries (also --limit)
cfgd log -o json            # JSON apply history
cfgd log --show-output 42   # show captured script output for apply #42
```

The `Scope` column names what each run was scoped to: the profile it applied, or the
`module:<name>` list a `--module` run isolated itself to. A run that named neither shows `-`.

In `-o json` that value stays in the `profile` field (`cfgd log -o json`, and
`.lastApply.profile` in `cfgd status -o json`): the field name is a wire contract and
does not change with the column heading. Read it as the run's scope, not as a profile
name: it holds `module:nvim` for an isolated run and an empty string for a run that
resolved no profile, and older rows may still hold the literal `unknown`.

### `cfgd rollback <apply-id>`

Restore the file backups cfgd took before a previous apply, undoing that apply's file writes.

```sh
cfgd log                          # find the apply ID
cfgd rollback 42                  # restore the files that apply overwrote
cfgd rollback 42 --yes            # skip the confirmation (required without a terminal, or under -o json)
cfgd rollback 42 -o json          # structured result
```

Rollback covers **cfgd's own file writes**: the pre-overwrite backups stored inline in the state
database, not the declarative `spec.backups[]` snapshots that
[`cfgd backup restore`](#cfgd-backup) puts back. Packages installed and system settings changed by
that apply are not reverted. A file or directory that cannot be put back is named, its count is
`filesFailed` in `-o json`, and the command exits `7`: a directory cfgd created stays when it holds
files cfgd did not write. See [File Safety](safety.md#file-backups) for what is captured and for
how long.

### `cfgd sync`

Pull the config repo and every configured source, and report what changed.
Nothing on the machine changes until `cfgd apply` runs.

The header opens on `Config`, `Sources`, `Profile` and `Modules` before the
first fetch, so every row describes the configuration this run started from and
a failed pull is still attributed to a named one. `Sources` names what
`spec.sources[]` declares, whether or not any of them has been fetched yet — a
cold cache changes nothing about the header. The body below reports what the
pull changed; the plan the closing hint invites reads the new set.

`Profile` and `Modules` carry an annotation only for what the RESOLUTION added
beyond the declared list — see [Profiles → Inheritance](profiles.md#inheritance)
and [Modules → Dependency Resolution](modules.md#dependency-resolution) for the
rule and its `(inherits: …)` / `(depends: …)` shapes.

The `Local Repo` section appears only for a config directory under version
control — there is nothing to pull from one that is not.

```
Sync
  Config   ~/.config/cfgd/cfgd.yaml
  Sources  team
  Profile  work
  Modules  core, editor

Local Repo
  ✓ Pulled new changes from remote — commit: 9b1c3d4e5f60 → 4f2a8c1d9e07

✓ Synced
→ Run `cfgd plan` to preview changes, then `cfgd apply`
```

A leg that refused withholds the success verdict and exits non-zero, the same
way `cfgd apply` reports a partial run. A source the reader declined at the
permission prompt is an answered question, so it keeps exit 0. A source whose
new permissions could not be put to anybody (no terminal, or `-o json`) is
reported as failed and exits `1`, with or without `--yes`.

Every source is fetched first, and each new commit is then checked together with the other
subscribed sources. A new commit that `cfgd plan` would refuse, because the source or another one
then breaks its own constraints, is reported as `Not synced` and exits `1`. The checkout and
`sources.lock` return to the commit accepted before it, as they do under `cfgd source update`.

```
Sync
  Config   ~/.config/cfgd/cfgd.yaml
  Sources  team
  Profile  work
  Modules  core, editor

Local Repo
  ⚠ Pull failed — find remote: remote 'origin' does not exist; git CLI exit code 128: fatal: 'origin' does not appear to be a git repository — fatal: Could not read from remote repository. — Please make sure you have the correct access rights — and the repository exists.
  → Add the remote with `git remote add origin <url>`, then re-run `cfgd sync`

⚠ Sync incomplete — local repo not pulled
```

A pull runs the `git` command first and retries with the built-in libgit2. When
both fail to reach the remote, the cause is libgit2's message, without its
`class=…; code=…` tail, then the exit code and the message of `git`. It reads
`git CLI timed out after 300s` when the remote did not answer in that time, and
`git CLI unavailable` when `git` could not run. The hint names the fix for that
kind of refusal: a missing remote, a diverged branch, an unreachable one, a detached
HEAD, an empty repository, or the general case.

`-o json` carries `localPullError` beside `localPulled`, so a consumer sees
the same fact the verdict withheld `Synced` over.

The header's own resolution is a leg like the pull. A configuration that will
not resolve at all (an unknown module, an invalid source name, a cache directory
cfgd cannot create) is reported as `⚠ Sync incomplete — configuration not
resolved`, exits non-zero, and carries `configResolutionError` in `-o json`.
The `Sources` row survives that refusal: the fetch below is about those very
subscriptions, so the row a reader needs most is the one a failed resolution
must not take away. Only `Modules` is missing, nothing having resolved.

The exception is what the header reads off a **cached checkout** and the fetch
then re-judges: a HEAD whose signature the subscription now refuses, a manifest
that will not parse or offers nothing, a source's module that breaks the
source's constraints. Those are starting points, not verdicts:
an informational line reports the reading, the `source:<name>` row settles it,
and the run that repairs a broken cache exits 0 (a fault the fetch does not
clear comes back as a failed source row, or as `configuration not resolved` when
it takes two sources together, so the exit is still non-zero). See
[Demanding signed commits](sources.md#demanding-signed-commits) for the recovery.

### `cfgd pull`

Pull remote changes (git pull only, no apply, nothing pushed). Commits you have
not pushed are rebased onto the ones that arrive.

`cfgd pull` and `cfgd sync`'s `Local Repo` leg read one seam, so they agree on
what a config directory is and on what a refusal costs: a directory under no
version control has nothing to pull and exits 0, and a pull that failed exits
1 from either verb.

```
Pull
∅ Nothing to pull — the config directory is not a git repository
```

```
Pull
⚠ Pull failed — find remote: remote 'origin' does not exist; git CLI exit code 128: fatal: 'origin' does not appear to be a git repository — fatal: Could not read from remote repository. — Please make sure you have the correct access rights — and the repository exists.

→ Add the remote with `git remote add origin <url>`, then re-run `cfgd pull`
```

A pull keeps your uncommitted work. Edits to files the new commits do not touch
stay as they are. When the new commits change a file you have edited or staged,
or add one that already exists untracked or ignored, the pull is refused, the
files are named, and nothing is written. New commits are also refused, with
nothing written, while HEAD is detached or a merge or rebase is waiting to be
finished. `cfgd sync` and the daemon's `autoPull` follow the same rule.

```
Pull
⚠ Pull failed — uncommitted changes would be overwritten: profiles/work.yaml

→ Commit the files or move them out of the config directory, then re-run `cfgd pull`
```

When a commit of yours changes the same lines as one that arrives, the pull is
refused, the files are named, and the branch and the files stay as they were:

```
Pull
⚠ Pull failed — local commits conflict with the remote: profiles/work.yaml

→ Run `git pull --rebase --autostash origin main` in the config directory and resolve the conflict, then re-run `cfgd pull`
```

A merge commit or a signed commit is not rebased, because the merge or the
signature would be lost: the pull is refused as diverged and names the commit.

```
Pull
⚠ Pull failed — cannot fast-forward — remote has diverged: local commit 4c701b3b4615 is signed, which a rebase would undo

→ Run `git pull --no-rebase --autostash origin main` in the config directory to merge the remote's commits, then re-run `cfgd pull`
```

`-o json` carries `status`: `pulled`, `up_to_date`, `not_a_repository` or
`failed`, with `error` filled on the last.

### `cfgd upgrade`

Check for and install cfgd updates from GitHub releases.

```sh
cfgd upgrade                   # download and install latest
cfgd upgrade --check           # check only (exit 0 = current, 2 = update available, 1 = error)
cfgd upgrade --require-cosign  # fail if cosign signature cannot be verified
CFGD_REQUIRE_COSIGN=1 cfgd upgrade
GITHUB_TOKEN=$(gh auth token) cfgd upgrade --check
```

The explicit `cfgd upgrade` runs regardless of `spec.update.policy` and
`--update-policy`. The policy governs the *automatic* check that other commands
run at startup and the daemon runs on a timer; `cfgd --update-policy manual
status` makes no check at all.

#### GitHub token and rate limit

The release check queries the GitHub Releases API, which answers 60 requests an
hour per IP address without a token. When `GITHUB_TOKEN` or `GH_TOKEN` is set,
the query sends it as a bearer token and the account's own limit applies.
`GITHUB_TOKEN` is read first, and an empty value counts as unset. The
automatic update check and the daemon's check read the same two variables.

When the limit is used up, the check fails with the `rate_limited` kind.
`limit` is the request allowance GitHub reported, `resetAt` is when it resets
(RFC 3339, UTC) and `hint` names the two variables:

```json
{
  "error": "rate_limited",
  "name": "0.11.0",
  "currentVersion": "0.11.0",
  "limit": 60,
  "resetAt": "2026-09-21T14:13:20Z",
  "hint": "set GITHUB_TOKEN or GH_TOKEN to a GitHub token to raise the limit"
}
```

Any other refusal from the API fails with `check_failed`.

#### Signature verification

Each release artifact is signed with keyless cosign (Fulcio/OIDC + Rekor).
`cfgd upgrade` verifies the keyless signature over the per-artifact
`<archive>.sha256` file, pinned to a canonical-repo workflow identity (the
`publish-crate.yml` legs that `release.yml` invokes do the signing), then
confirms the downloaded archive matches that trusted checksum. This is the
same recipe documented for manual verification in
[installation.md](installation.md#verifying-downloads).

By default, if the `cosign` CLI isn't installed locally (or the release lacks
the cosign bundle), verification emits a `WARN` and falls back to **SHA256-only**,
which trusts GitHub Releases asset hosting alone.

`--require-cosign` (or `CFGD_REQUIRE_COSIGN=1`) flips the policy from
"warn and proceed" to "block the upgrade." Any condition that would trigger the
fallback fails the upgrade with exit 1 and emits an error_doc with
`error: "cosign_required"` plus `requireCosign: true` in the payload, so
alerting can route strict-mode failures separately from generic install
errors. Recommended for unattended / CI updaters where a silent SHA256-only
fallback should never happen.

The structured-output payload on a successful upgrade carries
`verificationMode` so downstream consumers can detect a fallback even when
strict mode is not requested:

| `verificationMode`       | Meaning                                              |
|--------------------------|------------------------------------------------------|
| `cosign`                 | full cosign signature verified (default policy)      |
| `sha256-only`            | cosign artifacts unavailable → SHA256-only fallback  |
| `strict-cosign-required` | strict mode was requested and honored                |
| `null`                   | no install performed (already at latest)             |

### `cfgd explain`

Show schema and field documentation for resource types.

```sh
cfgd explain module                        # show local Module spec
cfgd explain module-crd                    # show cluster-side Module CRD spec
cfgd explain profile                       # show Profile spec
cfgd explain profile.spec.packages         # show specific field
cfgd explain --recursive machineconfig     # expand all fields
```

Schemas are derived from the live resource types (the `cfgd-core` kind
registry), so `explain` always matches what cfgd actually accepts. Every page
carries a `Docs` row pointing at the page in `docs/` that describes it in
prose, through the same link slot: a kind's header (`cfgd explain module`)
and a field drilldown's (`cfgd explain profile.spec.packages.brew`) alike. A
drilldown's row points at the field's OWN heading when the doc has one
(`### spec.packages.brew` becomes the anchor `#specpackagesbrew`: lowercase,
every character that is not a letter, digit, space or hyphen dropped, spaces
turned to hyphens), and otherwise falls back to the kind's own `#fields`
anchor (the same pointer the kind page's row carries). `--recursive` keeps
this one row at the top of the page; the expanded subtree carries none of its
own.

That row is a link, pinned to the release of cfgd that printed it, so the page
it opens documents the schema the binary just explained rather than whatever
`master` has moved on to. On a terminal that renders OSC 8 hyperlinks the row
shows the short repo-relative path and a click opens the page; everywhere else
(a pipe, a file, a terminal cfgd does not recognize) the row is the full URL,
because a repo-relative path is something no terminal auto-links and no reader
can paste into a browser:

```
Docs        https://github.com/tj-smith47/cfgd/blob/v<version>/docs/spec/module.md#fields
```

`<version>` is the running binary's, so the page a row opens documents the
schema that binary just explained.

`-o yaml` is the one structured format whose payload carries colour: the
serialized YAML is syntax-highlighted in the printer's own theme when the colour
decision is on, and written as plain bytes when it is off (`--color never`,
`NO_COLOR`, `TERM=dumb`, or a stdout that is not a terminal). The bytes under the
escapes are the same document either way, so a consumer piping the output to
`yq` reads exactly what a reader sees on the terminal. `-o json`, `-o name` and
the selector formats never carry an escape at all.

Hyperlinks are detected from the terminal, never from a flag: iTerm2, WezTerm,
VS Code's terminal, Ghostty, Hyper, Windows Terminal, kitty, Alacritty, Konsole,
and any VTE-based terminal (GNOME Terminal, Tilix) from VTE 0.50 on. Inside `tmux`
or `screen` the row is the plain URL whatever the outer terminal is, since a
multiplexer may not forward the escape. Colour is a separate gate —
`--color never`, `NO_COLOR` and a non-terminal stdout all withhold the escape
along with every other one.

`-o json` carries the bare pointer as `docs` and the same release-pinned URL as
an additive `docsUrl` field beside it, on both page shapes: a kind page's
top-level object and a field drilldown's alike.

A field's type is rendered as the named type it resolves to
(`files <[]ModuleFileEntry>`, `scripts <ScriptSpec>`); a field whose schema is an
inline anonymous object keeps the shape word (`system <object>`). The `-o json`
`type` field is unchanged and still carries the shape word: the named type is an
additive `typeName` field beside it.

A field that accepts a fixed set of values lists them:

```
strategy  <FileStrategy> — How the file is deployed. enum: Symlink, Copy, Template, Hardlink, Patch
```

`-o json` carries the same list in an additive `enum` field, present only on
fields that have one.

`--recursive` renders the structure alone: one `name <type> (required)` row per
field, children indented under their own row, accepted values on an indented
`enum:` line, and descriptions omitted. Drop the flag for the described view.

Drilling into an array-of-object field (`profile.backups`) lists the
element's own fields, same as `kubectl explain`. A field that accepts more
than one shape (e.g. `profile.scripts.preApply`, where each entry is either a
bare string or a `{ run, timeout, … }` object) shows every accepted shape
under a `Variants` section, each named by its type (the `$defs` name where the
schema has one, `BrewSpec`; the shape word, `[]string`, where it does not). When
exactly one shape has fields of its own, those fields are the page's `Fields`
list, listed by name and drillable (`profile.spec.packages.brew.taps`) exactly as
a plain object's would be; `--recursive` expands every shape.

Resource types: `module`, `profile`, `configsource`, `config` (aliases:
`cfgdconfig`, `cfgd`), `machineconfig`, `configpolicy`, `clusterconfigpolicy`,
`driftalert`, `module-crd` (the cluster-side Module CRD), `teamconfig`.

### `cfgd <kind> validate`

Validate a resource document against its schema before committing or applying
it. The validating kinds are the author-facing ones:

```sh
cfgd module validate module.yaml              # validate a file
cfgd profile validate profiles/work/profile.yaml
cfgd source validate cfgd-source.yaml
cfgd machineconfig validate mc.yaml
cfgd configpolicy validate policy.yaml
cfgd clusterconfigpolicy validate -           # read from stdin
cat mc.yaml | cfgd machineconfig validate - -o json
```

Validation checks the document's `apiVersion`, rejects unknown fields, and runs
the kind's cross-field rules. An unknown field or a wrong type is named with its
path and line: ``spec.packages[1]: unknown field `versoin`, expected one of …
at line 11 column 7``. For the CRD kinds (`machineconfig`,
`configpolicy`, `clusterconfigpolicy`) those rules are the *same* checks the
operator's admission webhook enforces: one shared implementation, so a document
that passes `validate` is one the cluster will admit.

A path argument reads that file; `-` reads from stdin. Exit code is `0` when the
document is valid and `4` when it is invalid. With `-o json` the result is a
`{"kind", "valid", "errors"}` payload for scripting.

### `cfgd machineconfig` / `cfgd configpolicy` / `cfgd clusterconfigpolicy`

Author-side commands for the three cluster CRD kinds. Each currently exposes a single subcommand,
`validate`, documented together above under [`cfgd <kind> validate`](#cfgd-kind-validate); the
schema for each kind is in [spec/machineconfig.md](spec/machineconfig.md),
[spec/configpolicy.md](spec/configpolicy.md), and
[spec/clusterconfigpolicy.md](spec/clusterconfigpolicy.md).

```sh
cfgd machineconfig validate mc.yaml
cfgd configpolicy validate policy.yaml
cfgd clusterconfigpolicy validate -
```

### `cfgd skill`

Install a provider-native agent skill that teaches your coding agent (Claude
Code, Gemini, Copilot, Codex, Cursor) to author a high-quality cfgd resource.

```sh
cfgd skill install module                 # install for every detected agent (project scope)
cfgd skill install profile --global       # install under ~/ for cross-repo use
cfgd skill install source --provider claude-code --provider gemini
cfgd skill install module --force         # write even for an undetected agent / overwrite
cfgd skill list                           # alias: ls; -g for user scope
cfgd skill update --all                   # re-render every installed skill at the scope
cfgd skill remove module                  # alias: rm
```

| Flag | Meaning |
|---|---|
| `-g` / `--global` | install/list/remove under the user's home dirs instead of the project |
| `--provider <id>` | restrict to named providers, repeatable (`claude-code`, `gemini`, `copilot`, `codex`, `cursor`); default is every detected agent |
| `--force` | write even for an undetected agent, and overwrite an existing skill |
| `--all` | (on `update`) re-render every skill currently installed at the scope |

The six author kinds are `module`, `profile`, `source`, `machineconfig`,
`configpolicy`, `clusterconfigpolicy`. Install is continue-on-error: each
provider's outcome (`installed` / `skipped` / `failed`) is reported and the
command exits non-zero if any targeted provider failed. `copilot` and `cursor`
have no user-scope primitive, so `-g` reports them skipped rather than writing.
With `-o json`, each command emits a `{kind, scope, cfgdVersion, results[]}`
payload. See [Authoring Skills](skill.md) for the provider target matrix, the
quality bar, and when to use this instead of `cfgd generate`.

### `cfgd paths`

Print the resolved config, state, cache, and runtime directories, each with its
effective source (`flag`/`env`/`default`) and the files cfgd owns there.

```sh
cfgd paths                 # human-readable
cfgd paths -o json         # structured (config/state/cache/runtime objects)
cfgd --cache-dir /srv/c paths -o json   # source reflects the override → "flag"
CFGD_STATE_DIR='~/state' cfgd paths    # cfgd expands the ~ to your home directory
```

See [Configuration → File locations](configuration.md#file-locations) for the
per-platform defaults and the override precedence. On a machine with no home
directory, an absolute `XDG_STATE_HOME` or `XDG_CACHE_HOME` still places the state
or cache root, on every platform:

```sh
env -u HOME XDG_CONFIG_HOME=/srv/cfgd/config XDG_STATE_HOME=/srv/cfgd/state \
  XDG_CACHE_HOME=/srv/cfgd/cache cfgd paths
```

### Package tokens

`--package` takes the same token on `profile create`, `profile update`, `module create` and
`module update`, in both directions (prefix with `-` to remove). The token mirrors the schema
path the value is written to:

```
--package <manager>[.<list>]:<name>    # brew:ripgrep, brew.taps:tj-smith47/tap
--package <name>                       # no colon: the platform's native manager
```

| Token | Written to |
|---|---|
| `ripgrep` | the native manager for this platform (`apt`, `brew`, `winget`, …) |
| `brew:ripgrep` | `spec.packages.brew.formulae` |
| `brew.taps:tj-smith47/tap` | `spec.packages.brew.taps` |
| `brew.casks:firefox` | `spec.packages.brew.casks` |
| `snap.classic:code` | `spec.packages.snap.classic` |
| `apt:libc6:amd64` | `spec.packages.apt` (only the first colon splits, so the architecture qualifier stays part of the name) |

A colon-carrying token whose prefix names no manager is an error, never a package name:

```
$ cfgd profile update base --package brew.tap:tj-smith47/tap
unknown package manager 'brew.tap' in '--package brew.tap:tj-smith47/tap'; known: apk, apt, apt.packages, brew, brew.casks, brew.formulae, brew.taps, cargo, cargo.packages, chocolatey, dnf, flatpak, flatpak.packages, go, nix, npm, npm.global, pacman, pipx, pkg, scoop, snap, snap.classic, snap.packages, winget, yum, zypper
```

Confirmation lines name what the entry is, then the schema path the value landed in
(`Added tap: tj-smith47/tap (brew.taps)`, `Added cask: firefox (brew.casks)`,
`Added package: ripgrep (brew)`), so the flag and the file agree about where to look.

## Profile Commands

### `cfgd profile list`

List available profiles. Marks the active one.

### `cfgd profile show`

Show what the profile itself DECLARES: the profiles it inherits from named
rather than folded, and its own modules, aliases, env, preferences, packages,
files, system settings, secrets, scripts and backups (each with its hooks), with
their platform annotations intact. A custom package manager lists the commands it
runs, and each script step shows its first line. Env values are masked by default;
`--show-values` renders them in the clear.

```sh
cfgd profile show work                # what this profile declares
cfgd profile show work --resolved     # the merged view, every layer folded in
cfgd profile show work --show-values  # reveal full env values
```

`--resolved` renders the fully merged profile plus the `Layers` section naming
what contributed to it.

### `cfgd profile switch <name>`

Point this machine at profile `<name>`. Alias: `cfgd profile use <name>`.

Without `spec.hostProfiles` it writes `spec.profile`. Under `spec.hostProfiles` the
profile a machine runs comes from its entry, so the switch writes that entry: the one
this machine is bound to, or the one its short hostname matches. `spec.profile` and
every other entry stay as they were:

```
Switch Profile
✓ Switched profile: work → personal — hostProfiles entry laptop
```

Under `-o json` the payload carries `from` (the profile the entry named before),
`to`, and `entry`. A machine running no entry is refused with `host_unbound`, since
writing `spec.profile` would change nothing it runs; bind it with `cfgd host bind
<entry>`, or add an entry with `cfgd host set <name> <profile>`.

### `cfgd profile create <name>`

Create a new profile. Interactive if no flags provided.

```sh
cfgd profile create work-linux \
  --inherit base \
  --module nvim --module tmux \
  --package apt:build-essential \
  --env EDITOR=vim \
  --alias vim=nvim \
  --file ~/.config/starship.toml \
  --secret secrets/api-key.enc:~/.config/app/key \
  --pre-apply scripts/setup.sh
```

| Flag | Description |
|---|---|
| `--inherit <name>` | Inherit from profile (repeatable) |
| `--module <name>` | Include module (repeatable) |
| `--package <manager[.list]:name>` | Add package (repeatable); see [Package tokens](#package-tokens) |
| `--env <key=value>` | Set env var (repeatable) |
| `--alias <name=command>` | Set shell alias (repeatable) |
| `--system <key=value>` | Set system setting (repeatable) |
| `--file <path>` | Manage file (repeatable) |
| `--private-files` | Mark files as private (gitignored) |
| `--secret <source:target>` | Add secret (repeatable) |
| `--pre-apply <script>` | Add pre-apply script (repeatable) |
| `--post-apply <script>` | Add post-apply script (repeatable) |
| `--pre-reconcile <script>` | Add pre-reconcile script (repeatable) |
| `--post-reconcile <script>` | Add post-reconcile script (repeatable) |
| `--on-change <script>` | Add on-change script (repeatable) |
| `--on-drift <script>` | Add on-drift script (repeatable) |

### `cfgd profile update [name]`

Modify an existing profile. When no name is given, defaults to the active profile. Prefix a value with `-` to remove it.

![authoring a profile from the CLI](../demo/cfgd-author.gif)
*Explain a field, add a package and an alias, preview, then converge: no editor needed.*

```sh
cfgd profile update --package brew:jq
cfgd profile update work --module new-tool --module -old-tool
cfgd profile update work --package brew:jq --package -brew:unused --alias vim=nvim --alias -old
```

Removing a module also removes its `modules.lock` entry and recorded state, and offers to remove
the files it deployed, once nothing else needs the module. The command keeps all three, and says
why, while any of these holds:

- another profile lists the module, by its own name or through a registry (`community/tmux`)
- a profile of a subscribed source lists it, or a tier of the source's policy, or your `overrides` for
  that source
- another module's `depends:` names it
- a profile or a module that might do so cannot be read, or its source or locked module is not
  downloaded yet

Everything the removals read is read first. A lockfile that does not parse, a state store that
cannot be read, or a `~/` file target with no home directory to resolve it stops the command before
anything changes, whichever of several `--module -<name>` flags it belongs to, and the records are
removed only after the profile is saved.

`--yes` answers both questions the removal asks: whether to remove the deployed files, and whether
to restore each `.cfgd-backup` copy beside them that holds what cfgd last replaced there. Any
other copy stays and is named. With no terminal (or under `-o json`) and no `--yes`, a removal that
would ask is refused with `confirmation_required` before anything changes.

A file changed since cfgd deployed it stays, with `--yes` too, and so does one another module or the
profile declares. Each is named with the reason, and a `.cfgd-backup` copy beside it stays as well.
When the remaining config does not resolve, all the deployed files stay. `-o json` lists every file
that stays in `keptFiles`, each with its `path` and `reason`.

The `modules.lock` entry stays while the removal is unfinished: you declined to remove the deployed
files, the remaining config does not resolve, or a file or `.cfgd-backup` copy could not be taken
back or put back. Running the same `--module -<name>` again finishes it, although the profile no
longer lists the module.

A module taken off the list by editing the profile is
[withdrawn by the next `cfgd apply`](safety.md#files-taken-out-of-the-config), lock entry included.

| Flag | Description |
|---|---|
| `--inherit <name>` | Add/remove inherited profile (prefix with `-` to remove) |
| `--module <name>` | Add/remove module (prefix with `-` to remove) |
| `--package <manager[.list]:name>` | Add/remove package (prefix with `-` to remove); see [Package tokens](#package-tokens) |
| `--file <path>` | Add/remove file (prefix with `-` to remove by target); `<path>:<target>` deploys it elsewhere, for a file already managed too |
| `--env <KEY=VALUE>` | Add/remove env var (prefix with `-` to remove by key) |
| `--alias <name=cmd>` | Add/remove alias (prefix with `-` to remove by name) |
| `--system <key=val>` | Add/remove system setting (prefix with `-` to remove by key, or by the name `cfgd profile show` lists: `-git.user.name`) |
| `--secret <src:tgt>` | Add/remove secret (prefix with `-` to remove by target) |
| `--pre-apply <script>` | Add/remove pre-apply script (prefix with `-` to remove) |
| `--post-apply <script>` | Add/remove post-apply script (prefix with `-` to remove) |
| `--pre-reconcile <script>` | Add/remove pre-reconcile script (prefix with `-` to remove) |
| `--post-reconcile <script>` | Add/remove post-reconcile script (prefix with `-` to remove) |
| `--on-change <script>` | Add/remove on-change script (prefix with `-` to remove) |
| `--on-drift <script>` | Add/remove on-drift script (prefix with `-` to remove) |
| `--private-files` | Mark all `--file` entries as private (local-only, excluded from git) |
| `--allow-unsigned` | Allow unsigned modules even when require-signatures is enabled |

### `cfgd profile edit <name>`

Open profile in `$EDITOR` with post-save validation.

### `cfgd profile delete <name>`

Delete a profile. Refuses the profile this run selects and the one `spec.profile`
declares, even when `--profile`, `CFGD_PROFILE` or a `spec.hostProfiles` binding
selects another (`active_profile` for the selected one, `declared_profile` for
`spec.profile`). Also refuses a profile other profiles
inherit, and a profile any `spec.hostProfiles` entry names (`host_profile_in_use`, with
the entries listed under `entries` in `-o json`): point each entry at another
profile with `cfgd host set <name> <profile>` first.

```sh
cfgd profile delete dev --yes               # skip confirmation
cfgd profile delete dev --ignore-not-found  # exit 0 if dev doesn't exist
```

`--ignore-not-found` exits `0` with a no-op message when the profile doesn't
exist (without the flag, exit `6`). It only affects the not-found case: deleting the active profile
still fails (exit `1`).

When the profile's directory still holds payload files (e.g. `files/`), a
second confirmation gates removing the directory too; declining keeps it in
place. Both confirmations are gathered before anything is deleted, so aborting
at either prompt (Ctrl-C/EOF) leaves the profile fully intact. `--yes` skips
both confirmations.

### `cfgd profile migrate [name]`

Move a legacy flat profile manifest (`profiles/<name>.yaml`) into the canonical
bundle layout (`profiles/<name>/profile.yaml`). The bundle directory may already
exist holding `files/`; the manifest joins its payload. Uses `git mv` when the
config directory is a git work tree (preserving history), a plain rename
otherwise. If a manifest is tracked but `git mv` fails (e.g. index lock
contention), a warning is printed and the move falls back to a plain rename:
the migration succeeds but git history is not preserved for that file. Profile
references are by name, so no manifest content changes.

```sh
cfgd profile migrate work                   # migrate a single profile
cfgd profile migrate --all                  # migrate every legacy profile
cfgd profile migrate --all --dry-run        # print the move plan, change nothing
cfgd profile migrate work --yes             # skip confirmation
```

| Flag | Description |
|---|---|
| `--all` | Migrate every legacy profile (mutually exclusive with `name`) |
| `--dry-run` | Print the move plan without changing anything; exits non-zero if any planned profile would fail (matching a real run) |

Idempotent: already-canonical profiles report "already canonical" and are left
untouched. With `--all`, migration continues past per-profile failures and exits
non-zero if any profile failed (each is reported). An ambiguous profile (both
`profiles/work/profile.yaml` and `profiles/work.yaml` present) is refused as a
failure rather than migrated.

## Module Commands

### `cfgd module list`

List all available modules with their state: `Synced`, `Installed`, `Failed`,
or `NotApplied`. This surface runs no check of its own, so a module reads
`Synced` only where another check covers it — a machine-wide scan on record,
or a scoped scan of that module — and `Installed` otherwise. The `-o json`
payload's `status` field carries the stored token instead (`installed`,
`error`, `pending`, `available`).

### `cfgd module show <name>`

Show what the module DECLARES: its packages, files, env, aliases and lifecycle
scripts, conditions intact. A package renders every manager it names, its
`prefer` order and its `minVersion`; a `platforms:`-gated entry renders with
its platform annotation on every host. Env variable values are masked by
default (`***` with the last 3 characters).

```sh
cfgd module show my-tool                 # what the module declares
cfgd module show my-tool --resolved      # what this host resolves it to
cfgd module show my-tool --show-values   # reveal full env values
cfgd module show my-tool --show-scripts  # each script's full body
cfgd module show my-tool --show-all      # both
```

A module that only a [source](sources.md) delivers is shown too, with `source:<name>`
as its `Source`. When the source is not allowed to deliver what the module holds (a
script, a file outside `allowedTargetPaths`), a warning row says why, `-o json` carries
the same text as `violation`, and `module export` refuses the module with exit code 4.

`module show` and `module export` read the module they name and no other, apart from
the `depends` of an exported module, which must exist.
`--module` on `status`, `diff`, `verify`, `plan` and `apply` reads the modules
it names and the ones they depend on. Another module whose file is invalid does
not fail any of them. A command that reads every module, such as `module list`, stops at
an invalid one and names the module and its file:

```
✗ module 'my-tool' (/home/me/.config/cfgd/modules/my-tool/module.yaml): config error: yaml parse error: metadata: metadata.version '0.10' is not a valid semantic version: expected MAJOR.MINOR.PATCH with optional pre-release and build metadata (for example 1.2.0 or 2.0.0-rc.1) at line 4 column 3
```

`--resolved` re-renders the `Packages` section as what THIS host made of the
declaration: the manager that won, the version it offers, the entries the
platform gate skipped, and the ones no available manager can satisfy.

```
Packages
  ✓ ripgrep → 14.1.0 via brew
  ◉ winget-only-tool, platforms: windows — skipped (platform filter)
  ⚠ obscure-tool (prefer: nix; min: 1.0) — unresolved: no manager available on this platform
```

What the machine and the state store say about the module (whether it is
installed, when it was last applied, its recorded content hashes, its locked
commit) belongs to `cfgd status <name>`, `cfgd module list` and `cfgd diff`.
`module show` probes no manager unless `--resolved` asks it to, and reads one
record of the state store: which links sources have delivered, for the warning
row above. It creates no store where there is none.

The `Scripts` section lists every lifecycle hook the module declares, in the
order the hooks run, each step one row of its own. No drift engine ever watches
a hook body, so every row is a bare declaration, never a verdict glyph:

```
Scripts
  preApply
    mkdir -p ~/.config/dev-tools
  postApply
    echo 'post-apply hook ran'
    systemctl --user daemon-reload
  onDrift
    notify-send 'dev-tools drifted'
```

`--show-scripts` / `-s` renders each step's whole body, highlighted, under a
line stating the step's position and the knobs it declares; `--show-all` / `-a`
adds the full env values `--show-values` reveals:

```
Scripts
  postApply
    1/2 · timeout 120s · continueOnError
    if command -v pipx >/dev/null 2>&1; then
      pipx install --force pynvim
    fi

    2/2
    echo done
```

### `cfgd module export <name>`

Export a module to another format.

```sh
cfgd module export my-tool --as devcontainer                # current directory
cfgd module export my-tool --as devcontainer --dir out/     # custom output dir
```

Generates a [DevContainer Feature](https://containers.dev/implementors/features/) in `<dir>/<name>`, suitable for publishing to GHCR or another OCI registry: `install.sh`, `devcontainer-feature.json`, and a copy of the module directory under `cfgd-config/`. The copy leaves out `.git` and every file the module declares `private` or encrypted. An export replaces the copy an earlier one left, and refuses a `--dir` that would write the Feature over the module itself.

`install.sh` runs as root while a Debian or Ubuntu image is built. It installs the module's packages, env, aliases and plain files and runs its `preApply` and `postApply` hooks, in the order `cfgd apply` does. `~` and `$HOME` mean the home directory of the devcontainer's user (`_REMOTE_USER_HOME`) everywhere in it, scripts included, and that user owns the home directory when it finishes.

- **Version:** the module's `metadata.version`, or `1.0.0` when it declares none.
- **Packages:** `prefer`, `deny`, `aliases` and `platforms` choose between `apt` and the package's own `script`, the two installers a Feature uses. A package with `prefer: [brew, apt]` is installed by `apt`, where `cfgd apply` on Debian would set up Homebrew first. A script runs under its `creates`, `onlyIf` and `unless` guards.
- **`minVersion`:** after `apt` installs a package that declares one, `install.sh` compares the installed version with `dpkg --compare-versions` and fails the build, naming the package, when it is lower. The declaration means what it means to `cfgd apply`: `v1.2.0`, `1.2` and `1.2.0-3` are one floor, since a leading `v`, a trailing `.0` and the distro's own revision do not count. A `minVersion` cfgd cannot compare (`>=9`, or the four-part `1.2.3.4`) is left out, and the package is installed unchecked. When the package lists both installers, the script is used, because the version `apt` will offer is unknown until the image is built.
- **Platforms:** an entry limited to one architecture or to one of the two distributions is decided while the image builds. A module limited that way installs nothing in the other images.
- **Env:** `install.sh` writes each `spec.env` entry to `/etc/profile.d/cfgd-<name>.sh` with the [same expansion rules](modules.md#what-expands-in-a-value) as `cfgd apply`, a `~` leading the value or following a `:` included, for login shells. A value that needs no expansion is also in the Feature's `containerEnv`, which every process of the container sees, non-login shells included. It stays with login shells alone when it holds a `$`, a home directory `~` or a newline, when it is declared for some images only, or when the build itself uses the variable (`PATH` and the others under **Option names**). Each entry is also an option. The option's default is empty and its description states the module's value, which `install.sh` uses unless the option is given one. An option reaches login shells, since a Feature's `containerEnv` is fixed when it is published. To change a `containerEnv` value for every process, set the option and the variable in `containerEnv` of your `devcontainer.json`.
- **Option names:** an option's id is the variable's name. It gains a trailing `_` where devcontainer tooling would pass two options in one variable (`http_proxy` and `HTTP_PROXY`), and for the names the build itself needs: `PATH`, `HOME`, `IFS`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `_REMOTE_USER`, `_CONTAINER_USER`, `_REMOTE_USER_HOME` and `_CONTAINER_USER_HOME`.
- **Aliases:** written to `/usr/local/share/cfgd/aliases/<name>.sh`, which the user's `.bashrc` and `.zshrc` read, each when its shell is in the image.
- **Files:** copied to their targets with their `permissions`, whatever `strategy` they declare, since the build deletes the directory a link would point into. A file the image already has at a target is kept beside it as `<target>.cfgd-backup`, or as `<target>.cfgd-backup.<timestamp>` when that name is taken. A file that already holds the declared contents is replaced with no copy.
- **Dependencies:** the Feature does not install the modules in `depends`. The export names each one, and refuses a name that is no module of your configuration, of its lockfile or of a source you subscribe to. Export each dependency too, and list its Feature beside this one in `devcontainer.json`. The Feature does not declare them either, because only you know the id each is published under. To have one installed first, add `"installsAfter": ["<published id of the module>"]` to the exported `devcontainer-feature.json`; the warning gives the line.
- **Hooks:** each runs with its `shell`, `workdir` and guards, and with the environment `cfgd apply` gives it: `CFGD_MODULE_DIR` (the copy of the module, so a script can source a file beside it), `CFGD_MODULE_NAME`, `CFGD_CONFIG_DIR`, `CFGD_PHASE`, `CFGD_CONTEXT`, `CFGD_PROFILE` (`unknown`, since a Feature has no profile) and every `spec.env` entry. A failing `postApply` hook does not fail the build unless it sets `continueOnError: false`; a failing `preApply` hook does unless it sets `continueOnError: true`.

What a Feature cannot carry is left out, and the export names each entry with the reason:

- a package that neither `apt` nor a script installs
- a module in `depends`
- a `minVersion` cfgd cannot compare
- a file that is a template, a patch, encrypted, `private`, or missing from the module
- a file whose target is not a usable path: relative, `~`, `/`, or one ending in `..`
- an entry in the module directory that is not a regular file, a directory or a link, such as a socket or a pipe
- a link in the module that leads outside it
- `system` settings
- `onChange`, `onDrift`, `preReconcile` and `postReconcile` hooks, and an `interactive` hook
- a script file `cfgd apply` refuses to run: one with no executable bit, or one whose hook sets `shell`
- a hook whose `shell` is `pwsh` or `cmd` and whose command names a script of the module
- a hook's `timeout` and `idleTimeout` (the hook runs with no limit)
- an entry limited to another platform
- a module limited to another platform, followed by each entry it declares

Each is one warning on the terminal and one row of `leftOut` under `-o json` (always present, empty when nothing is left out). A row has a `kind`: `module`, `dependency`, `package`, `minVersion`, `file`, `env`, `alias`, `system`, `hook` or `timeout`.

```
$ cfgd module export my-tool --as devcontainer
⚠ Left out package 'mas': the Feature installs only through apt or a script
⚠ Left out hook 'onDrift: notify-send drift': an image build runs only the preApply and postApply hooks
✓ Exported module 'my-tool' as DevContainer Feature
```

```json
"leftOut": [
  { "kind": "package", "name": "mas", "reason": "the Feature installs only through apt or a script" },
  { "kind": "hook", "name": "onDrift: notify-send drift", "reason": "an image build runs only the preApply and postApply hooks" }
]
```

### `cfgd module create <name>`

Create a new local module.

```sh
cfgd module create my-tool \
  --depends node \
  --package neovim \
  --file ~/.config/tool/config.toml \
  --post-apply "tool --setup" \
  --set package.neovim.minVersion=0.9 \
  --set package.neovim.prefer=brew,snap,apt
```

| Flag | Description |
|---|---|
| `--description <text>` | Module description |
| `--depends <name>` | Dependency on another module (repeatable) |
| `--package <manager[.list]:name>` | Add package (repeatable); see [Package tokens](#package-tokens) |
| `--file <path>` | Import file (repeatable) |
| `--private-files` | Mark files as private |
| `--env <key=value>` | Set env var (repeatable) |
| `--alias <name=command>` | Set shell alias (repeatable) |
| `--post-apply <cmd>` | Post-apply script (repeatable) |
| `--set <key=value>` | Helm-style override (repeatable) |
| `--apply` | Apply the module immediately after creating it. It asks first; without a terminal, or under `-o json`, pass `--yes`, or the command exits `1` (`confirmation_required`) before it creates anything |

### `cfgd module update <name>`

Modify a local module. Prefix a value with `-` to remove it.

```sh
cfgd module update nvim --package fd --package -unused
cfgd module update nvim --depends node --env EDITOR=nvim --alias vim=nvim
```

| Flag | Description |
|---|---|
| `--package <manager[.list]:name>` | Add/remove package (prefix with `-` to remove); see [Package tokens](#package-tokens) |
| `--file <path>` | Add/remove file (prefix with `-` to remove by target); `<path>:<target>` deploys it elsewhere, for a file already managed too |
| `--env <KEY=VALUE>` | Add/remove env var (prefix with `-` to remove by key) |
| `--alias <name=cmd>` | Add/remove alias (prefix with `-` to remove by name) |
| `--depends <name>` | Add/remove dependency (prefix with `-` to remove) |
| `--post-apply <cmd>` | Add/remove post-apply script (prefix with `-` to remove) |
| `--private-files` | Mark all `--file` entries as private (local-only, excluded from git) |
| `--set <key=value>` | Helm-style override (repeatable) |
| `--description <text>` | Set description |

### `cfgd module edit <name>`

Open module.yaml in `$EDITOR`.

### `cfgd module delete <name>`

Delete a local module. Any files that were adopted (moved into the module and symlinked back) are automatically restored to their original locations before the module directory is removed.
With no profile selected, the module's variables, aliases and `PATH` entries leave the env files in
the same command. With one selected, the next `cfgd apply` takes them out.

```sh
cfgd module delete nvim                   # restores symlinked files, then deletes modules/nvim/
cfgd module delete nvim -y                 # skip confirmation
cfgd module delete nvim --purge            # remove deployed target files instead of restoring them
cfgd module delete nvim --ignore-not-found # exit 0 if nvim doesn't exist
```

| Flag | Description |
|---|---|
| `--purge` | Remove files deployed by this module to target locations instead of restoring symlinks |
| `--ignore-not-found` | Exit `0` with a no-op message when the module doesn't exist (without the flag, exit `6`); the in-use guard (referenced by a profile, by its own name or as `<registry>/<name>`) still applies, and a profile that cannot be read is named in a warning |

A module whose `module.yaml` cannot be read or parsed is not deleted, with or without
`--purge`: the files it declares are unknown, so none of them can be purged or restored. The
run exits non-zero before it asks or removes anything, names the parse failure and lists the
files the state store records as deployed from the module. `-o json` carries the kind
`module_unreadable` with `path`, `purge` and `deployedFiles`. Fix the document and run the
delete again, or remove the directory by hand and run the delete again.

A module whose directory is already gone, removed by hand or never here because the module is a
remote one, has its records deleted: the `modules.lock` entry, the applied state and the list of
deployed files. `--purge` removes those files too; without it they stay and a warning names them. A
deployed link that still resolves keeps its record, which keeps the checkout it points into. The
delete is refused with `in_use` while something still needs the module, for the reasons listed under
[`cfgd profile update`](#cfgd-profile-update-name). `-o json` carries `directoryMissing: true`. The
packages the module installed are uninstalled by the next apply, once nothing else wants them.

### `cfgd module upgrade <name>`

Upgrade a remote (locked) module to a new version.

```sh
cfgd module upgrade tmux                     # latest available
cfgd module upgrade tmux --ref tmux/v2.0     # specific version
cfgd module upgrade tmux --yes               # skip confirmation
cfgd module upgrade tmux --allow-unsigned    # allow unsigned modules
```

The confirmation screen lists the spec changes, each one in full. A post-apply
script that was added, removed or edited gets a row naming the change, with the
whole step under it in the same form `cfgd module show --show-scripts` uses, so
you approve the exact text that will run. An edited step reads as the old one
removed and the new one added.

### `cfgd module search <query>`

Search configured registries for modules matching a query.

### `cfgd module registry`

Manage module registries.

```sh
cfgd module registry add cfgd-community/modules            # GitHub shorthand
cfgd module registry add https://github.com/cfgd-community/modules.git
cfgd module registry add https://github.com/myorg/modules.git --name myorg
cfgd module registry add https://gitlab.example.com/myorg/modules.git --name myorg
cfgd module registry list
cfgd module registry remove community
cfgd module registry remove community --ignore-not-found  # exit 0 if absent
cfgd module registry rename community cfgd-community
```

The URL may be any git URL, or the GitHub shorthand `owner/repo`. Only GitHub URLs
can supply a default registry name (the org), so pass `--name` when adding a
registry hosted anywhere else.

`module registry remove --ignore-not-found` exits `0` with a no-op message when
the registry is absent (without the flag, exit `6`).

### `cfgd module push <dir>`

Push a module directory (containing `module.yaml`) to an OCI registry as an artifact.

```sh
cfgd module push ./my-module --artifact ghcr.io/me/my-module:1.0.0
cfgd module push ./my-module --artifact ghcr.io/me/my-module:1.0.0 --sign --attest
```

| Flag | Description |
|---|---|
| `--artifact <ref>` | OCI artifact reference (required, e.g. `ghcr.io/myorg/mymodule:v1.0.0`) |
| `--platform <os/arch[/variant]>` | Platform the module is built for (default: this host's OS/arch) |
| `--apply` | Apply the module after pushing |
| `--sign` | Sign with cosign (keyless by default) |
| `--key <path>` | Signing key path |
| `--attest` | Attach SLSA provenance attestation |

The registry login is `REGISTRY_USERNAME` / `REGISTRY_PASSWORD` when both are set, else the one
`docker login` stored: in `~/.docker/config.json` (or the `config.json` in `$DOCKER_CONFIG`), or in
the credential helper that file names under `credHelpers` or `credsStore`. `module pull` and every
other registry read take the same one.

A platform is `os/arch` or `os/arch/variant` (`linux/amd64`, `linux/arm/v7`); a third segment is
written to the index entry's OCI `variant` field, and an empty segment, a fourth segment or a comma
list is a usage error. Pushes of different platforms to one tag accumulate into an OCI index at that
tag; a push without `--platform` is a push for this host's platform. Each push also tags its own manifest
`<tag>-<os>-<arch>` (`<tag>-<os>-<arch>-<variant>` for a variant), a later push of the same platform replaces that platform's entry, and a
digest reference is refused (a digest cannot be re-pointed). A tag holding a manifest with no
`cfgd.io/platform` annotation is refused before anything is uploaded: delete that tag in the
registry, or push to another tag. So is a tag whose `Docker-Content-Digest` header names other
bytes than the manifest it serves, since the index would list that manifest under a digest no pull
accepts. Each digest a push reports and signs is the sha256 of the bytes
it sent; a registry whose `Docker-Content-Digest` header names another digest fails the push
before anything is signed. `--sign` and `--attest` name the digest the tag resolves to after
the push, so the signature and the provenance land on what this push left there. When that is an
index, they also name this push's manifest under it, so `<tag>-<os>-<arch>` verifies too.
`module build --sign` signs the same way.

```sh
cfgd module push ./mod-amd64 --artifact ghcr.io/me/my-module:1.0.0 --platform linux/amd64
cfgd module push ./mod-arm64 --artifact ghcr.io/me/my-module:1.0.0 --platform linux/arm64 -o json
```

```json
{
  "dir": "./mod-arm64",
  "artifact": "ghcr.io/me/my-module:1.0.0",
  "platform": "linux/arm64",
  "digest": "sha256:<this platform's manifest>",
  "indexDigest": "sha256:<the index the tag now resolves to>",
  "signed": false,
  "attestation": false,
  "applied": null
}
```

`indexDigest` is `null` when the tag holds the pushed manifest alone.

### `cfgd module pull <ref>`

Pull a module artifact from an OCI registry into a local directory.

```sh
cfgd module pull ghcr.io/me/my-module:1.0.0 --dir modules/my-module
cfgd module pull ghcr.io/me/my-module:1.0.0 --dir modules/my-module --require-signature
```

| Flag | Description |
|---|---|
| `--dir <path>` | Directory to extract the module into (required) |
| `--platform <os/arch[/variant]>` | Platform to take out of a multi-platform artifact (default: this host's OS/arch) |
| `--require-signature` | Require a cosign signature on the artifact |
| `--verify-attest` | Verify the SLSA provenance attestation |
| `--key <path>` | Public key for signature verification |
| `--certificate-identity <id>` | Expected certificate identity for keyless verification |
| `--certificate-oidc-issuer <url>` | Expected OIDC issuer for keyless verification |

When the tag names an OCI index, pull takes the entry whose platform matches `--platform` (or this
host) and fails naming the platforms the index lists when none matches. A platform naming a variant
takes that variant's entry; one naming none takes the entry naming none, else the first entry for its
os and architecture (`linux/arm64` takes a `linux/arm64/v8` entry). A tag naming one manifest
is pulled as it is. `--require-signature` and `--verify-attest` check the digest the tag resolved to
on the one read the pull extracts from, before anything is extracted. That digest is the sha256 of
the bytes read; a registry whose `Docker-Content-Digest` header names another digest is refused
before any check runs.

Only a registry's own `404` reports something missing: `manifest not found` for the tag or index
entry, `blob not found` for a layer. A registry that cannot be reached or answers with any other
HTTP error fails with `registry request failed`. One that refuses the credential (a 401 or 403,
before or after a token exchange) fails with `registry authentication failed`. Both carry the
cause.

```sh
cfgd module pull ghcr.io/me/my-module:1.0.0 --dir out --platform linux/arm64 -o json
```

```json
{
  "artifact": "ghcr.io/me/my-module:1.0.0",
  "output": "out",
  "digest": "sha256:<the linux/arm64 manifest>",
  "indexDigest": "sha256:<the index the tag resolves to>",
  "signatureVerified": false,
  "attestationVerified": false,
  "moduleName": "my-module",
  "moduleDescription": null,
  "packageCount": 0,
  "fileCount": 0
}
```

`indexDigest` is `null` when the tag names one manifest.

### `cfgd module build <dir>`

Build a module into an OCI-ready artifact using Docker or Podman.

```sh
cfgd module build ./my-module --artifact ghcr.io/me/my-module:1.0.0
cfgd module build ./my-module --target linux/amd64,linux/arm64
```

| Flag | Description |
|---|---|
| `--target <platforms>` | Target platform(s) as `os/arch[/variant]`, comma-separated (e.g. `linux/amd64,linux/arm/v7`) |
| `--base-image <ref>` | Base container image (default: `ubuntu:22.04`) |
| `--artifact <ref>` | OCI artifact reference to tag the build with |
| `--sign` | Sign with cosign |
| `--key <path>` | Signing key path |

Several `--target` platforms push one OCI index to `--artifact` that lists exactly those platforms:
it replaces whatever the tag listed before, other platforms included. A build for one platform (one
`--target`, or none for this host) pushes the way `cfgd module push` does, so it joins
any other platforms the tag already lists. An `--artifact` naming a digest is refused before
anything is uploaded, whatever the number of targets.
`--sign` signs the digest the tag resolves to after the push and, when that is an index, each
manifest this build put under it, so every `<tag>-<os>-<arch>[-<variant>]` it pushed verifies.
With `-o json` the payload's `indexDigest` names the index the tag resolves to, and is `null` when
the tag holds the one manifest alone.

### `cfgd module keys`

Manage cosign signing keys for module artifacts.

```sh
cfgd module keys generate --dir keys/          # new key pair
cfgd module keys list                          # known signing keys
cfgd module keys list --dir keys/              # only that directory
cfgd module keys rotate --dir keys/ --artifacts ghcr.io/me/my-module:1.0.0
```

`generate` writes a new cosign key pair (`-d`/`--dir`, default: current
directory). `rotate` generates a new pair in place of the `cosign.key` in
`--dir` and re-signs the artifacts named by `--artifacts` (repeatable).

`list` takes the same `-d`/`--dir`: given one, that directory is the whole
search; given none, the current directory and `~/.cfgd` are both probed. The
`Private Key` column says whether the private half sits beside the public one,
and `-o json` states it as `privateKeyPresent`.

## Source Commands

### `cfgd source add <url>`

Subscribe to a config source.

```sh
cfgd source add git@github.com:acme/dev-config.git \
  --priority 500 \
  --accept-recommended \
  --sync-interval 1h
```

| Flag | Description |
|---|---|
| `--name <name>` | Name for this source (default: inferred from URL). `local` stands for your own config and is refused; see [A source named local](sources.md#a-source-named-local) |
| `--branch <name>` | Git branch to subscribe to (default: the remote's default branch) |
| `--source-profile <profile>` | The source's profile to subscribe to (default: the one its `platformProfiles` names for this platform, the only one it provides, or a prompt). The global `--profile` keeps its meaning here: the profile this run uses |
| `--priority <n>` | Priority for conflict resolution (default: 500; local config is 1000) |
| `--accept-recommended` | Accept recommended items |
| `--opt-in <item>` | Opt in to specific items (repeatable) |
| `--sync-interval <dur>` | Sync interval (`30m`, `1h`, `6h`) |
| `--auto-apply` | Reconcile and apply immediately after a refresh that changed this source, regardless of `daemon.reconcile.driftPolicy`; items awaiting a decision stay withheld |
| `--pin-version <range>` | Pin to a semver version range (`~1.0`, `>=2.0`) |
| `--require-signed-commits` | Demand a valid signature on this source's HEAD commit. Enforced by the subscribing clone itself, so an unsigned HEAD refuses the subscription |
| `--allow-scripts` | Let this source's lifecycle scripts run even when its own `constraints.noScripts` would reject them |

The URL may be any git URL or the GitHub shorthand `owner/repo`, both equally
supported:

```sh
cfgd source add acme/dev-config                              # GitHub shorthand
cfgd source add https://github.com/acme/dev-config.git
cfgd source add https://gitlab.example.com/acme/dev-config.git
```

A source origin must be a remote. A local path (absolute, relative or
`file://`) is refused, because a source delivers files, packages and scripts
to this machine and its origin has to be something a subscriber can fetch, pin
and verify rather than a directory anything on the host can rewrite. An
existing local path is never silently expanded into a GitHub URL either: it is
reported as the local path it is. To try a source out before publishing it, see
[testing a source locally](sources.md#testing-a-source-locally).

The source is composed with your profile before anything is recorded. One that
breaks its own [constraints](sources.md#source-constraints), or that your profile
cannot be combined with (it changes an item the source locks), is refused with
the exit code `cfgd apply` would stop at, and nothing is written.

### `cfgd source list`

List subscribed sources.

```
Sources
Name       Source                                   Priority  Status  Last Sync  Signed
───────────────────────────────────────────────────────────────────────────────────────
acme-corp  https://github.com/acme-corp/dev-config  500       Active  2h ago     yes
```

`Last Sync` is the age of the last successful fetch (`never` when the source has
not been fetched yet); `Signed` says whether that fetched commit carried a
verified signature. Both read from recorded state rather than from `cfgd.yaml`,
which is why they are on the default table: they are the columns that change
between one listing and the next. A column no listed source can fill is left off
the table rather than padded with `-` (`Commit` and `Signed` before the first
fetch, `Drift`, which only the daemon's own `cfgd daemon status` holds); the
`-o json` / `-o yaml` payload keeps every field, with the exact ISO 8601 instant
in `lastFetched`. A row nothing declares (the implicit `local` layer on
`cfgd daemon status`) reads `-` in `Source`, `Priority` and `Requires Signed`
rather than a default, and carries `null` there on the wire.
`--wide` adds a `Version` column carrying the source's self-reported
`metadata.version`.

### `cfgd source show <name>`

Show what the subscription DECLARES: the source's URL, branch, priority and
knobs, the profiles its manifest provides, the policy breakdown, conflicts, and
the modules the source delivers (its manifest `provides.modules` allow-list).
The delivered modules appear under a `Modules` section in human output and as a
`modules` array in the structured (`-o json`/`-o yaml`) payload. A nested
profile's env values are masked; `--show-values` renders them in the clear.

Everything the source delivers to this machine against [its own
constraints](sources.md#source-constraints), modules included, closes the output as a warning in
the sentence `plan` stops on. The payload lists the same as `constraintViolations`, an array of
`{ source, kind, path, detail }` that is absent when there are none. The exit code stays `0`.

What the state store remembers about the subscription (its fetch status, the
commit it is at, when it last synced, and the resources it put on this machine)
belongs to `cfgd source list` and `cfgd status`. The one record `source show`
reads is which links sources have delivered, for the constraint warnings above;
it creates no store where there is none.

The payload follows the render. `source show -o json` carried a `state` object
and a `managedResources` array up to cfgd 0.10; both are gone, and each fact
they held is read elsewhere:

| Dropped from `source show -o json` | Read it from |
|---|---|
| `state.status`, `state.lastFetched`, `state.lastCommit`, `state.signed`, `state.version` | `cfgd source list -o json` (`status`, `lastFetched`, `lastCommit`, `signed`, `version`), or `cfgd status -o json`'s `sources[]` |
| `state.lockedRef`, `state.lockedCommit` | `cfgd source list -o json` (`lockedRef`, `lockedCommit`) |
| `managedResources[]` | `cfgd status -o json`'s `managedResources[]`, filtered by `owner` |

Each `managedResources[]` row carries an `owner` holding the token the human
`Owner` column prints for it (`module:nvim`, `profile:work`, `cfgd:env`), so a
consumer selects the rows one component owns:

```bash
cfgd source list -o json | jq '.[] | select(.name == "acme-corp") | {status, lastCommit, lockedRef, lockedCommit}'
cfgd status -o json | jq '.managedResources[] | select(.owner == "module:nvim")'
```

A `Policy` section shows what is actually enforced on the source, so an
operator can audit it without opening the manifest YAML: the manifest's
`policy.constraints` combined with this machine's own `subscription`
overrides:

```
Policy
  Require Signed Commits  true
  Scripts Allowed         false
  Secrets Read Allowed    false
  System Changes Allowed  false
  Allowed Target Paths    ~/.config/**, ~/.bashrc
```

`Require Signed Commits` is the OR of the manifest's `constraints.requireSignedCommits`
and this machine's `subscription.requireSignedCommits` (either side asking is enough).
`Scripts Allowed` is this machine's `subscription.allowScripts` OR the manifest not
constraining scripts at all (`constraints.noScripts: false`). The rest
(`Secrets Read Allowed`, `System Changes Allowed`, `Allowed Target Paths`) read straight
from the manifest's own constraints. The section (and its `policy` object under
`-o json`/`-o yaml`) is omitted when the manifest could not be loaded, since the
constraints it would combine with are unknown.

### `cfgd source remove <name>`

Remove a subscription. The source's cached clone (under
`<cache-dir>/sources/<name>`) is deleted as part of removal, so a later
re-subscription clones it again.

```sh
cfgd source remove acme-corp                     # ask: keep all, remove all, or choose by kind
cfgd source remove acme-corp --keep-all          # keep its files and settings as local, its packages installed
cfgd source remove acme-corp --remove-all        # delete its files; its packages go at the next apply
cfgd source remove acme-corp --yes --remove-all  # remove everything, no prompts
cfgd source remove acme-corp --ignore-not-found  # exit 0 if acme-corp isn't subscribed
```

`--ignore-not-found` exits `0` with a no-op message when no source by that name
is subscribed (without the flag, exit `6`). A source that `cfgd.yaml` no longer
names but cfgd still holds records of is cleaned up as if it were subscribed.

With neither flag, the command asks what to do with everything the source
delivered, or with each kind in turn (files and modules, packages, env vars and
aliases, other settings). `--yes` with neither flag keeps everything, as
`--keep-all` does. Where nobody can be asked, `-o json` included, it is
refused until one of the flags is given (`missing_argument`). A package you keep
stays installed, and cfgd goes on managing it only when something else in the
config declares it.

With `--remove-all`, the files the source deployed are deleted, or replaced by
the original each one displaced, and the next full `cfgd apply` uninstalls its
packages. Files and packages another layer still declares stay. `-o json` lists
each file `--remove-all` left in `keptFiles`, with its `path` and `reason`.

Removing the source's records also drops the content hash cfgd recorded for
each file it deployed. Any file whose bytes no longer match that hash is listed
by path as a warning, and the removal asks for confirmation first (`--yes`
skips it); such a file is left in place. Where nobody can be asked, the removal
is refused, and `-o json` lists those files in `files`. See [Source Removal](sources.md#source-removal).

Like every `source` verb that edits the composition (`add`, `replace`,
`override`, `priority`), a successful removal closes on the step that settles
it: ``→ Run `cfgd plan` to preview changes, then `cfgd apply` ``.

### `cfgd source update [name]`

Fetch latest from sources (all or specific). Exits non-zero
(`1`, `ExitCode::Error`) if any source fails to update, so CI can detect a
failed refresh from `$?` alone; the per-source failure is also printed.

A fetched commit that cannot be composed with the other subscribed sources, because
one of them then breaks its own [constraints](sources.md#source-constraints) or the
profile you subscribe to is gone, is not taken: the checkout and `sources.lock` stay on the commit accepted
before. `--allow-scripts` and `--no-allow-scripts` count for the update that sets them.

Turning a knob off is written whatever the source carries and whatever the fetch
comes to. An update that only turns knobs off (`--no-allow-scripts`,
`--no-require-signed-commits`) therefore succeeds (`0`) when the fetch fails,
when the signature is refused, or when the new commit is not taken, permission
changes that nobody is there to approve included. The reason is a warning, the
accepted commit is kept, and the source is counted as skipped.

When the source carries scripts that `--no-allow-scripts` bars, the update names
each one, because the next `cfgd apply` stops at that source:

```console
$ cfgd source update acme --no-allow-scripts
Update source:acme
✓ Scripts Allowed — yes → no
⚠ Scripts it may no longer run — a preBackup hook on backup 'db'

→ `cfgd apply` stops at this source: allow its scripts again with `cfgd source update acme --allow-scripts`, or drop it with `cfgd source remove acme`

✓ Updated 1 source
```

Under `-o json` the same names are in `barredScripts`, absent when nothing is
barred and `null` when they could not be listed, which the update also warns
about. Each entry of `sources` whose commit was not taken carries a `reason`. A
newly fetched commit that carries scripts is not taken by the update that bars
them. A source whose own manifest sets `constraints.noScripts: false` keeps
running its scripts, and the update says so.

The two subscriber-side trust knobs are settable here as `--flag`/`--no-flag`
pairs, each of which requires a named source:

| Flag | Description |
|---|---|
| `--require-signed-commits` | Start demanding a valid signature on this source's HEAD commit |
| `--no-require-signed-commits` | Stop demanding one. A source whose own manifest demands one is still verified |
| `--allow-scripts` | Start letting this source's lifecycle scripts run |
| `--no-allow-scripts` | Stop letting them run |

```sh
cfgd source update acme --require-signed-commits
cfgd source update acme --no-allow-scripts
```

An omitted flag leaves the stored value alone, so a plain `cfgd source update`
never resets a demand. The edit is written **after** the fetch, and it is written
when the fetch fails too: `--allow-scripts` or `--require-signed-commits` with a
failed fetch exits `1` with the new value saved. `--require-signed-commits`
records what every future fetch must satisfy, so it does not fail the update that
set it, while `--no-require-signed-commits` already counts for its own fetch. The
next `cfgd sync` is where an unsigned HEAD is refused, which is what a successful
update that changed the demand points at:

```console
$ cfgd source update acme --require-signed-commits
Update source:acme
✓ Require Signed Commits — no → yes

✓ Updated 1 source

→ Run `cfgd sync` to fetch under the new policy
```

An update that changed the composition instead (new content fetched, or
`--allow-scripts` / `--no-allow-scripts`) closes on the plan/apply hint the rest
of the family uses. The verdict carries a count because `update` can run over
every source at once; the single-subject verbs (`add`, `remove`, `replace`,
`override`, `priority`) close bare (`✓ Subscribed`, `✓ Removed`).

### `cfgd source override <source> <action> <path> [value]`

Override or reject a source's recommendation.

```sh
cfgd source override acme-corp reject packages.brew.formulae kubectx
cfgd source override acme-corp set env.EDITOR "nvim"
```

### `cfgd source priority <name> [value]`

Set or view source priority.

### `cfgd source replace <old> <new-url>`

Replace one source with another. The new URL accepts the same forms as
`cfgd source add`: any git URL, or the GitHub shorthand `owner/repo`.

```sh
cfgd source replace acme newco/dev-config                    # GitHub shorthand
cfgd source replace acme https://gitlab.example.com/newco/dev-config.git
```

The new URL is fetched and its manifest checked first. When that fails, the command exits 1
naming the URL. When the new source does not offer the profile the old subscription names, it
exits 6 (`not_found`) listing the profiles on offer. When the new source breaks its own
[constraints](sources.md#source-constraints), it exits 4 naming the first one. In each case the old subscription, its cached
checkout, its lock entry and its recorded state stay as they were, and so they do when the
config or the state store cannot be written: the swap is made whole or left undone.

On success the new source takes over the old one's name and place in `spec.sources`, and these
settings:

| Setting | After the replace |
|---|---|
| `subscription` | Carried whole. A subscription with no `profile` takes the one chosen for the new source, as `cfgd source add` chooses it. |
| `sync` | Carried, except `sync.pinVersion`, which names a ref of the old repository. |
| `origin.sshStrictHostKeyChecking` | Carried, and used for the fetch. |
| `origin.branch` | Dropped: it names a branch of the old repository. The new source follows `master`. |
| `origin.auth` | Dropped: it belongs to the old repository's host. Set it again in `cfgd.yaml` when the new one needs it. |

The old source's files become locally managed, its env vars and aliases are copied into your
profile, and its pending decisions are discarded. The copy reads the old source's cached checkout.
When it delivered env vars or aliases and that checkout is missing or unusable, the command exits 1
(`source_not_cached`) and changes nothing: run `cfgd sync` and replace it again. To discard what it
delivered, run `cfgd source remove <old> --remove-all`, then `cfgd source add <new-url> --name <old>`.

The old source's packages stay recorded under the source's name: one the new source declares
too stays managed, and the next full `cfgd apply` uninstalls each one nothing declares any more
(`cfgd plan` lists them). A deployed file that was a link into the old checkout, to a file the
new one does not hold, becomes a copy.

### `cfgd source create`

Create a new `cfgd-source.yaml` in the current directory.

### `cfgd source edit`

Open `cfgd-source.yaml` in `$EDITOR`.

## Secret Commands

### `cfgd secret`

Encrypt, decrypt, and edit SOPS-managed secret files in the config repository.

```sh
cfgd secret init                    # generate age key + .sops.yaml
cfgd secret encrypt <file>          # encrypt values in place
cfgd secret decrypt <file>          # decrypt to stdout
cfgd secret edit <file>             # decrypt, edit, re-encrypt
```

No command-specific flags; each subcommand takes the file to operate on. See
[Secrets](secrets.md) for the backend matrix (SOPS/age, 1Password, Bitwarden, Vault), key
management, and how encrypted values are referenced from a profile.

## Daemon Commands

### `cfgd daemon`

Run the reconcile loop in the foreground, or manage it as a system service.

```sh
cfgd daemon                # run in foreground (default when no subcommand given)
cfgd daemon run            # run in foreground (explicit)
cfgd daemon install        # install as a system service (systemd / launchd / Windows Service)
cfgd daemon status         # check running state, PID, and socket path
cfgd daemon uninstall      # stop the daemon and remove the service
```

No command-specific flags; the daemon's behaviour is configured by the `daemon` block in
`cfgd.yaml`. See [Daemon](daemon.md) for the timer set, drift policy, live config reload
(`SIGHUP`), and which fields require a restart.

#### `daemon install` and `daemon uninstall` output

Under `-o json`, `cfgd daemon install` reports what it installed. `path` is spelled with `/`
on every OS, and names a different file per platform:

| Platform | `path` |
|---|---|
| Linux | the systemd unit it wrote (`/home/you/.config/systemd/user/cfgd.service`) |
| macOS | the launchd plist (`/Users/you/Library/LaunchAgents/com.cfgd.daemon.plist`) |
| Windows | the log file the installed `LocalSystem` service writes (`C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log`) |

```json
{
  "managerLoads": true,
  "path": "/home/you/.config/systemd/user/cfgd.service",
  "platform": "linux",
  "runningPrevious": false,
  "service": "cfgd.service",
  "startRefused": false,
  "started": true
}
```

`started` is `true` when the service is running the definition this install wrote, and
`false` when it is not running, or when it still runs the definition it had before the
install. `runningPrevious` is `true` exactly in that last case, which every platform can
reach:

- Windows: the install could not stop the running service (Windows refused the stop, it
  did not stop in time, sc.exe gave no answer, or its state could not be read), the start
  then failed, and `sc.exe queryex cfgd` answered `STOP_PENDING`, or `RUNNING` under the
  process id the service ran under both before and after the install rewrote its command
  line. Under any other process id the service runs the new definition and `started` is
  `true`; when no such process id is known (the reads before and after the rewrite named
  different ones, or one named none or could not be read) or the one after the start could
  not be read, `started` and `runningPrevious` are both `false`, and the report names `Restart-Service cfgd`
  (from an elevated PowerShell), or, after a stop Windows refused, no stop and the line saying the
  new command line is in effect from the next start at the latest.
  Both are `false` too when the install found the service stopped and could not read its
  state again after rewriting the command line (so it issued no stop), and `sc.exe start` then
  answered 1056 or 1061 before the service read `RUNNING`: a process started on the previous
  command line before the rewrite cannot be told apart, and the report names `Restart-Service cfgd`
  (from an elevated PowerShell). A `sc.exe start` that succeeds there is cfgd's own start, and `started`
  is `true`.
- macOS: the bootout did not unload the loaded job, the bootstrap then failed, and
  `launchctl print` still answers that the job is loaded.
- Linux: the reinstall's `daemon-reload` or `enable` failed before the restart, or the
  restart failed while the manager still answers `ActiveState=active`.

`startRefused` is `true` when the service manager refused the start outright, so the same
cause keeps the service from starting at the next boot or login, and the report names no
command that meets the same refusal:

- Windows: `sc.exe start` failed with an error other than 1056 and 1061 (such as 1058 for a
  disabled service or 1069 for an account that cannot log on). After a stop the install
  could not finish, this is the second start, run once `sc.exe queryex cfgd` answered
  `STOPPED`. The report leaves out the line saying the service starts on boot.
- macOS: `launchctl bootstrap` failed, `launchctl print` then answered that the job is not
  loaded, and `launchctl print-disabled` lists `"com.cfgd.daemon" => disabled` (`=> true`
  before macOS 13). The report
  prints no `launchctl bootstrap` command and names `launchctl enable` and then
  `cfgd daemon install`.
- Linux: never; a masked unit, systemd's one permanent refusal, fails the install before
  anything is written.

`managerLoads` is `false` only on Linux, when no directory on the systemd user manager's
unit search path qualified and the unit was written where the manager does not load it;
`started` is then `false` too, and nothing will start the service until it is moved. It is
`true` on macOS, on Windows and at `--scope system`. On Windows the payload also carries
`windowsEventLog`.

`cfgd daemon uninstall` reports `platform`, `service`, `removed` and `stopped`. `removed` is `true`
when the teardown removed a unit or plist, an earlier or second copy of the unit, a
dangling enablement link, or stopped by name a running service whose unit or plist cfgd
had written and someone deleted by hand while the manager still had it loaded; it is
`false` when none of these was there. A service the manager runs from a unit file cfgd
did not write (the unit the deb and rpm packages install) is never stopped and never
counted.

`stopped` is `true` when the teardown stopped the service: through the unit, plist or
Windows service it removed (a service that was not running counts), or by name after its
unit or plist was deleted by hand. It is `false` when that stop failed, Windows refused it,
or the Windows service had not stopped after 20 seconds, and when there was no service to
stop (nothing found, or a unit the manager never loaded). A Windows service whose stop did
not happen is only marked for deletion: `removed` is `true` and it keeps running until it
stops. A Windows service that was already marked for deletion before the teardown is also
reported `removed: true`, with `stopped` saying whether this teardown's stop finished.

```json
{
  "platform": "windows",
  "removed": true,
  "service": "cfgd",
  "stopped": false
}
```

## Decision Commands

### `cfgd decide [action] [resource]`

Accept or reject pending source decisions.

```sh
cfgd decide                                # list pending decisions
cfgd decide accept packages.brew.k9s       # accept one item
cfgd decide reject packages.brew.stern     # reject one item
cfgd decide accept --source acme-corp      # accept all from source
cfgd decide accept --all                   # accept everything
```

Bare `cfgd decide` lists the decisions still awaiting you. Only rows whose source is
still in `spec.sources` are listed: a decision outliving its subscription can no longer
withhold anything, so there is nothing left to accept or reject. `cfgd status` reports
the same filtered set.

A listed row whose entry a higher-priority layer already owns is annotated
`(outranked by <owner>)` — accepting it records your answer, and the apply that
follows writes nothing. See
[Items a Higher Layer Already Wins](sources.md#items-a-higher-layer-already-wins).

Answering an item **records only that item**: an item `cfgd plan` classified but nothing
has recorded yet is minted and resolved in the same step, and no source hash is stamped,
so the daemon's notification for the source's *other* new items is preserved. If the
classification needed to see unrecorded items cannot be built (an unreadable config or
composition), a resolving `cfgd decide` refuses with the reason instead of reporting the
decision as not found; already-recorded rows still resolve, and the bare listing shows
them with a warning that the unrecorded ones could not be read. The refusal only applies
where unrecorded items could exist: with no config file, or a config with no
`spec.sources`, decide answers from the store alone and never runs the classification.

## Backup Commands

### `cfgd backup`

Run, inspect, restore, roll back, or garbage-collect the declarative backups a profile declares in
`spec.backups[]`.

```sh
cfgd backup run                                       # run every backup declared in the active profile
cfgd backup run notes-db                              # run only the named backup
cfgd backup list                                      # inventory + snapshot count + last-run status + next scheduled run; alias: ls
cfgd backup list notes-db                             # only that unit's row
cfgd backup list notes-db --snapshots                 # its snapshots: name, created, size
cfgd backup restore notes-db                          # newest snapshot, back over the source
cfgd backup restore notes-db --at 20260730T120000Z    # pick an older one
cfgd backup restore notes-db --to /tmp/notes.db --yes # somewhere else, no prompt
cfgd backup rollback                                  # what has a pre-restore copy beside it
cfgd backup rollback notes-db --yes                   # put that copy back over the source
cfgd backup gc                                        # remove the snapshots a destination change orphaned
cfgd backup gc notes-db                               # only that unit's orphans
cfgd --output json backup list
```

An unknown name given to `cfgd backup run`, `backup list`, `backup restore`, `backup rollback`, or
`backup gc` is exit code `6`
(see [Exit Codes](#exit-codes)) and lists every valid name; an unknown `--at` snapshot is exit `6`
too and lists every available snapshot. A run that recorded a failure (a bad copy, or
`postBackup` erroring after a good one) also exits nonzero. A unit whose source holds what its
newest snapshot holds takes no new one, says so and exits `0`; see
[Unchanged sources](backups.md#unchanged-sources).

`backup restore` overlays the snapshot onto the target (names only in the target are left alone;
a target entry whose kind differs from the snapshot's (a symlink, or a directory where the
snapshot holds a file) is removed and replaced, never written through), leaves a safety copy of the current contents beside the source first (the same `<path>.cfgd-backup` sidecar cfgd leaves beside any file it displaces; not a snapshot of the unit), and requires confirmation
unless `--yes` (`CFGD_YES`) is given. `--to <path>` redirects the restore; a path outside the
backup's source also skips the safety copy, while a path at or inside the source still takes
one. The unit's `preBackup` / `postBackup` hooks wrap the whole restore exactly once and see
`CFGD_OPERATION=restore`. Where cfgd cannot prompt (piped stdin, CI, or `-o json`) a restore
without `--yes` is an error rather than a silent no-op. See [Restoring](backups.md#restoring).

`backup rollback <name>` puts the safety copy back over the source, undoing a restore of the
wrong snapshot. It runs through the same envelope: the unit's lock, the one `preBackup` /
`postBackup` hook list (seeing `CFGD_OPERATION=rollback`), and the same confirmation and `--yes`
rule, including the safety copy: the contents it displaces are copied aside as their own sidecar
first — symlinks inside a directory source included — so a rollback is itself reversible and a
second one returns the source to where it started. A failed safety copy refuses the rollback
before anything is written. The primary `<source>.cfgd-backup` sidecar (the first displacement,
never pruned) plus at most one stamped copy (the newest displacement) both survive; a new
displacement prunes only the older stamped sidecars cfgd itself wrote for that path, and nothing
else in the directory. With no name it lists what it could put back and changes nothing; a unit
with no copy beside its source is exit `6`, pointed at `cfgd backup list <name>` for its snapshots
rather than at the restore that would create one. See
[Rolling back a restore](backups.md#rolling-back-a-restore).

`backup gc [name]` removes the snapshots a `destination:` change stranded: for each `backup_runs`
record naming a path outside the unit's current destination, the recorded path, then the record.
Only a path the state store recorded is ever removed (nothing enumerates a destination directory),
so a file you left in an old destination by hand is untouched, and a `namePattern` change orphans
nothing (retention counts records, not filenames). It exits `0` when everything it set out to
collect was collected, including a run with nothing to collect, and `1` when a payload could not be
removed; that record keeps its row so the next run retries it. A unit whose recorded history could
not be read exits `1` as well, naming the unit in its own failed row and under `unreadable` in
`-o json`, because nothing can say what that unit still holds. A record whose payload was already
gone is a skip: the row is dropped and nothing on the machine changed. An orphaned record is not a
restorable snapshot: `backup list --snapshots`, `backup restore` and `backup rollback` all pass
over it. See [Garbage collection](backups.md#garbage-collection).

A unit that is already running elsewhere (the daemon's timer, another `cfgd apply`) is refused
rather than interleaved: `backup run` reports the holding process as a skip and exits `1`, while the
other units it was asked to run still run. See
[One run at a time](backups.md#run-semantics).

Structured output (`-o json`) payload for `backup run`: an array of
`{ name, status, clean, destinationPath?, error?, orphaned? }`, where `status` is `success`,
`unchanged` (the newest snapshot already holds the source, or ahead of an apply the source holds
what cfgd last wrote there), `failed`, or `skipped` (the unit was
already running). `cfgd apply` lists its units under `backups` in the same shape and adds
`sourceMissing`, for a source that does not exist yet. `clean` is `true` for `unchanged` and
`sourceMissing` unless a hook failed, and neither carries a `destinationPath`. `orphaned` counts
the recorded snapshots this run found outside the destination now in force and re-classified for
[`cfgd backup gc`](backups.md#garbage-collection) to collect; it is absent on a run that stranded
nothing, which is every run until a `destination` moves. A refused unit does not add a second
document to stdout: the payload is always one JSON value and the nonzero exit code carries the
failure. For
`backup list`: an array of
`{ name, source, schedule?, scheduleOwner, effectiveSchedule?, retention, effectiveRetention?, snapshots?, orphaned?, lastRunStatus?, lastRunAt?, lastRunClean?, nextRunAt?, constraintViolations? }`,
where `scheduleOwner` is `cluster` or `local` (the layer the profile declared, whatever the
cluster went on to project) and is present on every unit. The `Schedule Owner` column reads a
third word, `projected`, for a `cluster` unit whose cadence a policy replaced.
`effectiveSchedule` and `effectiveRetention` carry the value
a cluster [`BackupPolicy`](backup-policy.md) projected, and each appears only when it DIFFERS
from the declared one: the key's presence is the claim that the cluster changed this, so an answer
restating what the profile already declared adds neither.
For `backup list <name> --snapshots`: an array of
`{ name, created, sizeBytes, constraintViolations? }`, newest first,
where `name` is the snapshot's path relative to the backup's `destination`. A restore's safety
copy is a sidecar beside the source, so it appears in neither list and is never the unit's
`lastRunAt`. For `backup restore`:
a single `{ name, snapshot, restoredTo, restored, clean, sizeBytes, safetyCopy?, safetyCopyReused?, error? }`;
when the operator declines at the confirmation prompt,
`{ name, snapshot, restoredTo, restored: false, declined: true }`. The declined payload omits
`clean` deliberately: a decline exits `0`, and reporting `clean: false` beside a zero exit would
contradict whichever of the two a consumer trusted.
For `backup rollback <name>`: a single
`{ name, copy, restoredTo, restored, clean, sizeBytes, safetyCopy?, safetyCopyReused?, error? }`,
and on a decline
`{ name, copy, restoredTo, restored: false, declined: true }` — the same split, for the same
reason. For `backup rollback` with no name: an array of
`{ name, copy, created, sizeBytes, constraintViolations? }`, one per unit that has a copy beside its source, where `created` is the copy's modification time
(a sidecar carries no record of its own).
In these three listings `constraintViolations` is an array of `{ source, kind, path, detail }`
naming what the subscribed sources deliver against [their own
constraints](sources.md#source-constraints), a barred `preBackup` hook or a module carrying a script for example. Any of them stops
`backup run`, `backup restore`, `backup rollback <name>` and `backup gc` with exit `4`, so every row carries the whole
list; it is absent when there are none. A listing with no rows is `[]`, or, where there are
violations, one entry that holds them and no other key:
`[{ "constraintViolations": [...] }]`. The human listing prints each as a warning.
For `backup gc`: a single `{ collected, skipped, failed, unreadable? }`, the first three each an
array of `{ name, path, sizeBytes, error? }`, where `name` is the unit, `path` the record's own
`destinationPath`, and `error` is present only on a `failed` entry. `unreadable` is an array of the
unit names whose recorded history could not be read; it is absent when every declared unit
answered. `snapshots` and `orphaned` are
counts the state store answered: absent means it could not be read, which is not a count of zero,
and the `Orphaned` column is dropped from the human table when no unit has any.
`nextRunAt` is the ISO 8601 UTC time the daemon's timer will next fire the unit, computed from the
same `schedule` + last `finished_at` seeding the daemon uses; it is omitted for a schedule-less
unit (the `Next Run` column renders `-`). See [Declarative Backups](backups.md#cli).

`backup run` always runs the units it names, schedule or not. A backup that declares a `schedule`
additionally runs on the [daemon's timer](backups.md#daemon-scheduling), and a schedule-less one
runs at the start of `cfgd apply`, before the first phase.

## Compliance Commands

### `cfgd compliance`

Collect a compliance snapshot of the machine (every managed file, package, and system setting
scored against the effective desired state) and inspect the stored history.

```sh
cfgd compliance                          # collect and store a snapshot, print the summary
cfgd compliance export                   # write the newest snapshot out
cfgd compliance history                  # list stored snapshots, newest first
cfgd compliance history --since 30d      # only snapshots newer than a duration
cfgd compliance diff <base-id> <target-id>   # what changed between two recorded snapshots
```

| Flag | Meaning |
|---|---|
| `--since <duration>` | (on `history`) only snapshots newer than `30d` / `12h` / `90m` |

`cfgd compliance` run by hand always stores its snapshot. The daemon stores one only when the
machine's content hash changed, so **history records changes, not ticks**; see
[spec.compliance](spec/config.md#speccompliance) before treating row arrival as a liveness signal.
Snapshot IDs for `diff` come from `history`.

`cfgd compliance diff` compares two records out of that history and reads nothing off the
machine — despite sitting one word away from [`cfgd diff`](#cfgd-diff), which is the live
comparison. Its report is headed `Compliance Snapshot Diff` and names both operands (`Base
Snapshot`, `Target Snapshot`) for the same reason.

## Image Commands

### `cfgd image pack <DIR> <ARTIFACT>`

Pack a directory into a standard OCI image and push it to a registry. The result is
mountable as a Kubernetes `volume.image` (KEP-4639) via containerd. No Dockerfile or
Docker daemon required.

```sh
cfgd image pack ./out registry.example.com/myapp:v1.4.0
cfgd image pack ./out registry.example.com/myapp:v1.4.0 --sign --attest
cfgd image pack ./out registry.example.com/myapp:v1.4.0 --platform linux/arm64
cfgd image pack ./out registry.example.com/myapp:v1.4.0 -o json
```

| Flag | Description |
|---|---|
| `--platform <os/arch[/variant]>` | Target platform (default: host, e.g. `linux/amd64`); a variant (`linux/arm/v7`) is written to the image config and selects that variant of a `--base` index |
| `--entrypoint <arg>` | Image entrypoint, repeatable |
| `--cmd <arg>` | Default command arguments, repeatable |
| `--env KEY=VALUE` | Runtime environment variable, repeatable |
| `--working-dir <path>` | Working directory for the entrypoint |
| `--user <user>` | User/UID for the entrypoint |
| `--label k=v` | Image config label (`→ config.Labels`), repeatable |
| `--annotation k=v` | Manifest annotation, repeatable |
| `--sign` | Sign with cosign (keyless by default) |
| `--key <path>` | Signing key path |
| `--attest` | Attach SLSA provenance attestation |
| `--base <ref>` | Base image to layer the packed directory on top of (e.g. `ghcr.io/org/app:v1`) |
| `--lock [<file>]` | Record the resolved digest in an image lockfile for `kubectl cfgd deploy` (default file: `cfgd-images.lock`) |

Structured output (`-o json`) payload: `{ artifact, digest, platform, signed, attested }`.

See [image-pack.md](image-pack.md) for the full reference, worked example, and Pod spec.

## Other Commands

### `cfgd config show`

Show the current cfgd.yaml configuration as the file declares it: `spec.profile` and every
`spec.hostProfiles` entry, with nothing read from this machine or its state store. Alias:
`cfgd config ls`.

| Flag | Description |
|---|---|
| `--resolved` | Also show the profile this machine selects and why: the `--profile` flag or `CFGD_PROFILE`, a recorded host binding, or a `hostProfiles` entry matching the short hostname. Reads the state store without creating it |

```text
$ cfgd config show
Configuration
  File     ~/.config/cfgd/cfgd.yaml
  Profile  base

Host Profiles
  build-01  ci
  laptop    work

$ cfgd config show --resolved
Configuration
  File              ~/.config/cfgd/cfgd.yaml
  Profile           base
  Selected Profile  work (hostProfiles: laptop, matched by hostname)

Host Profiles
  build-01  ci
  laptop    work
```

The `Selected Profile` row is left out when the machine runs `spec.profile` or selects no profile.

Under `-o json`, `--resolved` adds two keys beside the document, as `cfgd doctor` spells them:
`selectedProfile`, and `profileReason` with the token `cfgd doctor` and `cfgd status` carry
(`flag`, `env`, `hostProfiles:<entry>`, `hostProfiles:<entry> (unbound)` or `spec.profile`).
Both are left out when no profile is selected. Without `--resolved` the payload is the document
alone.

### `cfgd config edit`

Open cfgd.yaml in `$EDITOR`.

### `cfgd config get <key>`

Get a config value by dotted key path. Outputs raw value to stdout (suitable for scripting).
A `cfgd.toml` is read as TOML, so every example below answers the same on either
format, and `config set` / `config unset` write it back as TOML in the order it
declares its keys.

A key is relative to `spec`, and `get`, `set` and `unset` all accept the
`spec.` prefix that `cfgd explain` prints, so `spec.theme.name` and
`theme.name` name one field.

A key the document does not declare answers with the value this build uses for
it, on the human and `-o json` channels alike. That includes a field inside a
section the document leaves out and an optional field the build fills in: on a
document that never names `migrationPolicy`, `daemon` or `output`,
`config get migrationPolicy` prints `Prompt`,
`config get daemon.reconcile.interval` prints `5m` and
`config get output.usageHints` prints `false`. A key the build holds no value
for is refused as a missing key, exit `6`, and the refusal names the key as you
wrote it, with the first part of it the document does not declare
(`key 'deamon.reconcile.interval' not found ('deamon' is not declared)`). That
covers an optional key whose absence means nothing is set (`profile`,
`daemon.notify.webhookUrl`, a theme override) and every key under a block the
build reads only when it is declared, such as `secrets.sops.ageKey` on a
document with no `secrets.sops`.

```sh
cfgd config get profile                      # → work
cfgd config get spec.theme.name              # → dracula (the prefixed spelling)
cfgd config get theme.name                   # → dracula
cfgd config get theme                        # prints the theme block (name + overrides)
cfgd config get daemon.reconcile.interval    # → 5m
cfgd config get fileStrategy                 # → Symlink
cfgd config get aliases.add                  # → profile update --file
cfgd config get daemon                       # prints full daemon YAML block
```

### `cfgd config set <key> <value>`

Set a config value by dotted key path. Creates intermediate sections as needed.
A section the write creates declares every field this build reads, each at its
default where the command named no value, so the next command's migration check
has nothing to ask about it.

```sh
cfgd config set profile personal
cfgd config set theme dracula
cfgd config set theme.name minimal
cfgd config set daemon.reconcile.interval 10m
cfgd config set daemon.enabled true
cfgd config set fileStrategy Copy
cfgd config set aliases.deploy "apply --yes"
```

### `cfgd config unset <key>`

Remove a config value (resets to default). Alias: `cfgd config rm`. A field
with a default is written back at that default and reported as
`Reset <key> to <default>`; `-o json` carries `"removed": false` and the `value`
written. A field with no default (an optional key, an alias) leaves the file and
is reported as `Unset <key>`, with `"removed": true`.
A key the document does not hold is refused as a missing key, exit `6`, with
the first part of it the document does not declare named as `config get` names
it (`key 'ghost.path' not found ('ghost' is not declared)`).

```sh
cfgd config unset theme                          # remove entire theme section
cfgd config unset daemon.reconcile.autoApply    # reset single field
cfgd config unset aliases.deploy                 # remove an alias
```

### `cfgd config migrate`

Bring `cfgd.yaml` up to the schema this build reads. A document is behind the
schema when this build carries a field the document never names: the field has a
default, so cfgd reads it either way, but nothing in the file says what the value
is or that the knob exists.

```sh
cfgd config migrate           # report what the document does not declare
cfgd config migrate --write   # materialize those fields with their defaults
```

The report writes nothing. `--write` materializes each reported key with the
value the typed config already carries, through the same write path every
other write of the document takes (`cfgd config set` among them): the leading
comment block and the schema modeline are re-prepended, and the result is
validated before it replaces the file.

The same check runs at load time under `spec.migrationPolicy` (`--migration-policy`
/ `CFGD_MIGRATION_POLICY` override it for one invocation). Under the default
`Prompt` an interactive run is asked once per config file and `apiVersion`, and
the answer is remembered — yes or no; a release that adds another field asks
again, because the question changed. Ctrl-C at the question stops the command
with exit 1 and records no answer, so the next run asks again. A run with no terminal reports instead and
records no answer, and the daemon does the same: it never rewrites a tracked file.
A preview (`cfgd plan`, `cfgd apply --dry-run`, `cfgd profile migrate --dry-run`
and `cfgd init --dry-run`) adds no field to the document either, answering
`Prompt` and `Update` the way `Warn` does. So does `cfgd apply --plan`: the saved
plan was recorded by a preview (`cfgd plan` or `cfgd apply --dry-run`), and a
preview never migrates, so an alignment written ahead of the replay would make it
refuse its own plan as stale. The next
plain `cfgd apply` writes the fields. `cfgd doctor` reports the fields under
every policy but `Ignore` (`Prompt`, `Warn` and `Update`) and writes nothing: it asks nothing, records no answer and leaves
the document as it is. Every write the check makes prints the fields it added.

With no home directory, the answer is read from an existing store without
opening it for writing, and recorded once the command has run, whether it
succeeded or failed for another reason. A command refused for want of the home
records nothing, so it asks again next time.

Four invocations are withheld from that load-time check, because the migration
question is their own subject: this verb, `cfgd config edit`, and
`cfgd config set` / `cfgd config unset` on `migrationPolicy`. A check that ran
first would write the file this report is about, open the editor on bytes it had
just rewritten, or act on the value the caller is replacing.

`cfgd init` runs the check later in the same invocation, against the config it
wrote: at load time that file does not exist yet, and its path need not be the
one `--config` names. The check runs once the file is on disk and before the
`--apply` step reads it, so a config `init` scaffolds asks nothing of the next
command. A config that `init --from` has just cloned is shared with the other
machines that use the repository, so `init` reports the fields it lacks, under
`Prompt` and `Update` too, and leaves the clone as it was committed.

Structured output carries `path`, `pendingKeys` and `written`.

A document written under an `apiVersion` this build does not read is a different
refusal, reported where it happens: the load names the version it found and the
ones this build accepts.

### `cfgd workflow generate`

Generate GitHub Actions workflows for config repo releases.

```sh
cfgd workflow generate --force   # overwrite existing (the global --yes / CFGD_YES=1 also overwrites)
```

Without either, an existing workflow file is a question. Without a terminal, or under `-o json`, the command
exits `1` and leaves the file as it was.

Profiles whose YAML fails to parse are skipped with a warning naming the file and the parse error; the remaining valid profiles still generate.

Tags are immutable. A changed module is tagged `<name>/v<version>` from its [`metadata.version`](spec/module.md#metadataversion) (read through `cfgd module show`, never guessed) and the job fails if the module declares no version or if that tag already exists (bump `metadata.version`). A changed profile is tagged `profile/<name>/<UTC timestamp>` in `%Y%m%dT%H%M%SZ` form, so a second release on the same day gets its own tag. Nothing is force-pushed. The job installs the same cfgd version that generated the workflow, pinned in the job's `CFGD_VERSION` environment variable; re-run `cfgd workflow generate --force` after upgrading cfgd to move the pin.

Change detection compares a push against the commit the branch was at before it, so every commit the push delivered counts: a module changed in an earlier commit of a multi-commit push is tagged too. When that commit is unknown (the branch's first push, or a force push that removed it), every module and profile counts as changed. A module already tagged at its current version then fails its tag job with a message naming the tag. One failed tag job does not stop the others.

A push starts the workflow when it touches one of these paths:

- `modules/<name>` and everything under it, for each module
- `profiles/<name>.yaml`, `profiles/<name>.yml`, and `profiles/<name>` with everything under it, for each profile
- the target of each symlink described below

The list is written when the file is generated. Run `cfgd workflow generate --force` after adding a module, a profile or a link by hand, and after pointing a link somewhere else.

Symlinks are followed when their target is inside the repository. That covers a linked module directory, a linked profile bundle or flat file, and any link inside a module or bundle. A change under the target counts as a change to every module and profile that links to it, and so does pointing the link somewhere else (regenerate the file as well, so that it names the new target):

```text
modules/editor -> ../shared/editor     # editing shared/editor/module.yaml tags editor
```

A link to a parent directory flags its module on every change below that directory. A link to the repository root flags it on every push.

A module's or profile's own link (`modules/editor` above) is always followed. A link inside one is followed when git tracks it, and reported when git neither tracks nor ignores it, so run `git add` on a new link and its target and then regenerate. Nothing under an ignored directory (`target/`, `node_modules/`) is read. In a directory that is not a git repository yet, every link is followed.

Generation still succeeds when a change to a link's target cannot be seen. It prints a warning for each one, and `-o json` lists them under `untrackedLinks`:

```json
{
  "untrackedLinks": [
    {
      "path": "modules/editor/files/theme",
      "kind": "link",
      "reason": "target_missing",
      "message": "the target does not exist"
    }
  ]
}
```

`message` is for reading and can change; compare against `reason`. `kind` says what `path` names: a `link`, a `directory`, or the `repository` (whose path is `.`).

| `untrackedLinks[].reason` | `kind` | Meaning |
|---|---|---|
| `target_missing` | `link` | the target does not exist |
| `link_cycle` | `link` | the link leads back to itself |
| `permission_denied` | `link` | the target may not be read |
| `target_unresolved` | `link` | the target cannot be resolved for another reason |
| `outside_repository` | `link` | the target is outside the repository |
| `inside_submodule` | `link` | the target is inside a git submodule (a link to the submodule itself is followed) |
| `target_not_tracked` | `link` | git does not track the target |
| `link_not_tracked` | `link` | git does not track the link yet |
| `link_is_plain_file` | `link` | git records a link and this checkout holds a plain file, as it does with `core.symlinks=false` |
| `unspellable_target` | `link` | the target's name holds a control character, bytes that are not UTF-8, or `${{`, which a workflow file cannot spell |
| `unreadable_directory` | `directory` | the directory cannot be read, so its links are unknown |
| `nested_repository` | `directory` | the directory is a git repository of its own that this one does not track, so its links are unknown |
| `git_refused` | `repository` | git would not read the repository (another user owns it and `safe.directory` does not list it, for example), so only a module's or profile's own link is followed |

The list is empty when there is nothing to report. It is also empty when an existing workflow is kept (`skipped: true` with modules or profiles listed), because links are read only when the file is written.

A file moved from one module to another counts as a change to both.

Names containing regex metacharacters (e.g. `web.app`) are matched literally, and matching is exact: a change to a sibling profile whose name extends another (`profiles/work.app.yaml`) does not flag `work`. Generation fails if two names would produce the same job-output key: `-` and `.` both become `_`, and letter case is ignored, so `web.app` collides with `web-app` and `Web` with `web`. Rename one so they stay distinct.

### `cfgd checkin`

Check in with the device gateway: report this machine's identity and desired-config hash, and
report any drifted **system settings** it finds.

```sh
cfgd checkin --server-url https://cfgd.acme.com --api-key <key>
```

The drift half of a check-in covers system settings only — the answers of the system
configurators the profile declares (`sysctl`, `kernelModules`, `macosDefaults`,
`windowsRegistry`, ...), which is why the report is headed `System Settings`. Managed files,
packages, env vars and aliases are checked locally by [`cfgd diff`](#cfgd-diff) and reach the
gateway through the compliance summary a check-in carries when
[`spec.compliance`](spec/config.md#speccompliance) is enabled: the snapshot's counts, and the first 200
checks that did not pass, each with the name `cfgd compliance -o json` carries (for a file, its
absolute path) and the detail [`cfgd compliance`](#cfgd-compliance) shows (violations first, then
warnings), a source's security-constraint violations included. They are written to the machine's `MachineConfig.status.compliance`
and in the gateway's device listing; no DriftAlert carries them. A device the
fleet dashboard shows as healthy is a device whose system settings matched. It is not proven
in sync.

| Flag | Description |
|---|---|
| `--server-url <url>` | Device gateway URL |
| `--api-key <key>` | Device API key (issued at enrollment) |
| `--device-id <id>` | Device identifier to report as (default: derived from the enrollment credential) |

The payload also carries what only this machine can answer: `packageVersions`, the installed
version of each package the resolved profile declares (keyed `<manager>/<package>`, from the
managers available here, with no full listing; a package a manifest such as a `Cargo.toml` or a
Brewfile names counts as declared), and `backupScheduleOwners`, each declared backup
unit's [`scheduleOwner`](backups.md#scheduleowner). Both reach the machine's `MachineConfig.status`
in the cluster, each applied whole under its own field manager: a key this machine stopped
reporting is retired there, and a machine holding none of what it declares sends the empty map
that clears it. A machine that could not list one of the managers holding its declared
packages withholds the whole map rather than sending a partial one the cluster would read as a
retirement, and a map left out produces no write at all, so the versions the cluster holds
survive it. A package manifest that cannot be read leaves both `packageVersions` and the
compliance summary out of the check-in, with a warning, and the check-in still goes out.

The daemon's own periodic check-in is composed the same way, from the profile its tick resolved,
with the same hash: it carries the same two facts, and the snapshot the daemon's most recent
compliance tick collected (none until the first compliance tick after the daemon starts). It
authenticates as the device [`cfgd enroll`](#cfgd-enroll) registered, and a tick that skips
reconciling because a source violates a security constraint still checks in and reports the
violation. When the violation is in a module the source delivers, that check-in describes the
machine without the module and sends no `packageVersions`, so the cluster keeps the versions it
holds.

The gateway answers with the backup cadences a cluster [`BackupPolicy`](backup-policy.md) owns for
this machine. They are recorded locally and decide when a cluster-owned unit is next due; a unit
pinned `scheduleOwner: Local` ignores them, and nothing rewrites the profile on disk.
[`cfgd backup list`](#cfgd-backup) shows the projected value. An answer that omits the cadences
entirely is a gateway that could not read the cluster, and the machine keeps the set it already
recorded rather than retiring it.

### `cfgd enroll`

Enroll with a device gateway using token or key-based verification.

```sh
cfgd enroll --server-url https://cfgd.acme.com --token <bootstrap-token>
cfgd enroll --server-url https://cfgd.acme.com --ssh-key ~/.ssh/id_ed25519
cfgd enroll --server-url https://cfgd.acme.com --gpg-key ABCD1234
```

| Flag | Description |
|---|---|
| `--server-url <url>` | Device gateway URL |
| `--token <token>` | Bootstrap token for token-based enrollment |
| `--ssh-key <path>` | SSH key for key-based enrollment |
| `--gpg-key <id>` | GPG key ID for key-based enrollment |
| `--username <name>` | Username to enroll as (default: current system user) |

#### Enrollment Methods

The server's enrollment method is configured by the administrator. cfgd auto-detects which method the server requires.

| Method | How it works | Best for |
|---|---|---|
| **Token** | Admin generates a short-lived bootstrap token, gives it to the user. User exchanges it for a permanent device credential. | Quick onboarding, automated provisioning |
| **SSH key** | Admin pre-registers the user's SSH public key. User proves possession via challenge-response signing. | Teams already using SSH keys for git access |
| **GPG key** | Admin pre-registers the user's GPG public key. User proves possession via challenge-response signing. | Teams with existing GPG infrastructure |

**Challenge-response flow (SSH/GPG):**

1. cfgd contacts the server and requests a challenge nonce
2. The server generates a random nonce with a 5-minute TTL
3. cfgd signs the nonce with your local key
4. cfgd sends the signature back to the server
5. The server verifies the signature against pre-registered public keys
6. On success, the server returns a permanent device API key

**Key auto-detection:** If neither `--ssh-key` nor `--gpg-key` is specified, cfgd checks the SSH agent first, then falls back to `~/.ssh/id_ed25519`, `~/.ssh/id_rsa`, and `~/.ssh/id_ecdsa` in order. The first available key is used.

### `cfgd alias`

Manage user-level CLI aliases stored in `cfgd.yaml` under `spec.aliases`: shorthands for cfgd
invocations you type often.

```sh
cfgd alias set pu "profile update --file"   # add or update; alias: add
cfgd alias show pu                          # print the command a single alias expands to
cfgd alias list                             # alias: ls
cfgd alias delete pu                        # alias: rm
```

No command-specific flags. `set` takes `<NAME> <COMMAND>`, where `COMMAND` is the argument string
the alias expands to. Aliases live in the config file, so they travel with the config repository.

An alias expands from the same config document every other command reads, wherever its location
is spelled: `--config` (before or after the alias), `CFGD_CONFIG`, `--config-dir`,
`CFGD_CONFIG_DIR` or `--scope system`. An alias declared only in another document runs under
that document's location:

```sh
CFGD_CONFIG=~/work/cfgd.yaml cfgd pu ~/.gitconfig   # expands `pu` from ~/work/cfgd.yaml
cfgd --config-dir ~/work pu ~/.gitconfig            # the same document, spelled as a directory
```

An alias name is one word with no `.`; `set`, `show` and `delete` refuse any other name as
`invalid_value`. `show` and `delete` refuse a name with no alias as a missing alias, exit `6`.
Every refusal names the alias as you typed it, in the message and as the `-o json` `name`:

```sh
cfgd alias show nope      # → ✗ alias 'nope' not found (exit 6)
```

### `cfgd host`

Manage `spec.hostProfiles` in `cfgd.yaml` (which profile each machine runs) and this machine's
binding to one of its entries. See [Host profiles](configuration.md#host-profiles).

```sh
cfgd host set work-laptop work   # add or update; alias: add
cfgd host list                   # alias: ls
cfgd host show                   # the entry this machine runs
cfgd host show --resolved        # plus the profile this run selects, and why
cfgd host bind home-desktop      # run that entry here, whatever the hostname
cfgd host unbind                 # run spec.profile here
cfgd host delete work-laptop     # alias: rm
```

`set` takes `<NAME> <PROFILE>`. The name follows the entry rule (letters, digits and `-`;
anything else is `invalid_value`), and the profile must exist in this config's `profiles/`
directory, as `cfgd profile switch` requires (`not_found`, exit `6`, naming the profiles there
are). `set` and `delete` write the file through `cfgd config set` / `cfgd config unset`, so
their output and `-o json` payload are those commands'. `delete` and `bind` refuse a name with no
entry as `not_found`, exit `6`; `bind` names the entries there are. Every verb taking a name matches it
against the entries ignoring letter case, as the hostname match does, so `cfgd host set LAPTOP work`
updates an existing `laptop` entry.

`list` names every entry and its profile. Its `Bound` column ages this machine's binding, and the
column is left out when the machine is bound to no entry:

```
Host Profiles
Entry         Profile  Bound
───────────────────────────────
home-desktop  home     -
work-laptop   work     just now
```

`show` names the entry this machine runs: the one it is bound to, or else the one its short
hostname matches. `--resolved` adds the profile this run selects (after `--profile` and
`CFGD_PROFILE`), what chose it, the short hostname and whether this machine's ID matches the one
the binding was recorded on (`match`, `differs`, `unknown` when either ID or the binding itself
cannot be read, or `unbound` when no entry is bound, `cfgd host unbind` included):

```
Host Profile
  Entry    work-laptop
  Profile  work

  Selected Profile  work
  Reason            hostProfiles:work-laptop
  Short Hostname    laptop
  Machine ID        match
```

`list` and `show` read the binding without creating `state.db`. `bind` records the entry against
this machine's ID; `unbind` records that this machine runs `spec.profile`, which a later run
leaves in place even when the hostname matches an entry. `delete` refuses the entry this machine
is bound to (`host_bound`) until `cfgd host unbind` has run.

With no `spec.hostProfiles`, `list` prints an empty list (`[]` under `-o json`), `show` says the
profile comes from `spec.profile`, and `bind` and `unbind` refuse as `no_host_profiles`.

### `cfgd man [command]...`

Emit a `roff(7)` man page on stdout: the page of cfgd, or of the command named after `man`. The page is plain ASCII, with every other character written as a roff escape, so `groff` and `man` format it without a warning in any locale.

```sh
cfgd man > cfgd.1 && man ./cfgd.1
cfgd man > /usr/local/share/man/man1/cfgd.1
cfgd man apply > cfgd-apply.1
cfgd man module registry add > cfgd-module-registry-add.1
```

Each page refers to the pages of its subcommands by name (`cfgd-module(1)`), and
`cfgd man module` prints that page. An alias (`rm`, `ls`) prints the page of the command it
stands for. A word that names no command is a usage error, exit code `2`.

No command-specific flags.

### `cfgd help [command]`

Print the top-level synopsis, or the help for a named command. Identical to `--help`:
`cfgd help backup` and `cfgd backup --help` produce the same page.

```sh
cfgd help                  # top-level command list
cfgd help backup restore   # help for a nested subcommand
```

### `cfgd completion <shell>`

Generate shell completions.

```sh
# Add to your shell's rc file
source <(cfgd completion bash)  # .bashrc
source <(cfgd completion zsh)   # .zshrc
cfgd completion fish | source   # config.fish
eval (cfgd completion elvish | slurp)  # rc.elv
```

The zsh line starts zsh's completion system when nothing has yet. It starts it with `compinit -i`, which leaves out any completion directory another user can write to. In a `.zshrc` that runs `compinit` itself, or loads a framework that does, put the line after that: a later `compinit` forgets what was registered before it.

PowerShell (Windows PowerShell 5.1 and PowerShell 7) loads the script from a file. Save it, and save it again after an upgrade:

```powershell
cfgd completion powershell > "$HOME\cfgd-completion.ps1"

# Add to your $PROFILE
. "$HOME\cfgd-completion.ps1"
```

On client editions of Windows, the default execution policy of Windows PowerShell 5.1 blocks `$PROFILE` and every other script; `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned` allows the ones on your own machine.

## Exit Codes

Scripted consumers rely on distinct exit codes to decide follow-up actions without parsing stderr. The taxonomy is stable: breaking changes bump the CLI major version.

| Code | Meaning | Emitted by |
|---|---|---|
| `0` | Operation succeeded. | All commands on success. |
| `1` | Generic failure (network, IO, unclassified internal error). Also a `cfgd backup run` that recorded a failed or unclean snapshot (see [Run Semantics](backups.md#run-semantics)), a `cfgd backup restore` or `cfgd backup rollback` whose overlay, safety copy or hooks failed, and `cfgd diff --exit-code`, `cfgd status --exit-code`, or `cfgd verify --exit-code` when a system configurator's own check failed (drift could not be determined, which outranks `5`). | Any command whose `Result` resolves to a non-config error, and `cfgd diff --exit-code` / `cfgd status --exit-code` / `cfgd verify --exit-code` on a failed configurator check. |
| `2` | An upgrade is available but not installed, or the command line could not be parsed. | `cfgd upgrade --check`, and any command given an unknown flag, a missing argument or an invalid value. |
| `3` | No cfgd config file at the resolved path, or no home directory for a path that needs one. | Any command when `--config` points to a missing file, and one refused because a directory of cfgd's own (config, state, cache or runtime), a key or a path the config declares lies under a home that is not set. |
| `4` | Config file exists but failed parse or validation. | Any command when `--config` is malformed or schema-invalid, and one that reads the files of a config that [patches a file it also deploys whole](configuration.md#partial-file-edits-strategy-patch). |
| `5` | Drift detected between actual and desired state. | `cfgd diff --exit-code`, `cfgd status --exit-code`, `cfgd verify --exit-code`. |
| `6` | A named resource was not found. | Any command naming a missing resource: `cfgd module show/delete/edit/export <missing>`, `cfgd profile show/switch/delete/edit/update <missing>`, `cfgd source show/update/remove/priority/override <missing>`, `cfgd module registry remove/rename <missing>`, `cfgd backup run/list/restore/rollback <missing>`, `cfgd backup restore --at <missing-snapshot>`, `cfgd backup restore <name>` for a backup that has no snapshots, `cfgd backup rollback <name>` with no copy beside its source, `cfgd init --apply-profile <missing>`, `cfgd init --apply-module <missing>`, `cfgd config get/set/unset <missing-key>`, `cfgd alias show/delete <missing>` (which dispatch into the same config-key lookup with an `aliases.` prefix), `cfgd rollback <missing-apply-id>`. The destructive verbs `module delete`, `module registry remove`, `source remove`, and `profile delete` accept `--ignore-not-found` to exit `0` instead when the target is absent. |
| `7` | An apply ran but at least one action failed (partial or total). Also a script that failed, timed out or could not start and ended the apply, such as a `preApply` hook or an `onChange` hook with `continueOnError: false`. Also a schedule-less `spec.backups[]` unit that failed or didn't complete cleanly during `cfgd apply` (see [Apply Integration](backups.md#cli)) — the unit is reported, the apply goes ahead, and the overall status downgrades to `partial`. Also a rollback that left a path as it was. | `cfgd apply`, `cfgd init --apply/--apply-profile/--apply-module`, and `cfgd module create --apply` when one or more actions fail. `cfgd rollback` when a path could not be restored or removed. |
| `130` | `apply`, `init --apply` or `module create --apply` was cooperatively aborted by `SIGINT` (Ctrl-C). | `cfgd apply` interrupted with Ctrl-C; the in-flight action finishes, the lock releases, the run is recorded as `Aborted`. |
| `143` | `apply`, `init --apply` or `module create --apply` was cooperatively aborted by `SIGTERM`. | `cfgd apply` interrupted with `kill`; same cooperative-abort semantics as `130`. |

Codes `130` / `143` follow the POSIX `128 + signal` convention and are not cfgd-specific. See [Graceful Interruption](safety.md#graceful-interruption-sigint--sigterm) for the abort semantics. The `--exit-code` / `-e` flag on `diff`, `status`, and `verify` follows the `git diff --exit-code` convention: without the flag these commands always exit `0`; with the flag they exit `5` whenever drift is present, except that all three exit `1` instead when a system configurator check itself failed, since an unknown state outranks a known one for a script deciding whether to apply.

A row the store already holds but this run's own scope could not re-check (a bare legacy module id outside every configurator the scan evaluated, or — in a `--module` run — a resource this run's scope owns that its narrower check never re-examined) is never silently dropped: it renders beside the live findings under its stored `expected`/`actual`, and prices into `5` exactly like a fresh finding. `diff`'s, `verify`'s and `status --scan`'s (both full and `--module`) `-o json` payloads all carry these under a `standing` key alongside the live findings; `status`'s `drift` array (or `--module`'s `drift`/`driftChecked` section) also folds them in for rendering, so a consumer reading `drift` alone still sees them and one reading `standing` sees which of `drift`'s rows were carried forward rather than freshly found.

External-process passthrough (e.g. `kubectl exec` invoked by the `kubectl cfgd` plugin) forwards the inner tool's exit code unchanged; those codes are not part of the cfgd taxonomy.

### Error output

A failure always renders somewhere; where depends on the format, because a
selector format's success shape and an error doc's shape rarely agree:

- **Human (default):** a single `✗` line carrying the error message, to `stderr`, followed by any
  remediation hints (e.g. `Available modules: …`, or `run \`cfgd init\``). The same failure is
  never printed twice.
- **Full-dump structured (`-o json` / `yaml`):** exactly one error object, to `stdout`,
  always, even for an unclassified internal error, so a scripted consumer is never left with
  empty output on failure. The shape is stable:

  ```json
  { "error": "not_found", "name": "web-server", "available": ["base", "dev"] }
  ```

  `error` is a machine-readable kind from the [Error kinds](#error-kinds) list below,
  `name` identifies the subject (module / source / profile / registry / key / flag), and any
  command-specific fields follow. `name` is present only when the failure has a subject to
  report: an empty subject is omitted from the payload rather than serialized as `""`. A
  plain propagated error with no CLI handler attached still gets a real kind: any typed
  `CfgdError` in its chain names its own domain (`config`, `source`, `module`, …), and only a
  genuinely untyped failure falls back to `{ "error": "internal", "message": "<text>" }`.
  Remediation hints are human-only and never appear in the structured payload.
- **Selector structured (`-o name` / `jsonpath=` / `template=` / `template-file=`):** the same
  error message is *always* echoed to `stderr` first, before the selector is evaluated. A
  selector is written against the success shape (`.items[].foo`), and an error doc's shape
  (`error`/`message`/`name`) almost never satisfies one: without the `stderr` echo, a
  non-matching selector printed nothing to `stdout` and nothing anywhere else, leaving only the
  exit code to say a failure happened. If the selector *does* resolve against the error doc's
  fields (e.g. `-o jsonpath={.name}` against a `not_found` error, which does carry `name`), that
  projection additionally prints to `stdout`, so a selector format can render an error twice,
  once as the guaranteed `stderr` diagnostic and once as whatever the selector matched.

### Error kinds

Every kind a CLI refusal can carry in its structured payload's `error` field.
A plain propagated failure with no handler attached carries its `CfgdError`
domain instead: `config`, `file`, `package`, `secret`, `system`, `state`,
`daemon`, `source`, `composition`, `upgrade`, `module`, `generate`, `oci`,
`skill`, `backup`, `script`, `prompt` or `io`.

| Kind | Meaning |
|---|---|
| `active_profile` | The profile named for deletion is the one this run selects. |
| `already_exists` | The module, profile, source or registry being created already exists, or a `--file` argument would take the name of a file already in the module or profile directory (compared ignoring case), or the target of a file it already deploys. |
| `ambiguous_snapshot` | `cfgd backup restore --at` matched more than one snapshot. |
| `api_error` | The AI provider for `cfgd generate` cannot be reached, or its API key variable is unset. |
| `apply_failed` | `kubectl cfgd` could not apply the rendered manifest. |
| `attest_failed` | Attaching a provenance attestation to a pushed artifact failed. |
| `backend_unavailable` | No secret backend is configured, or the configured one is not installed. |
| `branch_pin_conflict` | `--branch` and `--pin-version` were given together. |
| `build_failed` | `cfgd module build` could not build the module for a target. |
| `check_failed` | `cfgd upgrade` could not check for a release. |
| `clone_failed` | A git clone, or the checkout that follows it, did not complete. |
| `command_required` | `kubectl cfgd exec` was given no command after `--`. |
| `config_dir_occupied` | A `--from` run would write into the default config directory, whether by default or because its destination names it, and that directory holds a config, is not empty, is a symlink or could not be read. Exit `1`. |
| `config_not_resolved` | The config that `cfgd source remove --remove-all` would leave does not resolve, so what else declares the files is unknown. Nothing was removed. |
| `confirmation_required` | A destructive step needs `--yes` in a non-interactive run. |
| `conflicting_flags` | Two flags that exclude each other were given together. |
| `cosign_required` | `cfgd upgrade` requires a cosign signature and none verified. |
| `crd_apply_failed` | Applying the Module CRD to the cluster failed; `reason` holds the API server's message. |
| `crd_connect_failed` | The cluster for a Module CRD apply cannot be reached; `reason` says why. |
| `declared_profile` | `cfgd profile delete` named the profile `spec.profile` declares, which a machine runs when no override or `spec.hostProfiles` entry selects another. |
| `decryption_failed` | The secret backend could not decrypt the file. |
| `duplicate_basename` | Two `--file` arguments share a file name, so one would overwrite the other. |
| `edit_failed` | The editor could not be started, the edit could not be saved back, or it left the file invalid with nobody to ask about opening it again. |
| `empty_lockfile` | The image lockfile holds no entries to pin against. |
| `encryption_failed` | The secret backend could not encrypt the file. |
| `filename_required` | `kubectl cfgd` was given no `-f`/`--filename`. |
| `files_not_removed` | `cfgd source remove --remove-all` could not delete or put back the files listed in `files`. The source stays subscribed; run it again once they are fixed. `cfgd profile update <name> --module -<module>` reports the same for the files of a module it took off the profile: they and its `modules.lock` entry stay recorded, and running it again finishes the removal. A file that a symlinked directory leads out of its source's `allowedTargetPaths`, into the config directory or a cache, or to a place cfgd has no record of is among them: replace the link with a directory first. |
| `foreign_config` | The `--plan` file was not written for this config. |
| `home_unresolved` | No home directory resolves (`HOME` unset, or `USERPROFILE` and `HOME` on Windows): `cfgd generate` was given no `--home` (`name` is `--home`), or a `--plan` replay has no state store to check the plan against (`name` is `plan`). |
| `host_bound` | `cfgd host delete` named the `spec.hostProfiles` entry this machine is bound to; `entry` names it. |
| `host_moved` | The `--plan` file describes a different host. |
| `host_profile_in_use` | `cfgd profile delete` named a profile a `spec.hostProfiles` entry runs; `entries` lists them. |
| `host_unbound` | `cfgd profile switch` or `cfgd init --apply-profile` ran under `spec.hostProfiles` on a machine running no entry. |
| `in_use` | The module named for deletion is still needed: a profile lists it or, once its directory is gone, something else needs its records. |
| `inherited` | The profile named for deletion is inherited by another profile. |
| `inject_failed` | `kubectl cfgd debug` could not create its ephemeral container, and `reason` holds the API server's message; or `kubectl cfgd inject` could not patch the workload, and `exitCode` holds what `kubectl patch` exited with. |
| `install_failed` | Installing the daemon service or a cfgd release failed, or was refused before it started. |
| `internal` | A failure no handler typed and no `CfgdError` explains; `message` carries its text. |
| `invalid` | The path given is not the kind of file system entry the command needs. |
| `invalid_annotation` | An image annotation could not be parsed. |
| `invalid_argument` | A flag or argument value was refused. `flag` names the argument as that command's `--help` prints it: a flag with its dashes (`--priority`), a required positional as `<NAME>` and an optional one as `[NAME]`; and `value` repeats what was given, `true` for a switch; `valid` lists the accepted values where they are a closed list, and `resource` names the kind a refused name was for. |
| `invalid_label` | An image label could not be parsed. |
| `invalid_pin_version` | `--pin-version` starts with `-`. |
| `invalid_reference` | An OCI or image reference could not be parsed. |
| `invalid_resource` | A `kubectl cfgd` resource is not written as `kind/name`. |
| `invalid_url` | No registry name can be derived from the URL. |
| `invalid_value` | A config key path or value, or an interactive answer, was refused. |
| `key_not_found` | The config key, or the signing key file, is not there. |
| `keygen_failed` | `cosign generate-key-pair` failed. |
| `kube_connect_failed` | The cluster `kubectl cfgd` targets cannot be reached; `reason` says why. |
| `list_failed` | A provider's listing of installed items failed, or `kubectl cfgd status` could not list the cluster's modules or pods; `reason` holds the message. |
| `load_failed` | A source added by `cfgd source add` could not be loaded after its fetch. |
| `local_module` | The module is a local one, so a registry operation does not apply to it. |
| `method_mismatch` | The enrollment server uses a different enrollment method. |
| `missing_argument` | A flag or argument the command needs was not given. A command that would ask for it reports this when it has no terminal, or runs under `-o json`. Where the value is one of a list (the profile of `cfgd source add` or `cfgd init`), the message and the `available` field name the choices. |
| `missing_value` | An override `set` action was given no value. |
| `module_required` | `kubectl cfgd` was given no module. |
| `module_unreadable` | `cfgd module delete` could not read which files the module declares, so it deleted nothing; `deployedFiles` lists the recorded ones. |
| `module_yaml_missing` | The directory holds no `module.yaml`. |
| `no_config` | No cfgd config file (or `cfgd-source.yaml`) is at the resolved path. |
| `no_host_profiles` | `cfgd host bind`, `cfgd host unbind`, or `--host-profile` on `cfgd init` or `cfgd apply`, ran against a config declaring no `spec.hostProfiles`. |
| `no_key` | No signing key was found for enrollment. |
| `no_release` | `cfgd upgrade` found no release information. |
| `no_rollback_copy` | The backup has no copy beside its source to roll back to. |
| `no_saved_plan` | The `--plan` file carries no saved plan. |
| `no_snapshots` | The backup has no snapshots yet. |
| `no_versions` | The registry publishes no versions of the module. |
| `not_a_cfgd_plan` | The `--plan` file is not a plan cfgd wrote. |
| `not_found` | A named module, profile, source, file, snapshot, package or field is not there. For an `explain` field path, `resource` names the kind it was read against and `available` lists the fields where the path stopped resolving. |
| `pack_failed` | `cfgd image pack` could not pack the image. |
| `parent_not_found` | The profile named in `inherits` does not exist; `parent` names it. |
| `parse_failed` | A document (config, module, plan) could not be parsed, or its shape contradicts the schema. |
| `profile_source_delivered` | The profile named is not local, and a subscribed source provides it; `sources` lists which. |
| `pull_failed` | Pulling a module artifact failed. |
| `push_failed` | Pushing a module artifact failed. |
| `rate_limited` | `cfgd upgrade` used up the GitHub API rate limit; `limit` is the allowance, `resetAt` when it resets (RFC 3339) and `hint` names `GITHUB_TOKEN` and `GH_TOKEN`, which raise it. |
| `read_failed` | A file the command needs exists but could not be read. |
| `registry_not_found` | The module registry named is not configured. |
| `resign_failed` | Re-signing an artifact with a rotated key failed. |
| `restore_failed` | `cfgd backup restore` could not select or restore the snapshot. |
| `runtime_failed` | The daemon's reconcile loop failed. |
| `sign_failed` | Signing a pushed artifact failed. |
| `signature_failed` | A tag's signature is present but does not verify. |
| `signature_required` | Signatures are required and the module has none. |
| `signing_failed` | The enrollment challenge could not be signed. |
| `snapshot_not_found` | `cfgd backup restore --at` matched no snapshot. |
| `source_not_cached` | `cfgd source remove` needs the source's cached checkout and none is usable: to copy the env vars and aliases `--keep-all` keeps, or to tell what a source named `local` delivered from your own config. `cfgd source replace` needs it to copy the old source's env vars and aliases, and refuses a source named `local` without one. Nothing was changed. |
| `stale` | The `--plan` file was derived against state or config this machine has moved past. |
| `status_unavailable` | The daemon's status could not be read. |
| `target_not_writable` | The directory a write goes to is not writable. |
| `tool_missing` | An external tool the command runs (cosign, ssh-keygen, gpg) is not available. |
| `uninstall_failed` | Uninstalling the daemon service failed, or was refused before it started. |
| `validation_failed` | A document or the names it declares failed validation. |
| `verify_failed` | An artifact's or tag's signature could not be verified. |
| `version_not_found` | The registry has no tag for the module version asked for. |
| `write_failed` | A file the command writes could not be written. |

### Use in CI

```sh
# Fail the build if the machine has drifted from the committed profile.
cfgd verify --exit-code

# Run upgrade on a schedule but only page humans on real failures.
if ! cfgd upgrade --check; then
  case $? in
    2) echo "Update available: cfgd upgrade to install" ;;
    *) echo "Upgrade check failed" >&2; exit 1 ;;
  esac
fi
```
