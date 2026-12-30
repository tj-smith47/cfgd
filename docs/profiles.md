# Profiles

Profiles declare the desired state of a machine. They can inherit from other profiles to share common configuration.

For the complete field-by-field reference, see the [Profile spec reference](spec/profile.md).

## Layout

Profiles live under `profiles/` in your config dir. The canonical layout is a **bundle**: a
directory per profile holding `profile.yaml` next to a `files/` payload:

```
profiles/
├── base/
│   └── profile.yaml
└── workstation/
    ├── profile.yaml
    └── files/
        └── gitconfig
```

The legacy **flat** form (`profiles/<name>.yaml` or `.yml`) is still read, so existing
configs keep working. Run [`cfgd profile migrate`](cli-reference.md#cfgd-profile-migrate-name)
to move a flat profile into its bundle. If more than one form exists for one name, cfgd
fails closed rather than guess which wins: the error names every coexisting path; delete
or migrate all but one. The blast radius is scoped to the ambiguous profile itself: direct
operations on it (apply, switch, show, delete) fail, while unrelated operations (creating
or deleting other profiles, listing, workflow generation) warn about it and continue.

## Profile YAML

```yaml
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: work
spec:
  inherits:
    - base
    - macos

  modules: [nvim, tmux, git, zsh]

  env:
    - name: EDITOR
      value: "code --wait"
    - name: GIT_AUTHOR_NAME
      value: "Jane Doe"
    - name: GIT_AUTHOR_EMAIL
      value: jane@work.com
    - name: color_theme
      value: gruvbox

  aliases:
    - name: vim
      command: nvim
    - name: ll
      command: ls -la
    - name: k
      command: kubectl

  packages:
    brew:
      taps:
        - homebrew/cask-fonts
      formulae:
        - git
        - ripgrep
        - fd
        - jq
        - kubectl
        - helm
      casks:
        - 1password
        - wezterm
        - visual-studio-code
    apt:
      packages:
        - build-essential
        - curl
    cargo:
      - bat
      - eza
      - cargo-watch
    npm:
      global:
        - typescript
        - prettier
    pipx:
      - httpie
      - ruff
    dnf:
      - gcc
      - make
    winget:
      - Microsoft.VisualStudioCode
      - Git.Git
    chocolatey:
      - nodejs
      - python
    scoop:
      - ripgrep
      - fd

  files:
    managed:
      - source: shell/.zshrc
        target: ~/.zshrc
      - source: git/.gitconfig.tera
        target: ~/.gitconfig
      - source: ssh/config
        target: ~/.ssh/config
    permissions:
      "~/.ssh/config": "600"
      "~/.ssh": "700"

  system:
    shell: /bin/zsh
    macosDefaults:
      NSGlobalDomain:
        AppleShowAllExtensions: true
      com.apple.dock:
        autohide: true
        tilesize: 48
    launchAgents:
      - name: com.example.myservice
        program: /usr/local/bin/myservice
        args: ["--config", "/etc/myservice.conf"]
        runAtLoad: true
    systemdUnits:
      - name: myservice.service
        unitFile: systemd/myservice.service
        enabled: true
    windowsRegistry:
      HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize:
        AppsUseLightTheme: 0
    windowsServices:
      - name: MyService
        startType: auto
        state: running

  secrets:
    - source: secrets/api-keys.yaml
      target: ~/.config/api-keys.yaml
    - source: 1password://Work/GitHub/token
      target: ~/.config/gh/token
      template: "token: ${secret:value}"

  scripts:
    preApply:
      - scripts/check-vpn.sh
    postApply:
      - scripts/reload-shell.sh
    preReconcile:
      - scripts/pre-setup.sh
    postReconcile:
      - scripts/post-setup.sh
    onDrift:
      - scripts/notify-slack.sh
    onChange:
      - scripts/rebuild-cache.sh
```

## Inheritance

Profiles can inherit from other profiles using `inherits`. cfgd processes the `inherits` list left-to-right, fully resolving each parent (and its parents) before moving to the next. The active profile is applied last, so it always wins on conflicts.

Given `work` inherits `[base, macos]` and `base` inherits `[core]`:

```
core → base → macos → work
 ↑      ↑      ↑       ↑
 │      │      │       └── active profile (wins on conflict)
 │      │      └── second parent
 │      └── first parent
 └── grandparent (resolved because base inherits it)
```

Every command reporting on a resolved profile — `apply`, `plan`, `diff`, `sync`, `status` — opens on
the same header, and its `Profile` row carries an `(inherits: …)` annotation only for what the
`inherits` chain actually added beyond the profile you named: `Profile work (inherits: core →
shared)` when `work` extends other profiles, no annotation at all when it inherits nothing. The
[`modules` field](#the-modules-field) resolves the same way, and its own row is annotated the same way.

### Merge Rules

| Resource | Merge Strategy |
|---|---|
| `env` | Override — later profile replaces earlier for same name |
| `aliases` | Override — later profile replaces earlier for same name |
| `packages` | Union — all packages from all layers combined, deduplicated |
| `files.managed` | Overlay — later profile's file wins for same target path; one profile can deploy a file and patch it too |
| `files.permissions` | Override — later profile replaces earlier for same path |
| `system` | Deep merge — later profile overrides at the leaf key level |
| `secrets` | Append — deduplicated by target path, later wins on conflict |
| `scripts` | Append — all scripts from all layers run in resolution order |
| `backups` | Append: deduplicated by `name`, later layer overrides |
| `preferences` | Per domain: the last profile to declare a ranking wins the whole list |
| `modules` | Union — all modules from all layers combined, deduplicated |

## Env Vars

Env vars are name/value pairs available in [Tera templates](templates.md) and exported for the current user. They're set in the profile's `env` section and resolved through the inheritance chain (later overrides earlier for the same name).

cfgd writes a managed `~/.cfgd.env` and wires it into the user's shells and session managers according to **`spec.envScope`** (default `All`):

| `envScope` | Reaches |
|---|---|
| `All` *(default)* | Interactive + login shells, `systemd --user` / Wayland GUI (`~/.config/environment.d`), macOS GUI (LaunchAgent), and an immediate live-session refresh (`launchctl setenv` / `systemctl --user set-environment` / `setx`). No re-login needed. |
| `Login` | Interactive + login shells (`~/.zshenv`, `~/.profile`, and an existing `~/.bash_profile`). |
| `Interactive` | Interactive shells only (`~/.bashrc`/`~/.zshrc`, fish `conf.d`) — the historical behavior. |

[`spec.preferences`](spec/profile.md#specpreferences) resolves into the same managed file: each
domain's winner for this session is exported as `CFGD_<DOMAIN>` (`CFGD_CLIPBOARD=osc52` over a
display-less SSH login, for example). `CFGD_*` is cfgd's own namespace, so `spec.env` refuses
those names. The value is the candidate's own spelling, ready for a shell or editor to branch on.

`spec.env` is **per-user**. For system-wide (all-users, privileged) variables, use [`spec.system.environment`](system-configurators.md). See the [profile spec](spec/profile.md#specenvscope) for the full target list and the dotfile-safety rules.

The same file also carries every `PATH` entry **cfgd created for a package manager**, so a
profile with no `env` at all still gets a `~/.cfgd.env` and its source lines when cfgd installs
Homebrew, and `brew`'s binaries are reachable from the next shell without you editing a dotfile.
The test is who made the directory, not who installed the manager: a manager that was already on
the machine keeps its own locations untouched, while a prefix cfgd had to create for it (npm's
`$HOME/.npm-global`, when npm's own prefix is not writable) is exported like any other. cfgd
prints a re-source reminder under `cfgd:env` in the caveats of any apply that touched
either. It names the file the run wrote, so it is a note row and `spec.output.usageHints`
does not decide it.

### What the file looks like

`~/.cfgd.env` opens with a banner and then carries one verbatim block per layer:

```sh
# managed by cfgd — do not edit
# Regenerated by every `cfgd apply`; edits made here are lost.
# To change a line, edit the profile or module its block names.
# Blocks run low to high precedence — the last assignment wins.

# path
export PATH="$HOME/.local/bin:$PATH" # profile:work

# source: team (priority 500)
export EDITOR="vim"
export LANG="en_US.UTF-8"

# profile: base (priority 1000)
export PAGER="less"
alias catn="cat -n"

# profile: work (priority 1000)
export EDITOR="vi"
export PAGER="bat"

# module: nvim
export EDITOR="nvim"
alias v="nvim"
```

- Every layer's own contribution is in the file, under a header naming it: each
  subscribed source, each profile in the `inherits:` chain, each module, and
  `# secrets` for the values a secret backend resolved.
- The header states the merge priority that put the block where it is. A module
  and `# secrets` carry no number, because a module folds on top of the whole
  layer merge and resolved secrets arrive after every merge.
- Blocks run low precedence to high, so the shell's own last-wins resolves them
  exactly as cfgd's merge does. A value you did not expect is traceable to the
  block it came from without running `cfgd profile show --resolved`.
- A source's own tiers each keep their own block: the standard tier at the
  subscription's priority, a [subscriber override](sources.md) one step above it,
  a required tier above your local profiles. Each states its own number, so a
  value an override replaced is still in the file, above the line that beat it.
- `PATH` is the one exception: its declarations concatenate,
  so it is one composed line in its own `# path` block, ahead of everything else
  so a declared value may name a binary on a bootstrapped manager's `PATH`. It is
  also the one line that still carries a trailing `# kind:name` comment, because
  it can have several producers and no single header can name them.
- `~/.config/environment.d/cfgd.conf` and the macOS LaunchAgent carry the
  resolved values alone: `environment.d` is `KEY=VALUE` with no last-wins to
  layer on, and the LaunchAgent is a plist.

### Example: make `EDITOR` reach everywhere

```yaml
# profiles/envdemo/profile.yaml
spec:
  env:
    - name: EDITOR
      value: nvim
  # envScope omitted → defaults to All
```

```console
$ cfgd apply --yes
Apply
  Config   ~/.config/cfgd/cfgd.yaml
  Profile  envdemo
  Phases   Bootstrap
  Actions  6 planned

Phase: Bootstrap
  cfgd:env
    ✓ write ~/.cfgd.env                       — 1 var (<0.1s)
    ✓ write ~/.config/environment.d/cfgd.conf — 1 var (<0.1s)
  cfgd:shell
    ✓ inject source line into ~/.bashrc       (<0.1s)
    ✓ inject source line into ~/.zshenv       (<0.1s)
    ✓ inject source line into ~/.profile      (<0.1s)
  cfgd:session
    ✓ publish 1 var to the live session       (<0.1s)

✓ Apply complete — 6 actions succeeded (0.1s wall)

Caveats
  cfgd:env
    ◉ Run `source ~/.cfgd.env`, or open a new shell

# Now every entry point sees it, no re-login:
$ ssh localhost 'echo $EDITOR'            # non-interactive ssh command
nvim
$ bash -lc 'echo $EDITOR'                 # login shell
nvim
$ systemctl --user show-environment | grep EDITOR
EDITOR=nvim                                # systemd --user units + Wayland GUI
```

Each write states what went into that file, and only that file: `~/.cfgd.env` carries env
vars and aliases, while `environment.d` and the macOS LaunchAgent carry env vars alone.

A host with no session manager to publish to (a container, a Linux box without a systemd
user manager) still lists the `cfgd:session` row, with the reason in place of a result, and
prices it outside the run's count at both ends: the header's `Actions` row never promised
it, and the rollup gives it the last line of its own, with the reason after a colon. The
verdict line carries the success count and the one parenthetical, which is the elapsed:

```console
  cfgd:session
    ∅ publish 1 var to the live session — no session manager

✓ Apply complete — 5 actions succeeded (0.3s wall)
∅ 1 not attempted: no session manager
```

`-o json` carries the same split as `succeeded` / `skipped` / `notAttempted`; the stored
apply summary `cfgd log` reads back does too.

The file is one block per layer, low precedence first, each headed by the profile, source
or module that wrote it and by the merge priority that put it there. A profile chain,
several modules and a bootstrapped package manager therefore read top to bottom the way a
shell sources them:

```bash
# managed by cfgd — do not edit
# Regenerated by every `cfgd apply`; edits made here are lost.
# To change a line, edit the profile or module its block names.
# Blocks run low to high precedence — the last assignment wins.

# path
export PATH="/home/linuxbrew/.linuxbrew/bin:$HOME/.cargo/bin:$PATH" # manager:brew,cargo

# profile: base (priority 100)
export PAGER="less"
alias catn="cat -n"

# profile: work (priority 1000)
export EDITOR="vi"
export PAGER="bat"

# module: nvim
export EDITOR="nvim"
alias v="nvim"
```

Every layer's own declaration is there, the outranked ones included: `base` sets
`PAGER=less` and `work` sets it to `bat`, and the shell's own last-wins leaves `bat` set.
The file is the inheritance you can read, so a value you did not expect is answered by the
block it sits under, with no merge to re-derive. A subscribed source's block is
headed `# source: acme (priority 500)`, and a source whose required tier outranks your
local profile takes a second block below it, headed by the same owner at the higher
priority (`# source: acme (priority 1500)`).

A module and the secrets block carry no priority: the fold ranks them by position, above
every layer, so there is no number to state.

Inside a block the env vars come first, name-sorted, then the aliases. Resolved secret
values are appended as a final `# secrets` block.

A file carries exactly **one** `PATH` line, whoever produced it, and it is the one line
with a trailing comment: it has as many authors as fed it, so no single header can name
them. Declaring `PATH` in `spec.env` does not add a second line: the declaration and the
bootstrapped directories fold into one assignment, with cfgd's directories spliced in where
the declaration reaches for the ambient `PATH`.

```bash
# module:nvim declares PATH: "$HOME/.cargo/bin:$PATH"; brew and npm were bootstrapped
export PATH="$HOME/.cargo/bin:/opt/brewroot/bin:$HOME/.npm-global/bin:$PATH" # manager:brew,npm module:nvim
```

`environment.d` takes the banner's block-free form and the winning values alone: systemd
documents no last-wins for a repeated key, so a block there would be an undefined result. The macOS LaunchAgent takes neither: it is XML,
one `launchctl setenv` per winner, and a comment line would corrupt it.

The three owner groups separate what cfgd authored from what it edited from what is not
durable at all: `cfgd:env` writes the files a future shell reads, `cfgd:shell` plants the one
line that reads them into a dotfile you own, `cfgd:session` pushes the same values into the
session manager you are already logged into. Skipping one and keeping the others is a real
request — `--skip bootstrap.shell` writes the env file and leaves `~/.bashrc` alone. A host with no live user session reports that group's action as
unchanged and carries the reason as a warning under it; the files are still correct.

To opt out of the broader surfaces, narrow the scope: `envScope: Interactive` restores the
classic "interactive shells only" behavior, writing only `~/.cfgd.env` + the `~/.bashrc`/`~/.zshrc`
source line.

## Shell Aliases

Shell aliases are name/command pairs written to `~/.cfgd.env` alongside env exports. They follow the same merge rules as env vars: later profile overrides earlier for the same name, and module aliases win over profile aliases on conflict.

```yaml
spec:
  aliases:
    - name: vim
      command: nvim
    - name: ll
      command: ls -la
```

For bash/zsh, aliases are written as `alias name="command"`. For fish, they're written as `abbr -a name command` to `~/.config/fish/conf.d/cfgd-env.fish`. The fish file carries the same
`# source: team (priority 500)` / `# profile: work (priority 1000)` / `# module: nvim` block
headers as `~/.cfgd.env`, in the same order, so either file reads as the same layer view.

## One repo, several machines

One config repository can drive every machine you own. Each machine gets a profile, the
shared parts live in a base profile they inherit, and `spec.hostProfiles` in `cfgd.yaml`
says which machine runs which profile:

```
cfgd-config/
├── cfgd.yaml
└── profiles/
    ├── base/profile.yaml       # shell, git, editor: every machine
    ├── work/profile.yaml       # inherits base; VPN, work tooling
    └── personal/profile.yaml   # inherits base; games, media
```

```yaml
# cfgd.yaml
spec:
  profile: base                 # a machine matching no entry
  hostProfiles:
    work-laptop: work
    home-desktop: personal
```

A machine runs the entry whose name matches its short hostname (letter case ignored), and its
first writing run records that entry as its binding. From then on the binding decides, so
renaming the machine does not move it to another profile. A machine matching no entry runs
`spec.profile`. The full rules are in [Host profiles](configuration.md#host-profiles).

`cfgd host` edits the entries and this machine's binding:

```sh
cfgd host set work-laptop work   # add or update an entry
cfgd host bind home-desktop      # run that entry here, whatever the hostname
cfgd host unbind                 # run spec.profile here
cfgd host show --resolved        # the profile this run selects, and why
```

Bootstrapping a new machine names its entry at clone time, so the hostname does not have to
match:

```sh
cfgd init --from you/cfgd-config --host-profile work-laptop --apply --yes
cfgd apply --from you/cfgd-config --host-profile work-laptop --yes
```

Without `--host-profile`, `init` uses the hostname match; when nothing matches it asks which
entry this machine is, or, with `--yes` or no terminal, runs `spec.profile` and prints how to
bind. Once a machine runs an entry, `cfgd profile switch <name>` and
`cfgd init --apply-profile <name>` change that entry, and `cfgd profile update` with no name
edits the profile the entry runs. `cfgd profile delete` refuses a profile an entry still names.
The header of every report says which entry chose the profile:

```
  Profile  work (hostProfiles: work-laptop)
```

### Moving to a new Mac

The binding is stored with a hash of the machine's ID (the hardware UUID on macOS), so a state
store carried to new hardware by Migration Assistant or a backup restore does not bind the new
machine: there it runs the entry its hostname matches, or `spec.profile`. Name the entry once on
the new machine:

```sh
cfgd host bind work-laptop
```

The old Mac keeps its own binding. Until a writing run or `cfgd host bind` replaces it,
`cfgd doctor` on the new Mac reports a binding recorded under another machine ID. A writing
run (`cfgd apply` or a daemon reconcile) binds the entry matching the new Mac's hostname, or
removes the copied binding when no entry matches.

### Scope

A binding belongs to the state store of the run's scope. A user-scope run and the system
daemon (`--scope system`) each keep their own, so bind each scope you run:

```sh
cfgd host bind work-laptop
sudo cfgd --scope system host bind work-laptop
```

The machine ID is the operating system's own: `/etc/machine-id` on Linux, the hardware UUID on
macOS, the registry's `MachineGuid` on Windows and `kern.hostuuid` on FreeBSD. Where two
machines report the same ID, cfgd cannot tell them apart, and a binding carried between them
applies to both. That happens with a disk cloned without regenerating `/etc/machine-id`, a
Windows image deployed without sysprep generalizing it, and containers started from one image
that ships a fixed machine ID. Give each such machine its own ID, or bind it explicitly with
`cfgd host bind` after cloning.

## CLI Commands

```sh
cfgd profile list                  # list available profiles
cfgd profile show                  # what the profile declares, its inherits named
cfgd profile show --resolved       # the merged view, all layers folded in
cfgd profile show --show-values    # reveal full env variable values (masked by default)
cfgd profile switch work           # run work here (sets this machine's hostProfiles entry when it has one)
cfgd profile create dev            # create a new profile (interactive or with flags)
cfgd profile update dev --package brew:ripgrep  # modify a profile
cfgd profile edit dev              # open in $EDITOR with validation
cfgd profile delete dev            # delete (refuses if active, inherited or named by hostProfiles)
```

### Creating Profiles via CLI

```sh
cfgd profile create work-linux \
  --inherit base \
  --module nvim --module tmux \
  --package apt:build-essential \
  --env EDITOR=vim \
  --alias vim=nvim \
  --file ~/.config/starship.toml
```

### Updating Profiles via CLI

![authoring a profile from the CLI](../demo/cfgd-author.gif)
*Explain a field, add a package and an alias, preview, then converge: no editor needed.*

```sh
cfgd profile update work \
  --module git \
  --module -old-tool \
  --package brew:jq \
  --package -brew:unused \
  --env GIT_AUTHOR_NAME="Jane Doe" \
  --alias k=kubectl \
  --file ~/.bashrc \
  --file --private-files ~/.config/secret.conf
```

Prefix a value with `-` to remove it (e.g. `--module -old-tool` removes `old-tool`).

`--file` moves the file into `profiles/<name>/files/` and leaves a symlink in its place. Two `--file` arguments with the same file name, or one whose name is already taken there, are refused before any file is moved. No file gives way until every link has been made, and a move that fails leaves every file where it was. A file the profile already manages is left as it is, unless you give it another target: `--file ~/.bashrc:~/.bashrc.local` changes where the managed `.bashrc` is deployed, and the next `cfgd apply` puts it there. A target another file of the profile already has is refused.

When no profile name is given, `profile update` defaults to the profile this machine runs (its `hostProfiles` entry's profile, or `spec.profile`), so `cfgd profile update --file ~/.zshrc` is equivalent to `cfgd add ~/.zshrc`.

## The `modules` Field

Profiles declare which modules to use via the `modules` list. Module packages and profile-level packages coexist. If the same package appears in both, the module's version constraint and preference are authoritative.

Use modules for portable, shareable tool setups (nvim, tmux, a complete dev environment). Use profile-level packages for machine-specific one-off installs that don't need to be shared or cross-platform.

```yaml
spec:
  modules: [nvim, tmux, git, zsh]
  packages:
    brew:
      formulae: [extra-tool]  # profile-level, alongside module packages
```

See [modules.md](modules.md) for usage and the [Module spec reference](spec/module.md) for field details.
