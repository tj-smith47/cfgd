//! The files a config deploys whole, and what else it may do to them.
//!
//! A patch of such a file is refused. An rc file still gets cfgd's source line, so
//! what it holds after an apply is the whole content with the line added, and every
//! comparison of a whole entry against the machine asks [`WholeFiles::holds`].

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::PathDisplayExt;
use crate::config::{FileStrategy, LOCAL_LAYER, ProfileLayer, ResolvedProfile};
use crate::errors::{ConfigError, Result};
use crate::modules::{ResolvedFile, ResolvedModule};
use crate::providers::FileAction;
use crate::state::StateStore;

use super::env_files::merge_source_line;
use super::types::{Action, ModuleActionKind};

/// The lines cfgd adds to each rc file, for the rc files the config also deploys
/// whole: the one that loads its env file and, on macOS, the one that loads what
/// `spec.system.environment` sets. The default adds none.
#[derive(Debug, Default)]
pub struct WholeFiles {
    source_lines: Vec<(PathBuf, String)>,
    patched_apart: HashSet<PathBuf>,
}

impl WholeFiles {
    /// Read off the profile, its modules and its shell variables. A run that leaves
    /// the active profile out reads that profile and its modules as well, since the
    /// files on the machine are theirs too.
    ///
    /// `state` holds the recorded directories of the package managers, which alone
    /// can put the source line in an rc file. `None` is for a caller that wants the
    /// refusal alone. An entry that declares no strategy deploys under
    /// `default_strategy`, the configured one.
    ///
    /// # Errors
    ///
    /// The config patches a file it also deploys whole
    /// ([`ConfigError::PatchedWholeFile`]), or a `~` target names a home that does
    /// not resolve.
    pub fn of(
        state: Option<&StateStore>,
        config_dir: &Path,
        default_strategy: FileStrategy,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Self> {
        let (profile, active) = active_config(resolved, modules);
        let declared = DeclaredFiles::read(config_dir, default_strategy, profile, &active)?;
        let patched_apart = declared.patched_apart();
        declared.refuse_patched_whole()?;
        Ok(Self {
            source_lines: Self::lines_of(state, resolved, modules)?,
            patched_apart,
        })
    }

    /// [`Self::of`] for a run whose plan has already asked it.
    pub(super) fn of_checked(
        state: &StateStore,
        config_dir: &Path,
        default_strategy: FileStrategy,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Self> {
        let (profile, active) = active_config(resolved, modules);
        let declared = DeclaredFiles::read(config_dir, default_strategy, profile, &active)?;
        Ok(Self {
            source_lines: Self::lines_of(Some(state), resolved, modules)?,
            patched_apart: declared.patched_apart(),
        })
    }

    /// Whether the file at `path` is a patch's alone although it stands in a copied
    /// directory whose source has a file of that name: the config patches that name
    /// through a link to the same source, so the source's file is what the other
    /// patch made. The copy leaves it out, and so does every comparison of the copy.
    pub fn is_patched_apart(&self, path: &Path) -> bool {
        !self.patched_apart.is_empty()
            && (self.patched_apart).contains(&crate::lexically_normalized(path))
    }

    fn lines_of(
        state: Option<&StateStore>,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Vec<(PathBuf, String)>> {
        let (profile, modules) = env_config(resolved, modules);
        let path_dirs = match (state, &resolved.merged.left_out) {
            (None, _) => Vec::new(),
            // The packages of a profile left out are not resolved, so none of them
            // says which of the recorded managers it still uses.
            (Some(state), Some(_)) => super::env::collect_recorded_path_dirs(state, None),
            (Some(state), None) => {
                super::env::recorded_manager_path_dirs(state, &resolved.merged, &modules)
            }
        };
        let mut source_lines = super::env::source_lines(&path_dirs, profile, &modules)?;
        let (system, _) = crate::effective::effective_system_map(&profile.merged, &modules);
        source_lines.extend(super::env::system_env_loader_line(&system));
        let left_out = resolved.merged.left_out.as_deref();
        for held in left_out
            .iter()
            .filter_map(|left| left.unread_profile.as_ref())
            .flatten()
        {
            if !source_lines.contains(held) {
                source_lines.push(held.clone());
            }
        }
        Ok(source_lines)
    }

    fn lines(&self, target: &Path) -> impl Iterator<Item = &str> {
        let lines = self.source_lines.iter();
        lines
            .filter(move |(rc_path, _)| rc_path == target)
            .map(|(_, line)| line.as_str())
    }

    /// Whether cfgd adds a source line to the file at `target`.
    pub fn adds_line_to(&self, target: &Path) -> bool {
        self.lines(target).next().is_some()
    }

    /// `whole` as `target` holds it once cfgd's lines are added.
    pub fn with_line<'c>(&self, target: &Path, whole: &'c str) -> Cow<'c, str> {
        merged_lines(whole, self.lines(target))
    }

    /// Whether `held`, the content of `target`, is what deploying `whole` there
    /// leaves: `whole` itself, or `whole` with any of cfgd's lines, in the order
    /// they were added. A missing line is planned on its own, and writes nothing
    /// else again.
    pub fn holds(&self, target: &Path, whole: &[u8], held: &[u8]) -> bool {
        if whole == held {
            return true;
        }
        let (true, Ok(whole), Ok(held)) = (
            self.adds_line_to(target),
            std::str::from_utf8(whole),
            std::str::from_utf8(held),
        ) else {
            return false;
        };
        let mut present: Vec<(usize, &str)> = (self.lines(target))
            .filter_map(|line| Some((held.find(line)?, line)))
            .collect();
        present.sort_unstable();
        merged_lines(whole, present.into_iter().map(|(_, line)| line)) == held
    }

    /// Whether cfgd's line is what took the hard link to `source` off `target`: the
    /// write that adds it replaces the file, which cannot stay linked.
    pub fn unlinked(&self, source: &Path, target: &Path) -> bool {
        if !self.adds_line_to(target) || target.is_symlink() {
            return false;
        }
        let (Ok(whole), Ok(held)) = (std::fs::read(source), std::fs::read(target)) else {
            return false;
        };
        whole != held && self.holds(target, &whole, &held)
    }

    /// The rc files among `writes`, each with its line, which that write took out.
    pub(super) fn due_after(&self, writes: &WholeWrites) -> Vec<&(PathBuf, String)> {
        let lines = self.source_lines.iter();
        lines.filter(|(rc_path, _)| writes.cover(rc_path)).collect()
    }
}

fn merged_lines<'c, 'l>(whole: &'c str, lines: impl Iterator<Item = &'l str>) -> Cow<'c, str> {
    lines.fold(
        Cow::Borrowed(whole),
        |content, line| match merge_source_line(&content, line) {
            Some(added) => Cow::Owned(added),
            None => content,
        },
    )
}

impl WholeWrites {
    /// What `action` writes whole. A symlink is left out: a line in the file it
    /// leads to stays.
    pub(super) fn of(action: &Action) -> Self {
        let mut writes = Self::default();
        match action {
            Action::File(
                FileAction::Create {
                    source,
                    target,
                    strategy,
                    ..
                }
                | FileAction::Update {
                    source,
                    target,
                    strategy,
                    ..
                },
            ) if replaces_content(Some(*strategy)) => writes.add(Some(source.clone()), target),
            Action::Module(module) => {
                if let ModuleActionKind::DeployFiles { files, .. } = &module.kind {
                    let replaced = files.iter().filter(|file| replaces_content(file.strategy));
                    writes.add_module_files(replaced);
                }
            }
            _ => {}
        }
        writes
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Whether deploying under `strategy`, which planning has settled, leaves a file of
/// its own at the target.
fn replaces_content(strategy: Option<FileStrategy>) -> bool {
    !matches!(strategy, Some(FileStrategy::Symlink | FileStrategy::Patch))
}

/// The profile this machine runs and every module of it that is known here: those
/// of a profile the run leaves out in the order it applies them, each as the run
/// resolved it where the run names it too, then what the run alone has.
pub(super) fn active_config<'r>(
    resolved: &'r ResolvedProfile,
    modules: &'r [ResolvedModule],
) -> (&'r ResolvedProfile, Cow<'r, [ResolvedModule]>) {
    let Some(left_out) = resolved.merged.left_out.as_deref() else {
        return (resolved, Cow::Borrowed(modules));
    };
    let named = |of: &'r [ResolvedModule], name: &str| of.iter().find(|own| own.name == name);
    let mut all: Vec<ResolvedModule> = (left_out.modules.iter())
        .map(|module| named(modules, &module.name).unwrap_or(module).clone())
        .collect();
    let alone = modules.iter();
    all.extend(
        alone
            .filter(|module| named(&left_out.modules, &module.name).is_none())
            .cloned(),
    );
    (&left_out.profile, Cow::Owned(all))
}

/// [`active_config`] with the modules applied by name beside that profile, whose
/// variables the env files hold as well.
pub(super) fn env_config<'r>(
    resolved: &'r ResolvedProfile,
    modules: &'r [ResolvedModule],
) -> (&'r ResolvedProfile, Cow<'r, [ResolvedModule]>) {
    let (profile, active) = active_config(resolved, modules);
    let Some(left_out) = resolved.merged.left_out.as_deref() else {
        return (profile, active);
    };
    let of_profile = |module: &ResolvedModule| {
        let mut listed = left_out.modules.iter();
        listed.any(|own| own.name == module.name)
    };
    let (mut all, mut alone): (Vec<_>, Vec<_>) =
        active.into_owned().into_iter().partition(of_profile);
    for module in &left_out.applied {
        match alone.iter().position(|own| own.name == module.name) {
            Some(at) => all.push(alone.remove(at)),
            None => all.push(module.clone()),
        }
    }
    all.append(&mut alone);
    (profile, Cow::Owned(all))
}

/// One entry of the config that writes a file.
struct Entry {
    /// Who declares it and in which file.
    owner: String,
    target: PathBuf,
    /// The file or directory it is a copy of.
    copied_from: Option<PathBuf>,
    /// The one it is a link to. A file below the link is the source's own, which a
    /// patch is written into.
    linked_to: Option<PathBuf>,
}

impl Entry {
    fn new(
        owner: String,
        target: PathBuf,
        source: Option<PathBuf>,
        strategy: FileStrategy,
    ) -> Self {
        let (linked_to, copied_from) = match strategy {
            FileStrategy::Symlink => (source, None),
            _ => (None, source),
        };
        Self {
            owner,
            target,
            copied_from,
            linked_to,
        }
    }
}

/// Every entry of a config that writes a file, split by whether it patches it. A
/// config with no patch has neither.
#[derive(Default)]
struct DeclaredFiles {
    whole: Vec<Entry>,
    patches: Vec<Entry>,
}

impl DeclaredFiles {
    fn read(
        config_dir: &Path,
        default_strategy: FileStrategy,
        profile: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Self> {
        let modules = modules
            .iter()
            .filter(|module| module.platform_skip_reason.is_none());
        let managed = &profile.merged.files.managed;
        let patched_by_module =
            |module: &ResolvedModule| module.files.iter().any(|f| f.patch.is_some());
        if !managed.iter().any(|file| file.patch.is_some())
            && !modules.clone().any(patched_by_module)
        {
            return Ok(Self::default());
        }

        let expanded = |target: &Path| -> Result<PathBuf> {
            let target = crate::expand_tilde(target, crate::FILE_TARGET_ROLE)?;
            Ok(crate::lexically_normalized(&target))
        };
        let (mut whole, mut patches) = (Vec::new(), Vec::new());
        for file in managed {
            let source = crate::resolve_managed_file_source(&file.source, config_dir);
            if file.private && source.as_ref().is_some_and(|source| !source.exists()) {
                continue;
            }
            let declared = |layer: &ProfileLayer| {
                let mut files = layer.spec.files.iter().flat_map(|files| &files.managed);
                files.any(|own| {
                    own.target == file.target && own.patch.is_some() == file.patch.is_some()
                })
            };
            let entries = match file.patch {
                Some(_) => &mut patches,
                None => &mut whole,
            };
            entries.push(Entry::new(
                profile_owner(config_dir, profile, declared),
                expanded(&file.target)?,
                source,
                file.strategy.unwrap_or(default_strategy),
            ));
        }
        for secret in &profile.merged.secrets {
            let Some(target) = &secret.target else {
                continue;
            };
            let declared = |layer: &ProfileLayer| {
                (layer.spec.secrets.iter()).any(|s| s.target == secret.target)
            };
            whole.push(Entry {
                owner: profile_owner(config_dir, profile, declared),
                target: expanded(target)?,
                copied_from: None,
                linked_to: None,
            });
        }
        for module in modules {
            let owner = described("module", &module.name, &module.dir.join("module.yaml"));
            for file in &module.files {
                let entries = match file.patch {
                    Some(_) => &mut patches,
                    None => &mut whole,
                };
                entries.push(Entry::new(
                    owner.clone(),
                    expanded(&file.target)?,
                    Some(file.source.clone()),
                    file.strategy.unwrap_or(default_strategy),
                ));
            }
        }

        // A run of one module reads the modules in another order, and names the same one.
        patches.sort_by(|a, b| a.target.cmp(&b.target));
        Ok(Self { whole, patches })
    }

    /// The files in linked directories' sources that the patches are written into.
    fn patched_through_links(&self) -> HashSet<PathBuf> {
        let linked = |entry: &Entry| Some((entry.linked_to.clone()?, entry.target.clone()));
        let linked: Vec<(PathBuf, PathBuf)> = self.whole.iter().filter_map(linked).collect();
        let below = |patch: &Entry| {
            let sources = linked.iter();
            sources
                .filter_map(|(source, target)| counterpart(source, target, &patch.target))
                .collect::<Vec<_>>()
        };
        self.patches.iter().flat_map(below).collect()
    }

    /// See [`WholeFiles::is_patched_apart`].
    fn patched_apart(&self) -> HashSet<PathBuf> {
        let through_links = self.patched_through_links();
        let apart = |patch: &&Entry| {
            self.whole.iter().any(|entry| {
                (entry.copied_from.as_ref())
                    .and_then(|source| counterpart(source, &entry.target, &patch.target))
                    .is_some_and(|source| through_links.contains(&source))
            })
        };
        let patches = self.patches.iter().filter(apart);
        patches.map(|patch| patch.target.clone()).collect()
    }

    fn refuse_patched_whole(self) -> Result<()> {
        let through_links = self.patched_through_links();
        for patch in self.patches {
            let deploys = |entry: &&Entry| {
                entry.target == patch.target
                    || entry.copied_from.as_ref().is_some_and(|source| {
                        // What a patch put into the source through a link is not the
                        // source's own.
                        deploys_file(source, &entry.target, &patch.target)
                            && !counterpart(source, &entry.target, &patch.target)
                                .is_some_and(|source| through_links.contains(&source))
                    })
            };
            if let Some(entry) = self.whole.iter().find(deploys) {
                return Err(ConfigError::PatchedWholeFile {
                    whole: entry.owner.clone(),
                    patch: patch.owner,
                    path: patch.target.clone(),
                    within: if entry.target == patch.target {
                        String::new()
                    } else {
                        format!(" in {}", entry.target.posix())
                    },
                }
                .into());
            }
        }
        Ok(())
    }
}

/// The file in the directory `source` that `path`, a file below the deployed
/// directory `target`, stands for. `None` for a path that is not below it.
fn counterpart(source: &Path, target: &Path, path: &Path) -> Option<PathBuf> {
    let inside = path.strip_prefix(target).ok()?;
    let below = !inside.as_os_str().is_empty();
    below.then(|| crate::lexically_normalized(&source.join(inside)))
}

/// The targets of `profile` and `modules` that [`WholeFiles::is_patched_apart`]
/// names, by the key a file is recorded under.
pub(super) fn patched_apart_keys(
    config_dir: &Path,
    default_strategy: FileStrategy,
    profile: &ResolvedProfile,
    modules: &[ResolvedModule],
) -> Result<HashSet<String>> {
    let declared = DeclaredFiles::read(config_dir, default_strategy, profile, modules)?;
    let apart = declared.patched_apart();
    Ok(apart.iter().map(crate::to_posix_fs_key).collect())
}

fn described(kind: &str, name: &str, document: &Path) -> String {
    // absolute-path-ok: a human-facing error names the file as the filesystem does
    format!("{kind} '{name}' ({})", document.posix())
}

/// The layer of `profile` whose entry the merge kept, which is the last that
/// `declares` it, with the file it is written in.
fn profile_owner(
    config_dir: &Path,
    profile: &ResolvedProfile,
    declares: impl Fn(&ProfileLayer) -> bool,
) -> String {
    let Some(layer) = profile.layers.iter().rfind(|layer| declares(layer)) else {
        return format!("profile '{}'", profile.profile_name());
    };
    let (source, name) = (layer.source.as_str(), layer.profile_name.as_str());
    let in_profiles = |root: &Path| {
        let profiles = root.join(crate::sources::PROFILES_DIR);
        crate::config::find_profile_path(&profiles, name)
            .unwrap_or_else(|_| crate::config::canonical_profile_path(&profiles, name))
    };
    if source == LOCAL_LAYER {
        return described("profile", name, &in_profiles(config_dir));
    }
    let tier = name
        .strip_prefix(source)
        .and_then(|rest| rest.strip_prefix('/'));
    let document = match (tier, profile.merged.source_dirs.get(source)) {
        // The subscriber writes these in the subscription.
        (Some("overrides"), _) | (_, None) => crate::config::config_document_in(config_dir),
        (Some("locked" | "required" | "recommended"), Some(checkout)) => {
            checkout.join(crate::sources::SOURCE_MANIFEST_FILE)
        }
        (_, Some(checkout)) => in_profiles(checkout),
    };
    described("source", source, &document)
}

/// Whether deploying `source` to `target` writes the file at `path`: `target`
/// itself, or a file in a copied directory that its source holds. The copy skips
/// links, so a file behind one is not written.
fn deploys_file(source: &Path, target: &Path, path: &Path) -> bool {
    let Ok(inside) = path.strip_prefix(target) else {
        return false;
    };
    if inside.as_os_str().is_empty() {
        return true;
    }
    let mut at = source.to_path_buf();
    for part in inside.components() {
        at.push(part);
        if at.is_symlink() {
            return false;
        }
    }
    at.is_file()
}

/// Files and directories written whole, each with the source it is written from.
#[derive(Debug, Default)]
pub(super) struct WholeWrites(Vec<(PathBuf, PathBuf)>);

impl WholeWrites {
    pub(super) fn add_module_files<'f>(
        &mut self,
        files: impl IntoIterator<Item = &'f ResolvedFile>,
    ) {
        let whole = files.into_iter().filter(|file| file.patch.is_none());
        self.0
            .extend(whole.map(|file| (file.source.clone(), file.target.clone())));
    }

    /// Add the write of `source` to `target`. With no `source` to read it covers
    /// nothing.
    pub(super) fn add(&mut self, source: Option<PathBuf>, target: &Path) {
        self.0
            .extend(source.map(|source| (source, target.to_path_buf())));
    }

    /// Whether one of them writes the file at `path`.
    pub(super) fn cover(&self, path: &Path) -> bool {
        (self.0.iter()).any(|(source, target)| deploys_file(source, target, path))
    }
}
