//! Multi-provider agent-skill rendering.
//!
//! A single logical [`crate::generate::SkillModel`] renders to each
//! coding-agent platform's native primitive (Claude Code `SKILL.md`, Gemini TOML
//! command, Copilot prompt file, Codex `AGENTS.md` block, Cursor `.mdc` rule).
//! Each platform implements [`SkillProvider`]; consumers depend on the registry
//! ([`all_skill_providers`]), never on a concrete provider — mirroring the
//! `PackageManager` / `SystemConfigurator` pattern in the parent module.

use std::path::{Path, PathBuf};

use crate::errors::{Result, SkillError};
use crate::generate::{SkillKind, SkillModel};
use crate::{FileLockGuard, acquire_apply_lock, atomic_write_resolved_str, atomic_write_str};

mod body;
mod claude_code;
mod codex;
mod copilot;
mod cursor;
mod gemini;

pub use body::render_skill_body;
pub use claude_code::ClaudeCodeProvider;
pub use codex::CodexProvider;
pub use copilot::CopilotProvider;
pub use cursor::CursorProvider;
pub use gemini::GeminiProvider;

/// Which root a skill is installed under: a single project (CWD) or the user's
/// home configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillScope {
    /// Project-local primitive, rooted at the current working directory.
    Project,
    /// User-global primitive, rooted at the user's home configuration.
    User,
}

/// The result of probing whether a provider's agent is present at a scope.
///
/// Detection never shells out: it uses filesystem checks and/or a PATH lookup via
/// [`crate::command_available`] (never a fork).
/// A given provider may use either or both (claude-code is filesystem-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detection {
    /// The agent is detected at this scope.
    Present,
    /// The agent is not detected; skipped unless the caller forces a write or
    /// names the provider explicitly.
    Absent,
    /// The provider has no primitive at this scope (e.g. Cursor or Copilot at
    /// user scope). The carried string is the human-readable reason.
    Unsupported(String),
}

impl Detection {
    /// `Present` when the agent's config root exists (or its CLI is on PATH),
    /// `Absent` otherwise. The shared reduction every provider's `detect` funnels
    /// its presence check through.
    pub fn present(found: bool) -> Detection {
        if found {
            Detection::Present
        } else {
            Detection::Absent
        }
    }
}

/// A skill rendered into one provider's native format.
///
/// `managed_section` distinguishes the two write strategies: `None` means the
/// provider owns its whole file (overwrite via `atomic_write_str`); `Some` means
/// the skill occupies a delimited block inside a file shared with other content
/// (e.g. `AGENTS.md`), and only that block may be rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedSkill {
    /// Provider-native target path, relative to the scope root.
    pub relative_path: PathBuf,
    /// Fully-rendered native file body. For a managed-section provider this is
    /// the spliced block body alone, not the whole file.
    pub contents: String,
    /// `Some` for a surgical block-edit of a shared file; `None` for a
    /// whole-file provider.
    pub managed_section: Option<ManagedSection>,
}

impl RenderedSkill {
    /// The exact bytes this skill writes when installed into a *fresh* (absent or
    /// empty) target — `contents` for a whole-file provider, or the spliced
    /// managed block for a managed-section provider.
    ///
    /// A managed-section provider's `contents` is empty (its payload lives in the
    /// managed block), so callers that need the on-disk content — the golden gate
    /// in particular — must route through this method rather than reading
    /// `contents` directly, or they would snapshot an empty file. The managed-block
    /// form is produced by the same `splice_block` writer `install` uses, so the
    /// returned bytes cannot drift from a real fresh install.
    pub fn effective_fresh_install(&self) -> String {
        match &self.managed_section {
            None => self.contents.clone(),
            Some(section) => splice_block(None, section),
        }
    }
}

/// What every managed block's opening marker starts with, whatever its kind.
const BLOCK_MARKER_PREFIX: &str = "<!-- cfgd:skill:";

/// The delimiters and body of a cfgd-managed block inside a file shared with
/// other content.
///
/// `install` rewrites only the bytes between `begin` and `end` (inclusive of the
/// markers), preserving every surrounding byte; `remove` excises that same span.
/// The markers carry the kind so multiple skills can coexist in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSection {
    /// The opening marker line, e.g. `<!-- cfgd:skill:module -->`.
    pub begin: String,
    /// The closing marker line, e.g. `<!-- /cfgd:skill:module -->`.
    pub end: String,
    /// The body spliced between the markers (excluding the markers themselves).
    pub body: String,
}

impl ManagedSection {
    /// Build the standard HTML-comment delimiters for a kind and pair them with a
    /// body. The markers match `<!-- cfgd:skill:<token> -->` … `<!-- /cfgd:skill:<token> -->`,
    /// where `<token>` is the kind's [`command_token`](SkillKind::command_token).
    pub fn for_kind(kind: SkillKind, body: impl Into<String>) -> Self {
        let token = kind.command_token();
        Self {
            begin: format!("{BLOCK_MARKER_PREFIX}{token} -->"),
            end: format!("<!-- /cfgd:skill:{token} -->"),
            body: body.into(),
        }
    }

    /// The full block as written into the shared file: begin marker, body, end
    /// marker, each on its own line.
    fn block(&self) -> String {
        format!("{}\n{}\n{}", self.begin, self.body, self.end)
    }
}

/// One installed skill, as reported by [`SkillProvider::list`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledSkill {
    /// The resource kind the skill teaches.
    pub kind: SkillKind,
    /// The provider id that installed it (`SkillProvider::id`).
    pub provider: String,
    /// Absolute path of the installed native file.
    pub path: PathBuf,
    /// The cfgd version stamped into the file at install time, if readable.
    pub cfgd_version: Option<String>,
    /// `true` when the stamped version differs from the running cfgd version.
    pub stale: bool,
}

/// A coding-agent platform that cfgd can author skills for.
///
/// Implementors render a [`SkillModel`] to their native primitive and report
/// presence via [`detect`](SkillProvider::detect). The `install` / `remove` /
/// `list` defaults drive the filesystem I/O over `render` and `target_path`, so a
/// provider need only describe its format and paths.
pub trait SkillProvider: Send + Sync {
    /// Stable provider id, e.g. `"claude-code"`, `"gemini"`.
    fn id(&self) -> &'static str;

    /// Probe whether this provider's agent is present at `scope`. Never shells
    /// out (filesystem + PATH lookup only).
    fn detect(&self, scope: SkillScope) -> Result<Detection>;

    /// The absolute target path for a kind at a scope, or `None` when the
    /// provider has no primitive at that scope.
    fn target_path(&self, kind: SkillKind, scope: SkillScope) -> Result<Option<PathBuf>>;

    /// Render a model to this provider's native file format. Pure: no I/O.
    ///
    /// Fallible because a provider may serialize through a format crate (gemini
    /// uses `toml`): a serialization failure must surface as a [`SkillError`]
    /// rather than degrade to an empty file that would silently install a broken
    /// skill. Whole-file providers that only `format!` are infallible and return
    /// `Ok`.
    /// `scope` decides whether the body embeds the fallback JSON schema — see
    /// [`render_skill_body`] for why a user-scope skill omits it.
    fn render(&self, model: &SkillModel, scope: SkillScope) -> Result<RenderedSkill>;

    /// Render and write the skill for `model.kind` at `scope`, returning the
    /// absolute path written.
    ///
    /// Whole-file providers overwrite atomically. Managed-section providers take
    /// a short advisory lock around the read-modify-write so concurrent
    /// invocations cannot corrupt the block delimiters, then splice only the
    /// cfgd-managed block while preserving every surrounding byte, writing through
    /// a symlink to the file it names.
    fn install(&self, model: &SkillModel, scope: SkillScope) -> Result<PathBuf> {
        let target = self
            .target_path(model.kind, scope)?
            .ok_or_else(|| SkillError::Detect {
                provider: self.id().to_string(),
                message: format!("no target path for {} at {scope:?}", model.kind.as_str()),
            })?;
        let rendered = self.render(model, scope)?;

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(SkillError::Write)?;
        }

        match &rendered.managed_section {
            None => {
                atomic_write_str(&target, &rendered.contents).map_err(SkillError::Write)?;
            }
            Some(section) => {
                let _guard = lock_for(&target)?;
                let existing = read_to_string_optional(&target)?;
                let updated = splice_block(existing.as_deref(), section);
                atomic_write_resolved_str(&target, &updated).map_err(SkillError::Write)?;
            }
        }
        Ok(target)
    }

    /// Remove a previously-installed skill for `kind` at `scope`.
    ///
    /// Whole-file providers delete the file; its directories are [`remove_skill`]'s.
    /// Managed-section providers excise only the cfgd-managed block
    /// under the same advisory lock, leaving surrounding bytes byte-identical, and
    /// delete the file when `install` created it and nothing else is left in it.
    /// Returns the path acted on, or `None` when nothing was installed.
    ///
    /// `cfgd_version` is the running binary's version (see [`SkillProvider::list`]).
    fn remove(
        &self,
        kind: SkillKind,
        scope: SkillScope,
        cfgd_version: &str,
    ) -> Result<Option<PathBuf>> {
        let Some(target) = self.target_path(kind, scope)? else {
            return Ok(None);
        };
        let rendered = self.render(&crate::generate::skill_model_for(kind, cfgd_version), scope)?;

        match &rendered.managed_section {
            None => {
                if !target.exists() {
                    return Ok(None);
                }
                std::fs::remove_file(&target).map_err(SkillError::Write)?;
                Ok(Some(target))
            }
            Some(section) => {
                let _guard = lock_for(&target)?;
                let Some(existing) = read_to_string_optional(&target)? else {
                    return Ok(None);
                };
                match excise_block(&existing, section) {
                    // A link is the user's own, so what it names is emptied and kept.
                    Some(Excised::NothingLeft) if !target.is_symlink() => {
                        std::fs::remove_file(&target).map_err(SkillError::Write)?;
                        Ok(Some(target))
                    }
                    Some(left) => {
                        atomic_write_resolved_str(&target, left.contents())
                            .map_err(SkillError::Write)?;
                        Ok(Some(target))
                    }
                    None => Ok(None),
                }
            }
        }
    }

    /// List the skills this provider has installed at `scope`, comparing each
    /// file's stamped cfgd version to the running version to flag staleness.
    ///
    /// `cfgd_version` is the running binary's `env!("CARGO_PKG_VERSION")`,
    /// passed by the caller — cfgd-core's own crate version is not a valid
    /// substitute because the crates version independently, and a wrong value
    /// here mis-flags every installed skill's staleness.
    fn list(&self, scope: SkillScope, cfgd_version: &str) -> Result<Vec<InstalledSkill>> {
        let running = cfgd_version;
        let mut out = Vec::new();
        for kind in ALL_SKILL_KINDS {
            let Some(target) = self.target_path(kind, scope)? else {
                continue;
            };
            let rendered =
                self.render(&crate::generate::skill_model_for(kind, cfgd_version), scope)?;
            let Some(contents) = read_to_string_optional(&target)? else {
                continue;
            };
            // Every kind of a managed-section provider shares one file, so a
            // kind's stamp is the one inside its own block.
            let installed = match &rendered.managed_section {
                None => contents.as_str(),
                Some(section) => match block_span(&contents, section) {
                    Some((start, end)) => &contents[start..end],
                    None => continue,
                },
            };
            let cfgd_version = parse_version_stamp(installed);
            let stale = cfgd_version
                .as_deref()
                .map(|v| v != running)
                .unwrap_or(false);
            out.push(InstalledSkill {
                kind,
                provider: self.id().to_string(),
                path: target,
                cfgd_version,
                stale,
            });
        }
        Ok(out)
    }
}

/// What a user-scope target is called when no home directory resolves it.
pub(super) const SKILL_ROLE: &str = "user-scope skill";

/// Every author-facing kind a skill can teach, in stable order.
const ALL_SKILL_KINDS: [SkillKind; 6] = [
    SkillKind::Module,
    SkillKind::Profile,
    SkillKind::Source,
    SkillKind::MachineConfig,
    SkillKind::ConfigPolicy,
    SkillKind::ClusterConfigPolicy,
];

/// Acquire the advisory lock guarding a managed-section file's read-modify-write.
///
/// The lock lives in cfgd's owner-private runtime dir — NOT beside the target —
/// keyed by a hash of the absolute target path. Colocating the lock with the
/// target would litter a pid-stamped `apply.lock` in the user's content tree (the
/// codex Project target is `<cwd>/AGENTS.md`, so its parent is the project repo
/// root). Hashing the absolute path means two processes editing the *same* file
/// contend on one lock (preserving the no-delimiter-corruption guarantee) while
/// distinct targets never falsely contend. The path is hashed verbatim, not
/// canonicalized, because the target need not exist yet on a fresh install.
///
/// Dropping the guard removes the lock file and every directory the lock brought
/// into being, so a skill verb leaves only the documented skill paths behind.
fn lock_for(target: &Path) -> Result<SkillLock> {
    let runtime = crate::default_runtime_dir_for(crate::Scope::User)
        .map_err(|e| SkillError::Lock(Box::new(e)))?
        .ok_or_else(|| {
            SkillError::Lock(Box::new(
                crate::errors::ConfigError::HomeUnresolved {
                    path: target.to_path_buf(),
                }
                .into(),
            ))
        })?;
    let key = crate::sha256_hex(crate::to_posix_string(target).as_bytes());
    let keep = runtime
        .ancestors()
        .find(|dir| dir.exists())
        .map(Path::to_path_buf);
    let dir = runtime.join("skill-locks").join(key);
    let guard = acquire_apply_lock(&dir).map_err(|e| SkillError::Lock(Box::new(e)))?;
    Ok(SkillLock {
        guard: Some(guard),
        dir,
        keep,
    })
}

/// The held lock [`lock_for`] returns.
struct SkillLock {
    guard: Option<FileLockGuard>,
    dir: PathBuf,
    /// The deepest directory that stood before the lock was taken.
    keep: Option<PathBuf>,
}

impl Drop for SkillLock {
    fn drop(&mut self) {
        // The file goes while the lock is still held: a contender that opened it
        // finds its path naming nothing and opens a fresh one, and no holder's
        // file can be the one removed. Its directories go after the handle
        // closes, because Windows keeps a deleted file's name until then.
        // Best-effort: `remove_dir` refuses a directory a sibling lock is using.
        let _ = std::fs::remove_file(self.dir.join(crate::APPLY_LOCK_FILENAME));
        drop(self.guard.take());
        for dir in self.dir.ancestors() {
            if self.keep.as_deref() == Some(dir) || std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

/// Read a file to a string, mapping a missing file to `None` and any other I/O
/// error to [`SkillError::Write`].
fn read_to_string_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SkillError::Write(e).into()),
    }
}

/// Splice a managed block into an existing file body. If the block's begin marker
/// is already present, its span is replaced in place; otherwise the block is
/// appended after one newline, whatever the file ends in, which is the newline
/// [`excise_block`] takes out again.
fn splice_block(existing: Option<&str>, section: &ManagedSection) -> String {
    let block = section.block();
    let Some(existing) = existing else {
        return format!("{block}\n");
    };
    match block_span(existing, section) {
        Some((start, end)) => {
            let mut out = String::with_capacity(existing.len() + block.len());
            out.push_str(&existing[..start]);
            out.push_str(&block);
            out.push_str(&existing[end..]);
            out
        }
        None => format!("{existing}\n{block}\n"),
    }
}

/// What a file holds once a managed block is taken out of it.
#[derive(Debug, PartialEq, Eq)]
enum Excised {
    /// The block opened the file and nothing followed it, which is what an
    /// install that created the file leaves.
    NothingLeft,
    /// The bytes around the block.
    Rest(String),
}

impl Excised {
    fn contents(&self) -> &str {
        match self {
            Excised::NothingLeft => "",
            Excised::Rest(rest) => rest,
        }
    }
}

/// Excise a managed block from an existing file body, or `None` if the block is
/// absent. The newline [`splice_block`] put before the block and the one after it
/// go with it; every other byte stays.
fn excise_block(existing: &str, section: &ManagedSection) -> Option<Excised> {
    let (start, end) = block_span(existing, section)?;
    let (before, after) = (&existing[..start], &existing[end..]);
    // An editor that converted the file to CRLF converted both newlines.
    let eol = if after.starts_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut after = after.strip_prefix(eol).unwrap_or(after);
    let next_block = after
        .strip_prefix(eol)
        .filter(|rest| rest.starts_with(BLOCK_MARKER_PREFIX));
    if before.is_empty() {
        // The next block now opens the file cfgd created.
        after = next_block.unwrap_or(after);
        return Some(if after.is_empty() {
            Excised::NothingLeft
        } else {
            Excised::Rest(after.to_string())
        });
    }
    let mut rest = before.strip_suffix(eol).unwrap_or(before).to_string();
    // Text the user wrote below the block stays on a line of its own.
    if !after.is_empty() && next_block.is_none() && !rest.is_empty() && !rest.ends_with('\n') {
        rest.push_str(eol);
    }
    rest.push_str(after);
    Some(Excised::Rest(rest))
}

/// Locate the byte span `[start, end)` of a managed block (begin marker through
/// end marker inclusive) within `haystack`, or `None` if the begin marker is
/// absent or the end marker does not follow it.
///
/// The span opens on the LAST begin marker before that end marker: a begin marker
/// whose end was deleted by hand would otherwise claim everything between it and
/// the next block's end, the user's own text included.
fn block_span(haystack: &str, section: &ManagedSection) -> Option<(usize, usize)> {
    let first = haystack.find(&section.begin)?;
    let end_marker_at = haystack[first..].find(&section.end)? + first;
    let start = haystack[..end_marker_at].rfind(&section.begin)?;
    Some((start, end_marker_at + section.end.len()))
}

/// Extract the `cfgd-version` stamp from a rendered file body, scanning
/// frontmatter keys (`cfgd-version: X`), TOML keys (`cfgd-version = "X"`), and
/// `AGENTS.md` comment lines uniformly. Accepts either a `:` or `=` separator so
/// every provider's native metadata shape is read by the same parser.
///
/// HTML comments are unwrapped first (`<!-- … -->`) so the body's combined
/// `<!-- cfgd-version: X · cfgd-min-version: Y -->` stamp is read by the same
/// parser as the frontmatter/TOML key forms — the codex provider has no native
/// metadata block, so this body stamp is its only version source. Only the first
/// whitespace-delimited token of the value is taken, so a single line carrying
/// both the version and the min-version yields the version alone.
fn parse_version_stamp(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let line = line
            .trim()
            .trim_start_matches("<!--")
            .trim_end_matches("-->")
            .trim()
            .trim_start_matches(['#', '-', ' '])
            .trim();
        let Some(rest) = line.strip_prefix("cfgd-version") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix([':', '=']) else {
            continue;
        };
        let value = value
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['"', '\'']);
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Wrap `body` in a `---`-delimited frontmatter envelope: the provider's native
/// keys (`native_lines`, each WITHOUT a trailing newline), then the shared
/// `cfgd-version` / `cfgd-min-version` stamp keys that `parse_version_stamp` reads
/// back. Single-sources the stamp-key spelling for the frontmatter providers
/// (gemini stamps via TOML, codex via the body comment — neither uses this).
pub(super) fn frontmatter_envelope(
    model: &SkillModel,
    native_lines: &[String],
    body: &str,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("---\n");
    for line in native_lines {
        out.push_str(line);
        out.push('\n');
    }
    let _ = writeln!(out, "cfgd-version: {}", model.schema_snapshot.cfgd_version);
    let _ = writeln!(out, "cfgd-min-version: {}", model.min_cfgd_version);
    out.push_str("---\n\n");
    out.push_str(body);
    out
}

/// Delete the emptied `cfgd-<kind>` directory of a skill installed with no
/// record. Best-effort: a non-empty or shared directory is left alone.
fn remove_empty_skill_dir(target: &Path) {
    if let Some(parent) = target.parent()
        && parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("cfgd-"))
    {
        let _ = std::fs::remove_dir(parent);
    }
}

/// The file in the state directory naming the skill files installed and the
/// directories their installs made.
const CREATED_DIRS_FILENAME: &str = "skill-dirs.json";

/// [`SkillProvider::install`], recording in `state_dir` the skill file and each
/// directory it makes so that [`remove_skill`] can take them away again. An
/// install that fails takes away the ones it made. Writing over a skill already
/// there changes no record. With no `state_dir`, or one that cannot be written,
/// the skill is installed and nothing is recorded.
pub fn install_skill(
    provider: &dyn SkillProvider,
    model: &SkillModel,
    scope: SkillScope,
    state_dir: Option<&Path>,
) -> Result<PathBuf> {
    let target = provider.target_path(model.kind, scope)?;
    let fresh = target.filter(|target| !target.exists());
    if let Some(target) = &fresh {
        let missing: Vec<PathBuf> = target
            .ancestors()
            .skip(1)
            .take_while(|dir| !dir.exists())
            .map(Path::to_path_buf)
            .collect();
        update_created_dirs(state_dir, |created| {
            // A directory recorded above a skill file that is gone may have been
            // deleted and made again by the user. Only another recorded skill
            // still below it says it is the one an install made.
            created.retain(|path| path.exists());
            let recorded = created.clone();
            created.retain(|dir| {
                !target.starts_with(dir)
                    || recorded
                        .iter()
                        .any(|file| file.starts_with(dir) && file.is_file())
            });
            created.extend(missing);
            created.insert(target.clone());
        });
    }
    let installed = provider.install(model, scope);
    if installed.is_err()
        && let Some(target) = &fresh
    {
        remove_created_dirs(target, state_dir);
    }
    installed
}

/// [`SkillProvider::remove`], then every directory [`install_skill`] recorded for
/// the deleted file that is now empty. A directory that stood before the install
/// stays, empty or not. A skill installed with no record loses an empty
/// `cfgd-<kind>` directory, which its name says is cfgd's.
pub fn remove_skill(
    provider: &dyn SkillProvider,
    kind: SkillKind,
    scope: SkillScope,
    cfgd_version: &str,
    state_dir: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let removed = provider.remove(kind, scope, cfgd_version)?;
    if let Some(target) = &removed
        && !target.exists()
        && !remove_created_dirs(target, state_dir)
    {
        remove_empty_skill_dir(target);
    }
    Ok(removed)
}

/// Delete the recorded directories above `target`, innermost first, up to the
/// first that is not recorded or still holds something. Returns `false` when
/// `target`'s install has no record; a record that cannot be read may hold one.
fn remove_created_dirs(target: &Path, state_dir: Option<&Path>) -> bool {
    let mut recorded = false;
    let readable = update_created_dirs(state_dir, |created| {
        recorded = created.remove(target);
        for dir in target.ancestors().skip(1) {
            if !created.contains(dir) || (std::fs::remove_dir(dir).is_err() && dir.exists()) {
                break;
            }
            created.remove(dir);
        }
    });
    recorded || !readable
}

/// Rewrite the record of created directories under its lock. The file goes with
/// its last entry. Returns `false` when the record could not be read or written,
/// which is logged.
fn update_created_dirs(
    state_dir: Option<&Path>,
    change: impl FnOnce(&mut std::collections::BTreeSet<PathBuf>),
) -> bool {
    let Some(state_dir) = state_dir else {
        return true;
    };
    let path = state_dir.join(CREATED_DIRS_FILENAME);
    let update = || -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _guard = lock_for(&path)?;
        let before: std::collections::BTreeSet<PathBuf> = match read_to_string_optional(&path)? {
            Some(text) => serde_json::from_str(&text)?,
            None => Default::default(),
        };
        let mut created = before.clone();
        change(&mut created);
        if created == before {
            return Ok(());
        }
        if created.is_empty() {
            std::fs::remove_file(&path)?;
        } else {
            crate::ensure_parent_dir(&path)?;
            atomic_write_str(&path, &serde_json::to_string_pretty(&created)?)?;
        }
        Ok(())
    };
    let updated = update();
    if let Err(e) = &updated {
        tracing::warn!(path = %crate::to_posix_string(&path), error = %e, "cannot record the directories a skill install made");
    }
    updated.is_ok()
}

/// Every concrete skill provider, in stable order. Consumers iterate this rather
/// than naming a provider directly.
pub fn all_skill_providers() -> Vec<Box<dyn SkillProvider>> {
    vec![
        Box::new(ClaudeCodeProvider),
        Box::new(GeminiProvider),
        Box::new(CopilotProvider),
        Box::new(CodexProvider),
        Box::new(CursorProvider),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_lists_five_providers() {
        let ids: Vec<&str> = all_skill_providers().iter().map(|p| p.id()).collect();
        for id in ["claude-code", "gemini", "copilot", "codex", "cursor"] {
            assert!(ids.contains(&id), "missing provider {id}");
        }
    }

    fn module_section() -> ManagedSection {
        ManagedSection::for_kind(SkillKind::Module, "MODULE GUIDANCE")
    }

    #[test]
    fn splice_block_is_idempotent() {
        let section = module_section();
        let user = "# My AGENTS.md\n\nSome existing guidance.\n";
        let once = splice_block(Some(user), &section);
        let twice = splice_block(Some(&once), &section);
        assert_eq!(once, twice, "re-splicing the same block must be a no-op");
        assert!(once.contains(&section.begin) && once.contains(&section.end));
        assert!(once.contains("MODULE GUIDANCE"));
    }

    fn excised(contents: &str, section: &ManagedSection) -> String {
        match excise_block(contents, section).expect("block was present") {
            Excised::Rest(rest) => rest,
            Excised::NothingLeft => panic!("something is left of {contents:?}"),
        }
    }

    #[test]
    fn splice_then_excise_gives_back_every_byte_of_the_file() {
        let (module, profile) = (
            module_section(),
            ManagedSection::for_kind(SkillKind::Profile, "PROFILE GUIDANCE"),
        );
        for user in [
            "",
            "\n",
            "# mine\n\nkeep this\n",
            "# mine\n\nkeep this",
            "# mine\n\nkeep this\n\n\n",
            "# mine\r\n\r\nkeep this\r\n",
        ] {
            let one = splice_block(Some(user), &module);
            assert!(one.contains("\n<!-- cfgd:skill:module -->\n"), "{one:?}");
            assert_eq!(excised(&one, &module), user, "one block over {user:?}");

            let two = splice_block(Some(&one), &profile);
            let first_out = excised(&two, &module);
            assert_eq!(first_out, splice_block(Some(user), &profile));
            assert_eq!(excised(&first_out, &profile), user, "module out first");
            let last_out = excised(&two, &profile);
            assert_eq!(excised(&last_out, &module), user, "profile out first");
        }
    }

    #[test]
    fn text_written_below_a_block_keeps_a_line_of_its_own() {
        let section = module_section();
        for (user, below, left) in [
            ("mine", "below\n", "mine\nbelow\n"),
            ("mine\n", "below\n", "mine\nbelow\n"),
            ("mine", "\nbelow\n", "mine\n\nbelow\n"),
        ] {
            let edited = splice_block(Some(user), &section) + below;
            assert_eq!(excised(&edited, &section), left, "{user:?} above {below:?}");
        }
        let created = splice_block(None, &section) + "\nbelow\n";
        assert_eq!(excised(&created, &section), "\nbelow\n");
    }

    #[test]
    fn a_file_converted_to_crlf_gives_back_the_users_own_lines() {
        let section = module_section();
        let converted = splice_block(Some("mine\n"), &section).replace('\n', "\r\n");
        assert_eq!(excised(&converted, &section), "mine\r\n");
    }

    #[test]
    fn a_begin_marker_with_no_end_claims_none_of_the_users_text() {
        let section = module_section();
        let broken = format!("{}\nkeep this\n", section.begin);
        let installed = splice_block(Some(&broken), &section);
        let updated = splice_block(Some(&installed), &section);
        assert_eq!(installed, updated);
        assert_eq!(excised(&updated, &section), broken);
    }

    #[test]
    fn splice_into_no_file_then_excise_leaves_nothing() {
        let (module, profile) = (
            module_section(),
            ManagedSection::for_kind(SkillKind::Profile, "PROFILE GUIDANCE"),
        );
        let one = splice_block(None, &module);
        assert!(one.contains("MODULE GUIDANCE"));
        assert_eq!(excise_block(&one, &module), Some(Excised::NothingLeft));

        // Whichever block goes first, the other then holds the whole file.
        let two = splice_block(Some(&one), &profile);
        for (first, second) in [(&module, &profile), (&profile, &module)] {
            let left = excised(&two, first);
            assert_eq!(excise_block(&left, second), Some(Excised::NothingLeft));
        }
    }

    #[test]
    fn excise_and_span_on_absent_block_return_none() {
        let section = module_section();
        let user = "# My AGENTS.md\n\nNo cfgd block here.\n";
        assert!(block_span(user, &section).is_none());
        assert!(excise_block(user, &section).is_none());
    }

    #[test]
    fn parse_version_stamp_well_formed() {
        // Frontmatter / TOML key shapes.
        assert_eq!(
            parse_version_stamp("---\ncfgd-version: 0.4.0\nname: x\n---\n"),
            Some("0.4.0".to_string())
        );
        assert_eq!(
            parse_version_stamp("cfgd-version = \"1.2.3\"\n"),
            Some("1.2.3".to_string())
        );
        // AGENTS.md comment-line shape.
        assert_eq!(
            parse_version_stamp("# cfgd-version: 9.9.0\n"),
            Some("9.9.0".to_string())
        );
        // The codex body stamp: an HTML comment carrying BOTH versions on one
        // line. The HTML wrapper is unwrapped and only the first token taken, so
        // the version (not the min-version that follows it) is returned.
        assert_eq!(
            parse_version_stamp("<!-- cfgd-version: 9.9.0 · cfgd-min-version: 9.9.0 -->\n"),
            Some("9.9.0".to_string())
        );
    }

    #[test]
    fn parse_version_stamp_missing_or_garbled_is_none() {
        assert_eq!(parse_version_stamp(""), None);
        assert_eq!(parse_version_stamp("no stamp anywhere\n"), None);
        // Key present but no value.
        assert_eq!(parse_version_stamp("cfgd-version:\n"), None);
        assert_eq!(parse_version_stamp("cfgd-version: \"\"\n"), None);
    }
}
