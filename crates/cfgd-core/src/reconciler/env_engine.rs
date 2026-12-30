//! Shared env-target engine: given the merged env vars, aliases, and an
//! [`EnvScope`], compute the ordered set of targets the planner writes and the
//! verifier re-derives. Keeping both paths on one function is what guarantees
//! `cfgd apply` and `cfgd status`/`verify` agree on the target set (otherwise a
//! newly-written file reports as permanent false drift).
//!
//! Target computation is pure — `$SHELL`, fish presence, and which login
//! dotfiles already exist are captured once into an [`EnvHostProbe`] at the
//! caller boundary, so the matrix is unit-testable without mutating
//! process-global state.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::{EnvScope, EnvVar, ShellAlias};

use super::env_files::{
    SHELL_COMMENT, banner, fish_in_use, generate_env_file_content, generate_fish_env_content,
    generate_powershell_env_content,
};
use super::verify::LayeredEnv;

/// Source line shells evaluate to load the cfgd-managed env file. Uses the
/// POSIX `.` builtin, not the `source` alias: `.profile` is read by `/bin/sh`
/// (dash on Debian, the base `sh` on FreeBSD), which has no `source` — the alias
/// exists only in bash/zsh/csh. `.` is equivalent in bash and zsh, so one line
/// loads correctly across every shell cfgd injects into.
pub(super) const UNIX_SOURCE_LINE: &str = "[ -f ~/.cfgd.env ] && . ~/.cfgd.env";
/// The loader line for the macOS `environment` configurator's own managed
/// file, composed here beside every other one so the two writers cannot spell
/// the guard differently.
pub const MACOS_SYSTEM_ENV_SOURCE_LINE: &str =
    "[ -f ~/.config/cfgd/env.sh ] && . ~/.config/cfgd/env.sh";
const PS_SOURCE_LINE: &str = ". ~/.cfgd-env.ps1";

/// LaunchAgent label for the *user-scope* (`spec.env`) plist. Deliberately
/// distinct from the system configurator's `com.cfgd.environment` so the two
/// never collide.
const MACOS_USER_PLIST_LABEL: &str = "com.cfgd.user-environment";
const MACOS_USER_PLIST_NAME: &str = "com.cfgd.user-environment.plist";

/// Where a managed env value ends up. The planner turns these into
/// [`super::types::EnvAction`]; the verifier checks the file variants exist
/// with the expected content.
pub(super) enum EnvTarget {
    /// A standalone cfgd-owned file — safe to overwrite wholesale.
    ///
    /// `rendered` counts what went into THIS file, not what the run merged:
    /// the systemd `environment.d` and launchd renderings carry env vars
    /// only, so a write line quoting the merged alias count would name
    /// aliases the file does not hold.
    ManagedFile {
        path: PathBuf,
        content: String,
        rendered: RenderedCounts,
    },
    /// An idempotent source-line appended into a user-owned dotfile.
    SourceLine { rc_path: PathBuf, line: String },
    /// A live-session refresh (no file; not a verified-drift surface).
    LiveSession { vars: Vec<(String, String)> },
}

/// Target operating-system family for env target selection. Injected so tests
/// exercise every platform's matrix regardless of the host running the suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnvPlatform {
    Linux,
    MacOs,
    FreeBsd,
    Windows,
}

impl EnvPlatform {
    pub(super) fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "freebsd") {
            Self::FreeBsd
        } else {
            Self::Linux
        }
    }
}

/// Host facts that affect env target selection, captured once at the caller
/// boundary so [`env_targets`] stays pure.
pub(super) struct EnvHostProbe {
    /// The user's login shell (`$SHELL`), used to pick the interactive rc file.
    pub shell: String,
    /// Whether a managed fish env file should be written (fish in use *and* its
    /// `conf.d` directory exists).
    pub fish_present: bool,
    /// Whether `~/.bash_profile` already exists (never created here — doing so
    /// would shadow a user's `~/.profile` in bash's first-match login chain).
    pub bash_profile_exists: bool,
    /// Whether `~/.bash_login` already exists.
    pub bash_login_exists: bool,
    /// Whether a POSIX `sh` (Git Bash) is on PATH — Windows-only relevance.
    pub git_bash_present: bool,
    /// Whether zsh is actually in use on this host — the login shell is zsh, a
    /// `zsh` binary is on PATH, or the user already keeps a `~/.zshrc`. Gates
    /// `~/.zshenv`: a bash-only host must not gain an inert cfgd-owned login file.
    pub zsh_present: bool,
}

impl EnvHostProbe {
    pub(super) fn detect(home: &Path) -> Self {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(o) = TEST_HOST_PROBE_OVERRIDE.with(|cell| cell.borrow().clone()) {
            return Self {
                shell: o.shell,
                fish_present: o.fish_present,
                bash_profile_exists: o.bash_profile_exists,
                bash_login_exists: o.bash_login_exists,
                git_bash_present: o.git_bash_present,
                zsh_present: o.zsh_present,
            };
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        let fish_conf_d = home.join(".config/fish/conf.d");
        let zsh_present = shell.contains("zsh")
            || crate::command_available("zsh")
            || home.join(".zshrc").exists();
        Self {
            shell,
            fish_present: fish_in_use() && fish_conf_d.exists(),
            bash_profile_exists: home.join(".bash_profile").exists(),
            bash_login_exists: home.join(".bash_login").exists(),
            git_bash_present: cfg!(windows) && crate::command_available("sh"),
            zsh_present,
        }
    }
}

// `EnvHostProbe::detect` reads `$SHELL`, `command_available("zsh"/"fish")`,
// and PATH — none of which `with_test_home_guard` isolates, so an
// integration-style test driving a real `cmd_apply`/`cmd_verify` gets
// whatever shell shape the CI runner happens to have. This is the same
// thread-local override idiom as `with_test_home`
// (`cfgd-core/src/util/paths.rs`): a test pins a declared host shape for the
// duration of a guard instead of asserting against ambient reality.
#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
    static TEST_HOST_PROBE_OVERRIDE: std::cell::RefCell<Option<EnvHostProbeOverride>> =
        const { std::cell::RefCell::new(None) };
}

/// A declared host shape for `EnvHostProbe::detect` to return verbatim
/// instead of reading `$SHELL`/PATH/`~`. Field-for-field mirror of
/// `EnvHostProbe` rather than a re-export of it: `EnvHostProbe` stays
/// `pub(super)` (internal to the reconciler), while this override is the
/// crate's public test seam.
#[cfg(any(test, feature = "test-helpers"))]
#[derive(Debug, Clone)]
pub struct EnvHostProbeOverride {
    pub shell: String,
    pub fish_present: bool,
    pub bash_profile_exists: bool,
    pub bash_login_exists: bool,
    pub git_bash_present: bool,
    pub zsh_present: bool,
    /// Answered by [`host_is_macos`], and by nothing that picks the env engine's
    /// own targets.
    pub macos: bool,
}

/// RAII guard restoring the prior override on drop, mirroring
/// [`crate::TestHomeGuard`].
#[cfg(any(test, feature = "test-helpers"))]
#[must_use = "dropping the guard immediately restores the previous override"]
pub struct EnvHostProbeOverrideGuard {
    prev: Option<EnvHostProbeOverride>,
}

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for EnvHostProbeOverrideGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        TEST_HOST_PROBE_OVERRIDE.with(|cell| *cell.borrow_mut() = prev);
    }
}

/// Install an `EnvHostProbe::detect` override for the current thread and
/// return a guard that restores the prior value (including `None`) on drop.
#[cfg(any(test, feature = "test-helpers"))]
pub fn with_env_host_probe_override_guard(
    probe: EnvHostProbeOverride,
) -> EnvHostProbeOverrideGuard {
    let prev = TEST_HOST_PROBE_OVERRIDE.with(|cell| cell.replace(Some(probe)));
    EnvHostProbeOverrideGuard { prev }
}

fn reaches_login(scope: EnvScope) -> bool {
    matches!(scope, EnvScope::Login | EnvScope::All)
}

fn reaches_all(scope: EnvScope) -> bool {
    matches!(scope, EnvScope::All)
}

/// Compute the ordered list of env targets for a scope. Empty input yields no
/// targets.
///
/// `path_dirs` carries the PATH entries of the package managers the desired
/// state names, so a profile that only bootstraps a manager still gets a
/// managed file *and* the rc source lines that make it reachable.
pub(super) fn env_targets(
    content: EnvContent<'_>,
    scope: EnvScope,
    home: &Path,
    probe: &EnvHostProbe,
    platform: EnvPlatform,
) -> crate::errors::Result<Vec<EnvTarget>> {
    let mut targets = Vec::new();
    let (env, aliases, _) = content.merged();
    if env.is_empty() && aliases.is_empty() && content.path_dirs.is_empty() {
        return Ok(targets);
    }

    match platform {
        EnvPlatform::Windows => windows_targets(content, home, probe, &mut targets)?,
        EnvPlatform::Linux | EnvPlatform::MacOs | EnvPlatform::FreeBsd => {
            unix_targets(content, scope, home, probe, platform, &mut targets)?
        }
    }

    // Live-session refresh runs last, after the durable files are written.
    if reaches_all(scope) {
        let vars = valid_export_pairs(env)?;
        if !vars.is_empty() {
            targets.push(EnvTarget::LiveSession { vars });
        }
    }

    Ok(targets)
}

/// The desired-state inputs every generated shell file is derived from,
/// bundled so the per-platform target builders take one parameter instead of
/// parallel slices that must stay in the same order at each call site.
#[derive(Clone, Copy)]
pub(super) struct EnvContent<'a> {
    layered: &'a LayeredEnv,
    path_dirs: &'a [ManagerPathDir],
}

impl<'a> EnvContent<'a> {
    /// Every declared input but `path_dirs` comes off one value: the layered
    /// view already carries the winner set, the per-layer blocks and the owner
    /// claims, and passing them as parallel slices is what let a call site put
    /// one merge's winners beside another's owners.
    pub(super) fn of(layered: &'a LayeredEnv, path_dirs: &'a [ManagerPathDir]) -> Self {
        Self { layered, path_dirs }
    }

    /// The winner set, the aliases and the owner claims the non-block targets
    /// (`environment.d`, the launchd agent, the live session) publish and the
    /// `PATH` fold is priced from.
    fn merged(&self) -> (&'a [EnvVar], &'a [ShellAlias], &'a EnvOrigins) {
        (
            &self.layered.merged,
            &self.layered.merged_aliases,
            &self.layered.origins,
        )
    }
}

/// Which layer each merged env var and alias came from.
///
/// Names only — a value is whatever survived the merge, and this says who put
/// it there. Two production readers: `LayeredEnv::assemble` places a merged
/// entry no block declares into its claiming layer's block, and the `PATH`
/// fold composes the one trailing comment the generated files still carry,
/// because that assignment has as many authors as fed it and no single block
/// header can name them. Every other line's owner is the header above it.
///
/// The per-entry comment half (`EnvOrigins::env_comment`,
/// `EnvOrigins::alias_comment`) has no production caller left: it renders what
/// a cfgd BEFORE the layered blocks wrote, which is what a migration fixture
/// needs and nothing else does.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct EnvOrigins(crate::config::EntryOwners);

impl EnvOrigins {
    /// Seed from the profile-layer merge's own record, so the layer that
    /// declared a surviving value owns it here too.
    pub(super) fn from_owners(owners: &crate::config::EntryOwners) -> Self {
        Self(owners.clone())
    }

    /// Record `module` as the owner of every entry it declares, overwriting an
    /// earlier claim exactly as the merge overwrites its value.
    pub(super) fn claim_module_entries(&mut self, module: &crate::modules::ResolvedModule) {
        self.0.claim(
            &crate::reconciler::Owner::module(&module.name).token(),
            &module.env,
            &module.aliases,
        );
    }

    /// The owner token of an env var, unwrapped — for the one line whose
    /// comment names TWO producers and so cannot be composed from a rendered
    /// comment, and for the tracking row an apply records the entry under.
    pub(super) fn env_owner(&self, name: &str) -> Option<&str> {
        self.0.env.get(name).map(String::as_str)
    }

    /// The same for an alias.
    pub(super) fn alias_owner(&self, name: &str) -> Option<&str> {
        self.0.aliases.get(name).map(String::as_str)
    }
}

/// The manager half of the PATH line's owner comment: the managers whose
/// directories the line publishes, in dir order and deduped
/// (`manager:brew,cargo`). One token for the whole line, because the line is
/// one assignment; `None` when nothing named a manager.
///
/// This vocabulary is deliberately WIDER than [`super::OwnerKind`]'s: the name
/// half is a comma list, which no `Owner` name may hold, so reading it back
/// through `OwnerKind::from_token("manager")` stays `None` on purpose rather
/// than minting an owner that names two things at once.
fn path_dirs_manager_token(dirs: &[ManagerPathDir]) -> Option<String> {
    let mut managers: Vec<&str> = Vec::new();
    for dir in dirs {
        if !dir.manager.is_empty() && !managers.contains(&dir.manager.as_str()) {
            managers.push(&dir.manager);
        }
    }
    (!managers.is_empty()).then(|| format!("manager:{}", managers.join(",")))
}

/// Render an owner token as a trailing shell comment.
///
/// A comment is appended OUTSIDE the quoted token every dialect's quoting
/// helper produced, so it annotates the assignment rather than joining the
/// value. An owner carrying anything but the token's own alphabet is dropped
/// rather than escaped: a `\n` would end the assignment and stand the
/// remainder up as further shell, and there is nothing a comment is worth
/// risking that for. `,` is in the alphabet because the PATH line's comment
/// names every manager that contributed to it, and ` ` because that same line
/// is the one assignment with TWO producers to name (`manager:brew,npm
/// module:nvim`) — neither character can end a shell line.
fn comment(owner: Option<&str>) -> String {
    match owner {
        Some(owner)
            if owner.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.' | ',' | ' ')
            }) =>
        {
            format!(" # {owner}")
        }
        _ => String::new(),
    }
}

/// A generated line with its trailing owner comment removed, if it has one.
///
/// The exact inverse of [`comment`] and kept beside it so the two cannot
/// drift. Any comparison of a DEPLOYED line against a freshly rendered one
/// folds both sides through this: the current generator writes a comment on
/// the folded `PATH` line alone, and a file an older cfgd wrote carries one on
/// EVERY line, so comparing raw would read every entry in such a file as
/// having moved. Applied symmetrically, so a value that itself ends in
/// something comment-shaped folds the same way on both sides and still
/// compares equal to itself.
pub(super) fn without_owner_comment(line: &str) -> &str {
    match line.rsplit_once(" # ") {
        Some((head, tail)) if !tail.is_empty() && comment(Some(tail)) == format!(" # {tail}") => {
            head
        }
        _ => line,
    }
}

/// One PATH directory cfgd published, remembering the manager that created it.
///
/// The manager travels WITH the directory because the generated line names it:
/// a bare `Vec<String>` had already lost which manager each entry belonged to
/// by the time the env file was rendered, so the one line in the file that is
/// cfgd's own bookkeeping was the only line that could not say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerPathDir {
    pub manager: String,
    pub dir: String,
}

impl ManagerPathDir {
    pub fn new(manager: impl Into<String>, dir: impl Into<String>) -> Self {
        Self {
            manager: manager.into(),
            dir: dir.into(),
        }
    }

    /// A directory no manager claims — a fold over it carries no owner
    /// comment, which is what a caller asserting on the ASSIGNMENT rather than
    /// on its provenance wants.
    pub fn unowned(dir: impl Into<String>) -> Self {
        Self {
            manager: String::new(),
            dir: dir.into(),
        }
    }
}

/// How the home directory is spelled inside a generated file's derived PATH
/// line. `$HOME` is live in every dialect whose PATH line interpolates
/// (bash/zsh double quotes, PowerShell double quotes); fish single-quotes each
/// entry to suppress expansion, so there the literal path is the only spelling
/// that resolves.
pub(super) const HOME_TOKEN: &str = "$HOME";

/// The PATH separator a declared `PATH` value uses on `platform`.
fn path_separator(platform: EnvPlatform) -> char {
    match platform {
        EnvPlatform::Windows => ';',
        _ => ':',
    }
}

/// The manager PATH directories the generated line still has to publish, in
/// the spelling that file uses for the home directory.
///
/// One file, two producers of one variable: this derived line and whatever the
/// merged `PATH` env var declares. A directory both name lands on PATH twice,
/// so the derived line — cfgd's own bookkeeping — yields to the declaration.
/// The match is on [`crate::normalize_path_entry`], because `$HOME/.cargo/bin`
/// and `/home/tj/.cargo/bin` are one directory written two ways.
///
/// `home_token` is the spelling the surviving entries render in, so a file
/// never mixes a literal home with a `$HOME` on two lines of one artifact.
fn effective_path_dirs(
    path_dirs: &[ManagerPathDir],
    env: &[EnvVar],
    home: &Path,
    platform: EnvPlatform,
    home_token: Option<&str>,
) -> Vec<ManagerPathDir> {
    let separator = path_separator(platform);
    let declared: std::collections::HashSet<String> = env
        .iter()
        .filter(|e| e.name == "PATH")
        .flat_map(|e| e.value.split(separator))
        .map(|entry| crate::normalize_path_entry(entry, Some(home)))
        .collect();
    let home_str = crate::to_posix_string(home);
    let home_str = home_str.trim_end_matches('/');
    path_dirs
        .iter()
        .filter(|d| !declared.contains(&crate::normalize_path_entry(&d.dir, Some(home))))
        .map(|d| {
            let dir = match home_token {
                Some(token) => home_spelled(&d.dir, home_str, token),
                None => d.dir.clone(),
            };
            ManagerPathDir::new(d.manager.clone(), dir)
        })
        .collect()
}

/// `dir` with a leading `home` replaced by `token`, or `dir` unchanged when it
/// lies outside the home directory. The prefix must end at a segment boundary,
/// so `/home/tjs` is not read as `$HOME` plus an `s`.
pub(super) fn home_spelled(dir: &str, home: &str, token: &str) -> String {
    if home.is_empty() {
        return dir.to_string();
    }
    let posix = crate::posixify_text(dir);
    match posix.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{token}{rest}"),
        _ => dir.to_string(),
    }
}

/// One entry of the ONE `PATH` assignment a generated file carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PathPart {
    /// A directory, already spelled the way this file spells the home
    /// directory, and not yet quoted — quoting is the dialect's.
    Dir(String),
    /// The `PATH` the shell already had, spliced in where the declaration put
    /// it. Rendered as each dialect's own spelling of that reference, never as
    /// the literal characters a declaration happened to use.
    Inherited,
}

/// The single `PATH` assignment a generated file carries, whichever of its two
/// producers contributed to it.
///
/// One variable, one assignment: cfgd's bootstrapped-manager directories and a
/// declared `spec.env` `PATH` used to render as two `PATH` assignment lines
/// (each dialect's own syntax) in one file, so the file assigned one variable
/// twice and every count over it had to choose between naming lines and
/// naming variables — the write said `4 vars` one row above a session publish
/// saying `3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FoldedPath {
    parts: Vec<PathPart>,
    /// The trailing owner comment, naming BOTH producers when both contributed
    /// (` # manager:brew,npm module:nvim`).
    pub(super) comment: String,
}

impl FoldedPath {
    /// A fold of literal directories and nothing else — no inherited PATH and
    /// no owner comment. The sentinel render behind
    /// `super::env_files::path_dirs_line_prefix`, whose whole job is the text
    /// BEFORE the value.
    pub(super) fn literal(dirs: impl IntoIterator<Item = String>) -> Self {
        Self {
            parts: dirs.into_iter().map(PathPart::Dir).collect(),
            comment: String::new(),
        }
    }

    /// A fold of derived directories ahead of the inherited `PATH` and nothing
    /// else — the shape the line takes when no layer declares `PATH` at all.
    pub(super) fn derived(dirs: &[ManagerPathDir]) -> Self {
        let mut parts: Vec<PathPart> = dirs.iter().map(|d| PathPart::Dir(d.dir.clone())).collect();
        parts.push(PathPart::Inherited);
        Self {
            parts,
            comment: comment(path_dirs_manager_token(dirs).as_deref()),
        }
    }

    /// The assignment's value, rendered in one dialect: `quote` is that
    /// dialect's complete quoting of a single directory, `inherited` its
    /// spelling of the ambient `PATH`, and `separator` what joins entries.
    ///
    /// The fold decides WHICH entries and in what order; a dialect decides only
    /// how they are written, which is why this is a renderer rather than a
    /// string the fold hands out.
    pub(super) fn value(
        &self,
        quote: impl Fn(&str) -> String,
        inherited: &str,
        separator: &str,
    ) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                PathPart::Dir(dir) => quote(dir),
                PathPart::Inherited => inherited.to_string(),
            })
            .collect::<Vec<_>>()
            .join(separator)
    }
}

/// The ONE derivation of a generated file's `PATH` line, over both producers.
///
/// Declared entries come first, in declared order, because they are the user's
/// stated precedence; the surviving derived directories are spliced in where
/// the declaration reaches for the ambient `PATH`, so cfgd's own bookkeeping
/// stays ahead of whatever the shell already had — the ordering the two
/// separate lines used to produce. A declaration naming no ambient `PATH` at
/// all is taken at its word and the derived directories follow its entries.
///
/// `home_token` is the file's spelling of the home directory, applied to every
/// entry on the line whatever produced it: a fish file single-quotes, which
/// suppresses `$HOME`, so a declared `$HOME/.cargo/bin` beside a literal
/// derived directory would be one broken entry on an otherwise working line.
///
/// `None` when neither producer has anything to say.
pub(super) fn fold_path_line(
    env: &[EnvVar],
    path_dirs: &[ManagerPathDir],
    origins: &EnvOrigins,
    home: &Path,
    platform: EnvPlatform,
    home_token: Option<&str>,
) -> crate::errors::Result<Option<FoldedPath>> {
    let derived = effective_path_dirs(path_dirs, env, home, platform, home_token);
    let declared = env
        .iter()
        .rfind(|e| e.name == "PATH" && crate::validate_env_var_name(&e.name).is_ok());
    if derived.is_empty() && declared.is_none() {
        return Ok(None);
    }

    let home_str = crate::to_posix_string(home);
    let home_str = home_str.trim_end_matches('/');
    let spell = |dir: &str| -> crate::errors::Result<String> {
        let expanded = crate::expand_env_value_tilde(dir)?;
        Ok(match home_token {
            // A DECLARED entry keeps the spelling it was written with: this
            // line is the only place the user's own text appears, and a
            // dialect that interpolates resolves it either way.
            Some(_) => expanded,
            // No token means the dialect cannot expand a reference at all, so
            // the literal path is the only spelling that resolves there — a
            // declared `$HOME/...` beside a literal derived directory would
            // otherwise be the one dead entry on a working line.
            None => home_spelled_literal(&expanded, home_str),
        })
    };

    let Some(declared) = declared else {
        return Ok(Some(FoldedPath::derived(&derived)));
    };

    let mut parts = Vec::new();
    let mut spliced = false;
    for segment in declared.value.split(path_separator(platform)) {
        if segment.is_empty() {
            continue;
        }
        if crate::is_inherited_path_ref(segment) {
            parts.extend(derived.iter().map(|d| PathPart::Dir(d.dir.clone())));
            spliced = true;
            parts.push(PathPart::Inherited);
        } else {
            parts.push(PathPart::Dir(spell(segment)?));
        }
    }
    if !spliced {
        parts.extend(derived.iter().map(|d| PathPart::Dir(d.dir.clone())));
    }

    let token = [
        path_dirs_manager_token(&derived),
        origins.env_owner("PATH").map(str::to_string),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    Ok(Some(FoldedPath {
        parts,
        comment: comment((!token.is_empty()).then_some(token.as_str())),
    }))
}

/// The primary managed file's PATH fold — the spelling BOTH platform target
/// builders use for it, named once so the write and the per-entry comparison
/// that reads it back cannot disagree about what that file's PATH line says.
pub(super) fn primary_folded_path(
    env: &[EnvVar],
    path_dirs: &[ManagerPathDir],
    origins: &EnvOrigins,
    home: &Path,
    platform: EnvPlatform,
) -> crate::errors::Result<Option<FoldedPath>> {
    fold_path_line(env, path_dirs, origins, home, platform, Some(HOME_TOKEN))
}

/// The inverse of [`home_spelled`]: `dir` with a leading `$HOME` / `${HOME}`
/// replaced by the literal home directory, for the dialect that quotes each
/// entry so hard that a reference never expands.
fn home_spelled_literal(dir: &str, home: &str) -> String {
    if home.is_empty() {
        return dir.to_string();
    }
    for token in ["${HOME}", "$HOME"] {
        if let Some(rest) = dir.strip_prefix(token)
            && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
        {
            return format!("{home}{rest}");
        }
    }
    dir.to_string()
}

/// The primary managed env file for `platform` — the first `ManagedFile`
/// [`env_targets`] pushes, and the only one the per-item checks read. Named
/// once here because a display surface reads that file back to show what a
/// drifted item ACTUALLY holds, and a second spelling of the path would let
/// the reader and the writer disagree about which file that is.
pub(super) fn primary_env_file_path(home: &Path, platform: EnvPlatform) -> PathBuf {
    match platform {
        EnvPlatform::Windows => home.join(".cfgd-env.ps1"),
        EnvPlatform::Linux | EnvPlatform::MacOs | EnvPlatform::FreeBsd => home.join(".cfgd.env"),
    }
}

/// The verb a recorded `env` resource id was applied under, reconstructed
/// from the id alone: `write` for a file this engine generates whole, `inject`
/// for a user-owned rc file it plants a source line in.
///
/// The recorded id keeps the target path and drops the `env:write:` /
/// `env:inject:` verb (see `parse_resource_from_description`), so a display
/// surface wanting the method back answers it here, from the one fact that
/// survives: every file the engine writes whole carries a cfgd-authored name,
/// and every inject target is a shell's own rc file. The name list lives
/// beside the target builders that spell those paths, and
/// `every_env_target_classifies_under_the_verb_that_produced_it` walks the
/// builders' real output so a sixth generated file cannot land as `inject`.
///
/// Not for the live-session id (`refresh`), which names an act rather than a
/// file — its caller holds that row back before asking.
pub fn recorded_env_method(resource_id: &str) -> &'static str {
    let name = resource_id.rsplit('/').next().unwrap_or(resource_id);
    match name {
        ".cfgd.env" | ".cfgd-env.ps1" | "cfgd-env.fish" | "cfgd.conf" | MACOS_USER_PLIST_NAME => {
            ENV_VERB_WRITE
        }
        _ => ENV_VERB_INJECT,
    }
}

/// The two verbs the env engine's actions go by, on every surface that names
/// one: the `env:write:`/`env:inject:` resource ids, the plan bullets and the
/// status table's Method cells. One spelling here keeps a rename from leaving
/// any of the three silently stale against the other two.
pub const ENV_VERB_WRITE: &str = "write";
pub const ENV_VERB_INJECT: &str = "inject";

/// Every path segment a generated env surface occupies on some host, derived
/// by driving `env_targets` over every platform, probe shape and scope.
///
/// [`recorded_env_method`] answers the write-vs-inject question off a target's
/// file name, so a display surface can be tempted to answer it the same way —
/// and the names such a surface would test against are exactly the ones the
/// target builders spell. Derived here rather than listed beside the walk that
/// hunts them, so a dialect this engine gains or renames reaches that walk with
/// it; each target contributes its file name, plus the parent directory whose
/// `.d` suffix is what gives the file its dialect.
///
/// # Errors
///
/// Whatever `env_targets` refuses for one of the fixed hosts it is driven over.
#[cfg(any(test, feature = "test-helpers"))]
pub fn env_target_basenames() -> crate::errors::Result<Vec<String>> {
    let hosts = [
        (EnvPlatform::Linux, Path::new("/home/tj")),
        (EnvPlatform::MacOs, Path::new("/Users/tj")),
        (EnvPlatform::FreeBsd, Path::new("/home/tj")),
        (EnvPlatform::Windows, Path::new("C:/Users/tj")),
    ];
    // The two bash login shapes, each with the rest of the host's dialects
    // present, so no arm is gated off in both passes.
    let probes = [
        EnvHostProbe {
            shell: "/bin/zsh".to_string(),
            fish_present: true,
            bash_profile_exists: true,
            bash_login_exists: false,
            git_bash_present: true,
            zsh_present: true,
        },
        EnvHostProbe {
            shell: "/bin/bash".to_string(),
            fish_present: true,
            bash_profile_exists: false,
            bash_login_exists: true,
            git_bash_present: true,
            zsh_present: true,
        },
    ];

    let mut names = std::collections::BTreeSet::new();
    for (platform, home) in hosts {
        let env = vec![
            EnvVar {
                name: "PATH".to_string(),
                value: format!("$HOME/.cargo/bin{}$PATH", path_separator(platform)),
                platforms: vec![],
            },
            EnvVar {
                name: "EDITOR".to_string(),
                value: "nvim".to_string(),
                platforms: vec![],
            },
        ];
        let aliases = vec![ShellAlias {
            name: "ll".to_string(),
            command: "ls -al".to_string(),
            platforms: vec![],
        }];
        let path_dirs = vec![ManagerPathDir::new(
            "cargo",
            format!("{}/.cargo/bin", crate::to_posix_string(home)),
        )];
        let origins = EnvOrigins::default();
        for probe in &probes {
            for scope in [EnvScope::All, EnvScope::Login, EnvScope::Interactive] {
                for target in env_targets(
                    EnvContent::of(
                        &crate::reconciler::LayeredEnv::for_test(&env, &aliases, &origins),
                        &path_dirs,
                    ),
                    scope,
                    home,
                    probe,
                    platform,
                )? {
                    let path = match &target {
                        EnvTarget::ManagedFile { path, .. } => path.clone(),
                        EnvTarget::SourceLine { rc_path, .. } => rc_path.clone(),
                        // The live session names an act, not a file.
                        EnvTarget::LiveSession { .. } => continue,
                    };
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        names.insert(name.to_string());
                    }
                    if let Some(dir) = path
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .filter(|n| n.ends_with(".d"))
                    {
                        names.insert(dir.to_string());
                    }
                }
            }
        }
    }
    Ok(names.into_iter().collect())
}

fn unix_targets(
    content: EnvContent<'_>,
    scope: EnvScope,
    home: &Path,
    probe: &EnvHostProbe,
    platform: EnvPlatform,
    out: &mut Vec<EnvTarget>,
) -> crate::errors::Result<()> {
    let EnvContent { layered, path_dirs } = content;
    let (env, aliases, origins) = content.merged();
    // Interactive (all scopes): the cfgd-owned env file + a source line in the
    // user's interactive rc, plus fish when it's in use.
    let posix_path = primary_folded_path(env, path_dirs, origins, home, platform)?;
    out.push(EnvTarget::ManagedFile {
        path: primary_env_file_path(home, platform),
        content: generate_env_file_content(layered, posix_path.as_ref())?,
        rendered: RenderedCounts::of(env, aliases, posix_path.is_some()),
    });
    let interactive_rc = interactive_rc_for(&probe.shell, home);
    out.push(EnvTarget::SourceLine {
        rc_path: interactive_rc,
        line: UNIX_SOURCE_LINE.to_string(),
    });
    if probe.fish_present {
        let fish_path = fold_path_line(env, path_dirs, origins, home, platform, None)?;
        out.push(EnvTarget::ManagedFile {
            path: home.join(".config/fish/conf.d/cfgd-env.fish"),
            content: generate_fish_env_content(layered, fish_path.as_ref())?,
            rendered: RenderedCounts::of(env, aliases, fish_path.is_some()),
        });
    }

    // Login (Login + All): login shells via source lines into user-owned files.
    if reaches_login(scope) {
        // zsh reads ~/.zshenv in every context, but only write it when zsh is
        // actually in use — a bash-only host would otherwise gain an inert file
        // (and a spurious write line on-camera) for a shell it never runs.
        if probe.zsh_present {
            out.push(EnvTarget::SourceLine {
                rc_path: home.join(".zshenv"),
                line: UNIX_SOURCE_LINE.to_string(),
            });
        }
        // ~/.profile is the safe sh/bash login fallback. Never create
        // ~/.bash_profile — bash reads the first existing of .bash_profile,
        // .bash_login, .profile and stops, so creating one shadows .profile.
        out.push(EnvTarget::SourceLine {
            rc_path: home.join(".profile"),
            line: UNIX_SOURCE_LINE.to_string(),
        });
        if probe.bash_profile_exists {
            out.push(EnvTarget::SourceLine {
                rc_path: home.join(".bash_profile"),
                line: UNIX_SOURCE_LINE.to_string(),
            });
        } else if probe.bash_login_exists {
            out.push(EnvTarget::SourceLine {
                rc_path: home.join(".bash_login"),
                line: UNIX_SOURCE_LINE.to_string(),
            });
        }
    }

    // All: session-manager surfaces. FreeBSD deliberately matches neither arm —
    // it has no systemd (environment.d) and no launchd (LaunchAgent), so the
    // `.cfgd.env` + rc source lines above are its entire env surface. Emitting a
    // systemd environment.d file there would write inert state no consumer reads.
    if reaches_all(scope)
        && let Some(path) = session_env_file(home, platform)
    {
        if platform == EnvPlatform::Linux {
            // systemd --user + Wayland GUI sessions read environment.d (KEY=VALUE).
            out.push(EnvTarget::ManagedFile {
                path,
                content: generate_environment_d_content(env)?,
                rendered: RenderedCounts::of(env, &[], false),
            });
        } else {
            // A LaunchAgent that runs `launchctl setenv` at load publishes the vars into the
            // GUI session's launchd domain, so launchd-spawned GUI apps inherit them.
            let vars: BTreeMap<String, String> = valid_export_pairs(env)?.into_iter().collect();
            // No publishable vars ⇒ no agent: an empty `launchctl setenv` script would be an inert
            // `/bin/sh -c ""` job with nothing to set.
            if !vars.is_empty() {
                out.push(EnvTarget::ManagedFile {
                    path,
                    content: launchd_env_plist(MACOS_USER_PLIST_LABEL, &vars),
                    rendered: RenderedCounts::vars_only(vars.len()),
                });
            }
        }
    }
    Ok(())
}

/// The file `platform`'s session manager reads the variables from, where it has one:
/// written for [`EnvScope::All`] alone.
pub(super) fn session_env_file(home: &Path, platform: EnvPlatform) -> Option<PathBuf> {
    match platform {
        EnvPlatform::Linux => Some(home.join(".config/environment.d/cfgd.conf")),
        EnvPlatform::MacOs => Some(
            home.join("Library/LaunchAgents")
                .join(MACOS_USER_PLIST_NAME),
        ),
        EnvPlatform::FreeBsd | EnvPlatform::Windows => None,
    }
}

/// Whether the `environment` configurator sets its variables the macOS way: in a
/// file of its own, loaded by [`MACOS_SYSTEM_ENV_SOURCE_LINE`].
#[must_use]
pub fn host_is_macos() -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(o) = TEST_HOST_PROBE_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return o.macos;
    }
    cfg!(target_os = "macos")
}

/// The interactive rc file this host's login shell reads.
///
/// The ONE answer both writers of a cfgd loader line take: the env engine's own
/// source line and the macOS `environment` configurator's, which would
/// otherwise land in a file the engine never keeps current.
pub fn interactive_rc_path(home: &Path) -> PathBuf {
    interactive_rc_for(&EnvHostProbe::detect(home).shell, home)
}

fn interactive_rc_for(shell: &str, home: &Path) -> PathBuf {
    if shell.contains("zsh") {
        home.join(".zshrc")
    } else {
        home.join(".bashrc")
    }
}

fn windows_targets(
    content: EnvContent<'_>,
    home: &Path,
    probe: &EnvHostProbe,
    out: &mut Vec<EnvTarget>,
) -> crate::errors::Result<()> {
    let EnvContent { layered, path_dirs } = content;
    let (env, aliases, origins) = content.merged();
    // PowerShell env file + dot-source into both profile locations.
    let ps_path = primary_folded_path(env, path_dirs, origins, home, EnvPlatform::Windows)?;
    out.push(EnvTarget::ManagedFile {
        path: primary_env_file_path(home, EnvPlatform::Windows),
        content: generate_powershell_env_content(layered, ps_path.as_ref())?,
        rendered: RenderedCounts::of(env, aliases, ps_path.is_some()),
    });
    for dir in ["Documents/PowerShell", "Documents/WindowsPowerShell"] {
        out.push(EnvTarget::SourceLine {
            rc_path: home.join(dir).join("Microsoft.PowerShell_profile.ps1"),
            line: PS_SOURCE_LINE.to_string(),
        });
    }
    // Git Bash, when present, gets the same bash env file + source line as Unix.
    if probe.git_bash_present {
        out.push(EnvTarget::ManagedFile {
            path: home.join(".cfgd.env"),
            content: generate_env_file_content(layered, ps_path.as_ref())?,
            rendered: RenderedCounts::of(env, aliases, ps_path.is_some()),
        });
        out.push(EnvTarget::SourceLine {
            rc_path: home.join(".bashrc"),
            line: UNIX_SOURCE_LINE.to_string(),
        });
    }
    Ok(())
}

/// How many entries a generated file actually holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RenderedCounts {
    pub(super) vars: usize,
    pub(super) aliases: usize,
}

impl RenderedCounts {
    /// What a shell generator will render from `env` and `aliases`: the
    /// entries whose names pass the same safety filter every generator
    /// applies before emitting a line, so the count describes the file rather
    /// than the declaration list it was derived from.
    ///
    /// `path_line` says the file carries the folded `PATH` assignment, which is
    /// a written line like any other — a count that omitted it named 3 vars
    /// over a file holding four `export`s. It is counted ONCE however many
    /// producers fed it: a declared `PATH` is not a second line, it is part of
    /// that one.
    fn of(env: &[EnvVar], aliases: &[ShellAlias], path_line: bool) -> Self {
        let declared = env
            .iter()
            .filter(|e| crate::validate_env_var_name(&e.name).is_ok());
        let declares_path = declared.clone().any(|e| e.name == "PATH");
        Self {
            vars: usize::from(path_line && !declares_path) + declared.count(),
            aliases: aliases
                .iter()
                .filter(|a| crate::validate_alias_name(&a.name).is_ok())
                .count(),
        }
    }

    /// A rendering with no alias syntax at all (`environment.d`, launchd).
    fn vars_only(vars: usize) -> Self {
        Self { vars, aliases: 0 }
    }
}

/// `(name, value)` pairs whose names pass the shell-safety filter — the same
/// filter the per-shell generators apply, centralized so every target agrees.
/// None of the readers expands a `~`, so it is resolved here.
fn valid_export_pairs(env: &[EnvVar]) -> crate::errors::Result<Vec<(String, String)>> {
    env.iter()
        .filter(|e| crate::validate_env_var_name(&e.name).is_ok())
        .map(|e| Ok((e.name.clone(), crate::expand_env_value_tilde(&e.value)?)))
        .collect()
}

/// `environment.d(5)` content: one `KEY="value"` assignment per variable, in
/// systemd's quoting. **Not shell**: no `export`. systemd expands a `$NAME` or
/// `${NAME}` reference itself; every other character reaches the session as
/// declared.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// when a value carries a `~` segment and no home directory is set.
pub(super) fn generate_environment_d_content(env: &[EnvVar]) -> crate::errors::Result<String> {
    // The banner's block-free form, and no block header under it: systemd
    // documents no last-wins for a repeated key, so this one publishes the
    // winners the merge already decided, one line per name — and a file
    // holding no blocks may not tell its reader to go edit one.
    let mut lines = banner(SHELL_COMMENT, false);
    for ev in env {
        if crate::validate_env_var_name(&ev.name).is_err() {
            // long-line-ok: a hatch is read off its own line, so it cannot wrap
            // tracing-ok: an env var the user declared under a name no shell can carry; the generated file simply omits it and no row names it
            tracing::warn!("skipping env var with unsafe name: {}", ev.name);
            continue;
        }
        // Quoted, not raw: a newline in the value would otherwise end the
        // assignment and let the rest of it stand as further assignments in
        // the user's systemd environment.
        let value = crate::expand_env_value_tilde(&ev.value)?;
        lines.push(crate::systemd_env_assignment(&ev.name, &value));
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

/// Render a launchd LaunchAgent/Daemon plist that publishes `vars` into its launchd
/// domain by running `launchctl setenv` once per variable at load.
///
/// A plist `EnvironmentVariables` dict applies only to the job's own process, so it
/// cannot make `spec.env` reach GUI apps. `launchctl setenv` instead sets each
/// variable in the launchd domain the job runs in — the user's GUI session for a
/// LaunchAgent (`spec.env`), the system domain for a LaunchDaemon
/// (`spec.system.environment`) — so every later-spawned process inherits it. The
/// two consumers differ only by `label` and install domain.
///
/// Names that are not shell-safe identifiers are skipped (they would otherwise inject
/// into the shell command); values are shell-escaped, and the whole command is
/// XML-escaped for the plist `<string>`.
pub fn launchd_env_plist(label: &str, vars: &BTreeMap<String, String>) -> String {
    let setenv_script = vars
        .iter()
        .filter(|(key, _)| crate::validate_env_var_name(key).is_ok())
        .map(|(key, value)| {
            format!(
                "/bin/launchctl setenv {key} {}",
                crate::shell_escape_value(value)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>/bin/sh</string>
        <string>-c</string>
        <string>{script}</string>
    </array>
    <key>RunAtLoad</key>
    <true />
</dict>
</plist>
"#,
        label = crate::xml_escape(label),
        script = crate::xml_escape(&setenv_script),
    )
}

#[cfg(test)]
impl EnvPlatform {
    /// Every variant, so a walk over the platforms takes the population from
    /// the type; a hand list stops growing the day a variant is added.
    /// `env_platform_all_covers_every_variant` fails to compile until a new
    /// variant joins it.
    pub(super) const ALL: [Self; 4] = [Self::Linux, Self::MacOs, Self::FreeBsd, Self::Windows];
}

#[cfg(test)]
impl EnvOrigins {
    /// The trailing ` # <kind>:<name>` an env-var line carried BEFORE the
    /// layered blocks, or an empty string when nothing owns it. Paired with
    /// `env_files::legacy_commented_line` to synthesise an un-upgraded
    /// machine's file; no generator writes one.
    pub(super) fn env_comment(&self, name: &str) -> String {
        comment(self.0.env.get(name).map(String::as_str))
    }

    /// The same for an alias line.
    pub(super) fn alias_comment(&self, name: &str) -> String {
        comment(self.0.aliases.get(name).map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconciler::types::{
        Action, ENV_GROUP, EnvAction, Owner, SESSION_GROUP, SHELL_GROUP, owner_of,
    };

    fn probe() -> EnvHostProbe {
        EnvHostProbe {
            shell: "/bin/bash".to_string(),
            fish_present: true,
            bash_profile_exists: false,
            bash_login_exists: false,
            git_bash_present: false,
            zsh_present: false,
        }
    }

    fn ev(name: &str, value: &str) -> EnvVar {
        EnvVar {
            name: name.to_string(),
            value: value.to_string(),
            platforms: vec![],
        }
    }

    /// `path_dirs` naming three managers, one of which the declared `PATH`
    /// below already publishes under a `$HOME` spelling.
    fn dirs(home: &str) -> Vec<ManagerPathDir> {
        vec![
            ManagerPathDir::new("brew", "/opt/brewroot/bin"),
            ManagerPathDir::new("cargo", format!("{home}/.cargo/bin")),
            ManagerPathDir::new("npm", format!("{home}/.npm-global/bin")),
        ]
    }

    fn managed_file<'a>(targets: &'a [EnvTarget], name: &str) -> (&'a str, RenderedCounts) {
        targets
            .iter()
            .find_map(|t| match t {
                EnvTarget::ManagedFile {
                    path,
                    content,
                    rendered,
                } if crate::to_posix_string(path).ends_with(name) => {
                    Some((content.as_str(), *rendered))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no managed file ending in {name}"))
    }

    fn path_line<'a>(content: &'a str, prefix: &str) -> &'a str {
        content
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix} line in:\n{content}"))
    }

    /// The platform is the caller's to name: which dialect a test's expected
    /// lines are written in is decided by nothing else, so it stays visible at
    /// the call site instead of buried here.
    fn unix_targets_for(home: &Path, platform: EnvPlatform) -> Vec<EnvTarget> {
        let home_str = home.to_string_lossy().into_owned();
        let env = vec![ev("PATH", "$HOME/.cargo/bin:$PATH"), ev("EDITOR", "nvim")];
        let dirs = dirs(&home_str);
        let origins = EnvOrigins::default();
        let probe = probe();
        env_targets(
            EnvContent::of(
                &crate::reconciler::LayeredEnv::for_test(&env, &[], &origins),
                &dirs,
            ),
            EnvScope::All,
            home,
            &probe,
            platform,
        )
        .unwrap()
    }

    /// bash/zsh: ONE `export PATH=`, the declared entry first and the surviving
    /// derived directories spliced in ahead of the inherited PATH. The entry the
    /// declaration already publishes is gone, the derived entries spell home
    /// `$HOME` — the same spelling the declaration uses — and the count is the
    /// number of `export` lines written.
    #[test]
    fn bash_path_line_folds_both_producers_into_one_export() {
        let home = Path::new("/home/tj");
        let targets = unix_targets_for(home, EnvPlatform::Linux);
        let (content, rendered) = managed_file(&targets, ".cfgd.env");
        let line = path_line(content, "export PATH=");
        assert_eq!(
            line,
            "export PATH=\"$HOME/.cargo/bin:/opt/brewroot/bin:$HOME/.npm-global/bin:$PATH\" \
             # manager:brew,npm",
            "in:\n{content}"
        );
        assert!(
            !line.contains("/home/tj"),
            "one spelling of home per file: {line}"
        );
        let exports = content.lines().filter(|l| l.starts_with("export ")).count();
        assert_eq!(rendered.vars, exports, "in:\n{content}");
        assert_eq!(rendered.vars, 2);
    }

    /// fish single-quotes each entry, which suppresses `$HOME`, so its one
    /// spelling is the literal path — for the DECLARED entries on the folded
    /// line too, or the line would carry one dead entry. The inherited PATH
    /// stays a bare `$PATH`, which is what splices fish's own list.
    #[test]
    fn fish_path_line_folds_both_producers_and_keeps_a_literal_home() {
        let home = Path::new("/home/tj");
        let targets = unix_targets_for(home, EnvPlatform::Linux);
        let (content, rendered) = managed_file(&targets, "cfgd-env.fish");
        let line = path_line(content, "set -gx PATH '");
        assert_eq!(
            line,
            "set -gx PATH '/home/tj/.cargo/bin' '/opt/brewroot/bin' \
             '/home/tj/.npm-global/bin' $PATH # manager:brew,npm",
            "in:\n{content}"
        );
        assert!(!line.contains("$HOME"), "fish cannot expand it: {line}");
        let sets = content
            .lines()
            .filter(|l| l.starts_with("set -gx "))
            .count();
        assert_eq!(rendered.vars, sets, "in:\n{content}");
    }

    /// PowerShell interpolates `$HOME` inside double quotes, so it takes the
    /// token spelling; `;` is the separator a declared value is split on, and
    /// the declaration's `$PATH` is rendered as PowerShell's own spelling of
    /// the reference rather than as a variable nobody set.
    #[test]
    fn powershell_path_line_folds_both_producers_into_one_assignment() {
        let home = Path::new("C:/Users/tj");
        let env = vec![
            ev("PATH", "$HOME/.cargo/bin;$PATH"),
            ev("EDITOR", "nvim.exe"),
        ];
        let dirs = dirs("C:/Users/tj");
        let origins = EnvOrigins::default();
        let targets = env_targets(
            EnvContent::of(
                &crate::reconciler::LayeredEnv::for_test(&env, &[], &origins),
                &dirs,
            ),
            EnvScope::All,
            home,
            &probe(),
            EnvPlatform::Windows,
        )
        .unwrap();
        let (content, rendered) = managed_file(&targets, ".cfgd-env.ps1");
        let line = path_line(content, "$env:PATH = ");
        assert_eq!(
            line,
            "$env:PATH = \"$HOME/.cargo/bin;/opt/brewroot/bin;$HOME/.npm-global/bin;$env:PATH\" \
             # manager:brew,npm",
            "in:\n{content}"
        );
        assert!(
            !line.contains("C:/Users/tj"),
            "one spelling of home per file: {line}"
        );
        let assignments = content.lines().filter(|l| l.starts_with("$env:")).count();
        assert_eq!(rendered.vars, assignments, "in:\n{content}");
    }

    /// `environment.d` renders declared variables only — no derived PATH line,
    /// so its count must not gain one.
    #[test]
    fn environment_d_has_no_derived_path_line_and_counts_only_declarations() {
        let home = Path::new("/home/tj");
        let targets = unix_targets_for(home, EnvPlatform::Linux);
        let (content, rendered) = managed_file(&targets, "environment.d/cfgd.conf");
        assert!(
            !content.contains("/opt/brewroot/bin"),
            "no derived PATH line here:\n{content}"
        );
        assert_eq!(rendered.vars, 2, "in:\n{content}");
    }

    /// The launchd agent publishes declared variables through `launchctl
    /// setenv`; it carries no derived PATH line either.
    #[test]
    fn launchd_agent_has_no_derived_path_line_and_counts_only_declarations() {
        let home = Path::new("/Users/tj");
        let home_str = home.to_string_lossy().into_owned();
        let env = vec![ev("PATH", "$HOME/.cargo/bin:$PATH"), ev("EDITOR", "nvim")];
        let dirs = dirs(&home_str);
        let origins = EnvOrigins::default();
        let targets = env_targets(
            EnvContent::of(
                &crate::reconciler::LayeredEnv::for_test(&env, &[], &origins),
                &dirs,
            ),
            EnvScope::All,
            home,
            &probe(),
            EnvPlatform::MacOs,
        )
        .unwrap();
        let (content, rendered) = managed_file(&targets, "com.cfgd.user-environment.plist");
        assert!(
            !content.contains("/opt/brewroot/bin"),
            "no derived PATH line here:\n{content}"
        );
        assert_eq!(rendered.vars, 2, "in:\n{content}");
    }

    /// The one line with two producers names them both, in one comment, in the
    /// two-token shape `without_owner_comment` folds back off.
    #[test]
    fn a_folded_path_line_names_both_its_producers() {
        let home = Path::new("/home/tj");
        let env = vec![ev("PATH", "$HOME/.cargo/bin:$PATH")];
        let dirs = dirs("/home/tj");
        let origins = {
            let mut owners = crate::config::EntryOwners::default();
            owners.claim("module:nvim", &env, &[]);
            EnvOrigins::from_owners(&owners)
        };
        let targets = env_targets(
            EnvContent::of(
                &crate::reconciler::LayeredEnv::for_test(&env, &[], &origins),
                &dirs,
            ),
            EnvScope::All,
            home,
            &probe(),
            EnvPlatform::Linux,
        )
        .unwrap();
        let (content, _) = managed_file(&targets, ".cfgd.env");
        let line = path_line(content, "export PATH=");
        assert!(
            line.ends_with(" # manager:brew,npm module:nvim"),
            "one comment naming both producers: {line}"
        );
        assert_eq!(
            without_owner_comment(line),
            "export PATH=\"$HOME/.cargo/bin:/opt/brewroot/bin:$HOME/.npm-global/bin:$PATH\"",
            "the two-token comment folds back off whole: {line}"
        );
    }

    /// Every generated file assigns each variable once per BLOCK, and `PATH`
    /// once per file.
    ///
    /// A block is one layer's own contribution, so the same name legitimately
    /// appears in two of them — that is the inheritance the file exists to
    /// show, and the shell's last-wins resolves it. `PATH` is the exception on
    /// both counts: its declarations CONCATENATE into one folded line, so a
    /// second `PATH` assignment anywhere in the file would clobber the fold.
    ///
    /// A file holding two `export PATH=` lines also made every count over it
    /// choose between naming written lines and naming variables — which is how
    /// `write ~/.cfgd.env — 4 vars` came to sit one row above `publish 3 vars
    /// to the live session`, both counting the same file. The walk is over
    /// every dialect `env_targets` can produce on every platform, so a sixth
    /// generator cannot quietly reintroduce the split.
    ///
    /// The population is [`EnvPlatform::ALL`], the boundaries are the header
    /// lines the generator itself composed, and every platform has to yield a
    /// managed file of its own — one aggregate count passes on three
    /// platforms' files while a fourth stopped producing any.
    #[test]
    fn no_generated_env_file_assigns_one_variable_twice() {
        for platform in EnvPlatform::ALL {
            let home = match platform {
                EnvPlatform::Windows => Path::new("C:/Users/tj"),
                EnvPlatform::MacOs => Path::new("/Users/tj"),
                EnvPlatform::Linux | EnvPlatform::FreeBsd => Path::new("/home/tj"),
            };
            let separator = path_separator(platform);
            let env = vec![
                ev("PATH", &format!("$HOME/.cargo/bin{separator}$PATH")),
                ev("EDITOR", "nvim"),
            ];
            let dirs = dirs(&crate::to_posix_string(home));
            // Built through the real fold (`for_test` skips it), and carrying
            // a resolved secret named `PATH`: `with_secret_envs` is the one
            // producer that puts a `PATH` entry in a layer at all, so it is
            // what the `path_lines` half of this pin has to be shown.
            let layered = crate::reconciler::LayeredEnv::from_parts(
                &crate::reconciler::Owner::profile("test").token(),
                &env,
                &[],
                &[],
            )
            .with_secret_envs(&[(
                "PATH".to_string(),
                format!("/opt/secret/bin{separator}$PATH"),
            )]);
            // The header lines the generator wrote, asked of the composer that
            // wrote them. Recognising a boundary in the finished text instead
            // would read a declared value's own blank line as one and clear
            // the block mid-way, hiding a real double assignment.
            let headers: std::collections::HashSet<String> =
                std::iter::once(crate::reconciler::env_files::block_header(
                    crate::reconciler::env_files::SHELL_COMMENT,
                    "path",
                    None,
                ))
                .chain(layered.layers.iter().map(|layer| {
                    crate::reconciler::env_files::block_header(
                        crate::reconciler::env_files::SHELL_COMMENT,
                        &layer.owner,
                        layer.priority,
                    )
                }))
                .collect();
            let mut files_seen = 0;
            for target in env_targets(
                EnvContent::of(&layered, &dirs),
                EnvScope::All,
                home,
                &probe(),
                platform,
            )
            .unwrap()
            {
                let EnvTarget::ManagedFile { path, content, .. } = target else {
                    continue;
                };
                files_seen += 1;
                let mut assigned: Vec<&str> = Vec::new();
                let mut path_lines = 0;
                for line in content.lines() {
                    // A block header opens a new layer's contribution, and the
                    // names it assigns are its own.
                    if headers.contains(line) {
                        assigned.clear();
                        continue;
                    }
                    let Some(name) = assigned_variable(line) else {
                        continue;
                    };
                    if name == "PATH" {
                        path_lines += 1;
                    }
                    assert!(
                        !assigned.contains(&name),
                        "{} assigns {name} twice in one block:\n{content}",
                        path.display()
                    );
                    assigned.push(name);
                }
                assert!(
                    path_lines <= 1,
                    "{} assigns PATH {path_lines} times:\n{content}",
                    path.display()
                );
            }
            assert!(
                files_seen >= 1,
                "{platform:?} produced no managed file at all"
            );
        }
    }

    /// The banner states only what its own file holds.
    ///
    /// The two sentences about blocks tell a reader to go edit the block a
    /// line sits under and state that blocks run low to high precedence.
    /// `environment.d(5)` publishes the winners alone, so in that file both
    /// sentences name something that is not there. The walk is over every
    /// managed body `env_targets` produces on every platform: a body that
    /// talks about blocks holds one.
    #[test]
    fn no_generated_env_file_describes_blocks_it_does_not_hold() {
        let blocks_sentence = "Blocks run low to high precedence";
        let mut bodies_seen = 0;
        let mut talkers = 0;
        for platform in EnvPlatform::ALL {
            let home = match platform {
                EnvPlatform::Windows => Path::new("C:/Users/tj"),
                EnvPlatform::MacOs => Path::new("/Users/tj"),
                EnvPlatform::Linux | EnvPlatform::FreeBsd => Path::new("/home/tj"),
            };
            let env = vec![ev("EDITOR", "nvim")];
            let origins = EnvOrigins::default();
            let layered = crate::reconciler::LayeredEnv::for_test(&env, &[], &origins);
            for target in env_targets(
                EnvContent::of(&layered, &[]),
                EnvScope::All,
                home,
                &probe(),
                platform,
            )
            .unwrap()
            {
                let EnvTarget::ManagedFile { path, content, .. } = target else {
                    continue;
                };
                bodies_seen += 1;
                if !content.contains(blocks_sentence) {
                    continue;
                }
                talkers += 1;
                // A header the generator composed:
                // the one layer `for_test` builds is what every block in this
                // body is headed by.
                let header = crate::reconciler::env_files::block_header(
                    crate::reconciler::env_files::SHELL_COMMENT,
                    &layered.layers[0].owner,
                    layered.layers[0].priority,
                );
                assert!(
                    content.lines().any(|line| line == header),
                    "{} states the block sentences and holds no block:\n{content}",
                    path.display()
                );
            }
        }
        assert!(
            bodies_seen >= 6 && talkers >= 3,
            "the walk no longer reaches every dialect — {bodies_seen} bodies, {talkers} naming blocks"
        );
    }

    /// `environment.d(5)` takes the banner's block-free form, byte for byte.
    ///
    /// Written out by hand: composing it through `banner` would compare
    /// the generator against the one function it already called.
    #[test]
    fn the_environment_d_file_opens_on_the_block_free_banner() {
        let content = generate_environment_d_content(&[ev("EDITOR", "nvim")]).unwrap();
        assert_eq!(
            content,
            "# managed by cfgd \u{2014} do not edit\n\
             # Regenerated by every `cfgd apply`; edits made here are lost.\n\
             EDITOR=\"nvim\"\n",
            "{content}"
        );
    }

    /// Every value the engine writes is read back by the real
    /// `systemd-environment-d-generator`, which prints each variable as a
    /// C-escaped `NAME="value"` line.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn systemd_reads_every_environment_d_value_back_as_declared() {
        const GENERATOR: &str =
            "/usr/lib/systemd/user-environment-generators/30-systemd-environment-d-generator";
        if !Path::new(GENERATOR).exists() {
            eprintln!("not run: {GENERATOR} is not installed");
            return;
        }
        let _path = crate::test_helpers::path_env_read_guard();
        let tmp = tempfile::tempdir().unwrap();
        let _home = crate::with_test_home_guard(tmp.path());
        let home = crate::to_posix_string(tmp.path());
        let printed = |name: &str, value: &str| {
            let dir = tmp.path().join("environment.d");
            std::fs::create_dir_all(&dir).unwrap();
            // A second variable proves the first value ended where it should.
            let env = [ev(name, value), ev("CFGDTEST_LAST", "end")];
            let content = generate_environment_d_content(&env).unwrap();
            std::fs::write(dir.join("cfgd.conf"), &content).unwrap();
            let out = std::process::Command::new(GENERATOR)
                .env_clear()
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", tmp.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8(out.stdout).unwrap();
            let of = |name: &str| {
                let line = stdout
                    .lines()
                    .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                    .unwrap_or_else(|| panic!("{name} is missing for {content}"));
                let body = line.strip_prefix('"').and_then(|l| l.strip_suffix('"'));
                let mut chars = body.unwrap_or(line).chars();
                let mut read = String::new();
                while let Some(c) = chars.next() {
                    read.push(match c {
                        '\\' => match chars.next().unwrap() {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        },
                        _ => c,
                    });
                }
                read
            };
            assert_eq!(of("CFGDTEST_LAST"), "end", "{content}");
            of(name)
        };

        for value in [
            "it's",
            "'quoted'",
            "say \"hi\"",
            "$",
            "cost $5",
            "a$$",
            "$$ 5$",
            "$(id)",
            "`id`",
            "${X:-y}",
            "$env:USERPROFILE",
            "/opt/bin;$env:PATH",
            "C:\\tools\\new",
            "two words",
            "  edges  ",
            "#start and # middle",
            "ends in \\",
            "ends in \\\\",
            "one\ntwo\nLD_PRELOAD=/x.so",
            "\\\n",
            "tab\tcr\r",
            "",
        ] {
            assert_eq!(printed("CFGDTEST_VALUE", value), value);
        }
        assert_eq!(printed("CFGDTEST_REF", "$HOME/bin"), format!("{home}/bin"));
        assert_eq!(
            printed("CFGDTEST_REF", "~/bin:/x:~"),
            format!("{home}/bin:/x:{home}")
        );
    }

    /// [`recorded_env_method`] answers off a recorded id's file name alone,
    /// while the engine decides write-vs-inject by which target arm it builds
    /// — two vocabularies that would drift the first time a new generated
    /// file or rc target lands in [`env_targets`]. This walk classifies every
    /// target the builders really push, on every platform, under two probe
    /// shapes (bash_profile and bash_login hosts), so a new member lands here
    /// before its status row can claim the wrong verb.
    ///
    /// The OWNER half rides the same walk, because it is the same question
    /// asked of the action rather than of the recorded id: the ACTION each
    /// target becomes (`env.rs`'s builder) is passed to
    /// [`crate::reconciler::owner_of`], and a target's verb and its owner
    /// group have to agree or the Managed Resources table lists a row under a
    /// group whose tree never printed it.
    #[test]
    fn every_env_target_classifies_under_the_verb_that_produced_it() {
        let cases = [
            (EnvPlatform::Linux, Path::new("/home/tj")),
            (EnvPlatform::MacOs, Path::new("/Users/tj")),
            (EnvPlatform::FreeBsd, Path::new("/home/tj")),
            (EnvPlatform::Windows, Path::new("C:/Users/tj")),
        ];
        let probes = [
            EnvHostProbe {
                shell: "/bin/zsh".to_string(),
                fish_present: true,
                bash_profile_exists: true,
                bash_login_exists: false,
                git_bash_present: true,
                zsh_present: true,
            },
            EnvHostProbe {
                shell: "/bin/bash".to_string(),
                fish_present: false,
                bash_profile_exists: false,
                bash_login_exists: true,
                git_bash_present: false,
                zsh_present: false,
            },
        ];
        let mut writes = 0;
        let mut injects = 0;
        let mut sessions = 0;
        // Any profile: `owner_of` falls back to it only for the actions this
        // walk never builds, so a cfgd answer here is a cfgd answer.
        let declaring = Owner::profile("work");
        for (platform, home) in cases {
            for probe in &probes {
                let separator = path_separator(platform);
                let env = vec![ev("PATH", &format!("$HOME/.cargo/bin{separator}$PATH"))];
                let dirs = dirs(&crate::to_posix_string(home));
                let origins = EnvOrigins::default();
                // Every scope, not just the superset: a future arm gated on a
                // narrower scope must classify too.
                for scope in [EnvScope::All, EnvScope::Login, EnvScope::Interactive] {
                    for target in env_targets(
                        EnvContent::of(
                            &crate::reconciler::LayeredEnv::for_test(&env, &[], &origins),
                            &dirs,
                        ),
                        scope,
                        home,
                        probe,
                        platform,
                    )
                    .unwrap()
                    {
                        // The recorded id is `to_posix_string(path)` for both verbs
                        // (`format_action_description`'s env arms), so the walk
                        // folds the same way before asking.
                        // The action the planner really builds from this
                        // target, so the owner half is asked of the same value
                        // `Phase::from_actions` groups on.
                        let (id, expected, action) = match target {
                            EnvTarget::ManagedFile {
                                path,
                                content,
                                rendered,
                            } => {
                                writes += 1;
                                (
                                    crate::to_posix_string(&path),
                                    ENV_VERB_WRITE,
                                    Action::Env(EnvAction::WriteEnvFile {
                                        path,
                                        content,
                                        vars: rendered.vars,
                                        aliases: rendered.aliases,
                                    }),
                                )
                            }
                            EnvTarget::SourceLine { rc_path, line } => {
                                injects += 1;
                                (
                                    crate::to_posix_string(&rc_path),
                                    ENV_VERB_INJECT,
                                    Action::Env(EnvAction::InjectSourceLine { rc_path, line }),
                                )
                            }
                            EnvTarget::LiveSession { vars } => {
                                sessions += 1;
                                assert_eq!(
                                    owner_of(
                                        &Action::Env(EnvAction::RefreshLiveSession { vars }),
                                        &declaring
                                    )
                                    .token(),
                                    Owner::cfgd(SESSION_GROUP).token(),
                                    "the live-session broadcast is the session group's"
                                );
                                continue;
                            }
                        };
                        assert_eq!(
                            recorded_env_method(&id),
                            expected,
                            "{id} classifies under the verb that produced it"
                        );
                        let group = if expected == ENV_VERB_WRITE {
                            ENV_GROUP
                        } else {
                            SHELL_GROUP
                        };
                        assert_eq!(
                            owner_of(&action, &declaring).token(),
                            Owner::cfgd(group).token(),
                            "{id} is owned by the group its verb belongs to"
                        );
                    }
                }
            }
        }
        assert!(
            writes >= 6 && injects >= 6 && sessions >= 1,
            "the walk no longer reaches every verb's members \
             ({writes} writes, {injects} injects, {sessions} sessions)"
        );
    }

    /// The variable an assignment line names, in any dialect this crate
    /// generates. `None` for a line that assigns nothing (the header, a blank,
    /// an `alias`/`abbr`/`Set-Alias`, a plist element).
    fn assigned_variable(line: &str) -> Option<&str> {
        for prefix in ["export ", "set -gx "] {
            if let Some(rest) = line.strip_prefix(prefix) {
                return rest.split(['=', ' ']).next();
            }
        }
        if let Some(rest) = line.strip_prefix("$env:") {
            return rest.split([' ', '=']).next();
        }
        // `environment.d` is bare `KEY=VALUE`; a plist line starts with `<`.
        let (name, _) = line.split_once('=')?;
        (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .then_some(name)
    }

    /// The write's own count and what the session publish says are one number
    /// for a file both producers fed: the row above and the row below are
    /// counting the same variables.
    #[test]
    fn the_written_var_count_matches_the_session_publish() {
        let home = Path::new("/home/tj");
        let targets = unix_targets_for(home, EnvPlatform::Linux);
        let (_, rendered) = managed_file(&targets, ".cfgd.env");
        let published = targets
            .iter()
            .find_map(|t| match t {
                EnvTarget::LiveSession { vars } => Some(vars.len()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a scope of All publishes to the live session"));
        assert_eq!(
            rendered.vars, published,
            "the file's variables and the session publish's are one count"
        );
    }

    /// Every generated env file either renders the layer blocks or is rostered
    /// as a dialect that cannot carry them.
    ///
    /// The population is `env_target_basenames()` narrowed to the files this
    /// engine WRITES, so a sixth generated file joins the walk with the
    /// dialect that added it, and nothing is classified by omission: it
    /// either carries the blocks or is named in `NO_BLOCKS`, and a `NO_BLOCKS`
    /// name the engine has stopped writing fails here too. `environment.d`
    /// reads `KEY=VALUE` with no documented last-wins for a repeated key, and
    /// a LaunchAgent is XML; both publish the winners alone.
    ///
    /// The floor is the (platform, file) MATRIX. A floor over the set of file
    /// names alone would let a fourth platform arm stop producing a name the
    /// other three produce with nothing going red.
    #[test]
    fn every_generated_env_dialect_renders_through_the_one_block_composer() {
        const NO_BLOCKS: [&str; 2] = ["cfgd.conf", MACOS_USER_PLIST_NAME];
        // Which generated file each platform writes: the floor every arm is
        // held to. A dialect that joins one platform adds a row here, and an
        // arm that stops producing one fails on the row it left behind.
        const MATRIX: [(&str, &str); 10] = [
            ("FreeBsd", ".cfgd.env"),
            ("FreeBsd", "cfgd-env.fish"),
            ("Linux", ".cfgd.env"),
            ("Linux", "cfgd-env.fish"),
            ("Linux", "cfgd.conf"),
            ("MacOs", ".cfgd.env"),
            ("MacOs", "cfgd-env.fish"),
            ("MacOs", MACOS_USER_PLIST_NAME),
            ("Windows", ".cfgd-env.ps1"),
            ("Windows", ".cfgd.env"),
        ];
        // The engine's own roster, less the rc files it injects a source line
        // into. Only the blockless names are written down; which dialects must
        // carry blocks is whatever this leaves.
        let mut written: Vec<String> = env_target_basenames()
            .unwrap()
            .into_iter()
            .filter(|name| recorded_env_method(name) == ENV_VERB_WRITE)
            .collect();
        written.sort();
        assert!(
            !written.is_empty(),
            "the engine named no generated file, so this walk would read nothing",
        );
        for name in NO_BLOCKS {
            assert!(
                written.iter().any(|known| known == name),
                "{name} is no longer a file this engine writes: {written:?}",
            );
        }
        // Every optional dialect present, so the walk reaches the fish file and
        // the Git Bash one and reads every target it claims.
        let probe = EnvHostProbe {
            shell: "/bin/zsh".to_string(),
            fish_present: true,
            bash_profile_exists: true,
            bash_login_exists: false,
            git_bash_present: true,
            zsh_present: true,
        };
        let mut seen: Vec<(String, String)> = Vec::new();
        for (platform, home) in [
            (EnvPlatform::Linux, Path::new("/home/tj")),
            (EnvPlatform::MacOs, Path::new("/Users/tj")),
            (EnvPlatform::FreeBsd, Path::new("/home/tj")),
            (EnvPlatform::Windows, Path::new("C:/Users/tj")),
        ] {
            let (layered, path_dirs) =
                crate::test_helpers::layered_fixture(&crate::to_posix_string(home));
            for target in env_targets(
                EnvContent::of(&layered, &path_dirs),
                EnvScope::All,
                home,
                &probe,
                platform,
            )
            .unwrap()
            {
                let EnvTarget::ManagedFile { path, content, .. } = target else {
                    continue;
                };
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                if NO_BLOCKS.contains(&name.as_str()) {
                    assert!(
                        !content.contains("\n# profile: ") && !content.contains("\n# module: "),
                        "{name} is rostered blockless yet renders layer blocks:\n{content}",
                    );
                } else {
                    assert!(
                        content.contains("\n# profile: work (priority 1000)\n")
                            && content.contains("\n# module: nvim\n"),
                        "{name} renders no layer blocks:\n{content}",
                    );
                }
                let row = (format!("{platform:?}"), name);
                if !seen.contains(&row) {
                    seen.push(row);
                }
            }
        }
        seen.sort();
        let expected: Vec<(String, String)> = MATRIX
            .iter()
            .map(|(platform, name)| ((*platform).to_string(), (*name).to_string()))
            .collect();
        assert_eq!(
            seen, expected,
            "the walk read a different (platform, file) matrix than this pin's floor",
        );
        // And the names in that matrix are exactly the ones the engine rosters,
        // so a sixth dialect cannot be held by a floor that never heard of it.
        let mut names: Vec<String> = seen.into_iter().map(|(_, name)| name).collect();
        names.sort();
        names.dedup();
        assert_eq!(
            names, written,
            "the matrix and the engine's own roster name different files",
        );
    }
}
