//! The edits a config makes to files, for the files it also deploys whole.
//!
//! One path can hold both: a profile copies a file and a module patches it, or
//! the profile deploys the rc file that gets cfgd's source line. What such a file
//! holds after an apply is the whole content with the edits made to it, so every
//! comparison of a whole entry against the machine asks [`DeclaredEdits::settled`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::{FileStrategy, PatchSpec, ResolvedProfile};
use crate::errors::Result;
use crate::modules::{ResolvedFile, ResolvedModule};
use crate::providers::FileAction;
use crate::state::StateStore;

use super::env_files::merge_source_line;
use super::patch::{PatchBinding, compute_patched};
use super::types::{Action, EnvAction, ModuleActionKind, ReconcileContext};

#[derive(Debug)]
enum Edit {
    Patch(PatchSpec, Arc<PatchBinding>),
    SourceLine(String),
}

impl Edit {
    /// `content` with this edit made to it, `None` where that cannot be told.
    fn applied(&self, target: &Path, content: &str) -> Option<String> {
        match self {
            Edit::Patch(spec, binding) => {
                compute_patched(content, spec, target, &binding.context()).ok()
            }
            Edit::SourceLine(line) => {
                Some(merge_source_line(content, line).unwrap_or_else(|| content.to_string()))
            }
        }
    }
}

/// Every edit a config makes, by the file it is made to, in the order an apply
/// makes them. The default holds none.
#[derive(Debug, Default)]
pub struct DeclaredEdits {
    by_target: HashMap<String, Vec<Edit>>,
}

impl DeclaredEdits {
    /// The edits of the profile, its modules and its shell variables. A run that
    /// leaves the active profile out reads that profile's as well, since the file
    /// on the machine holds them.
    ///
    /// Patches need `config_dir`, and are left out without it. `state` holds the
    /// recorded directories of the package managers, which alone can put the
    /// source line in an rc file.
    ///
    /// # Errors
    ///
    /// A `~` target names a home that does not resolve, or the environment of a
    /// patch script cannot be built.
    pub fn of(
        state: Option<&StateStore>,
        config_dir: Option<&Path>,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Self> {
        let context = ReconcileContext::Apply;
        let whole = resolved.merged.left_out.as_deref().unwrap_or(resolved);
        let mut edits = Self::default();
        let mut patched = whole
            .merged
            .files
            .managed
            .iter()
            .filter_map(|file| Some((&file.target, file.patch.as_ref()?)))
            .peekable();
        if let Some(dir) = config_dir
            && patched.peek().is_some()
        {
            let binding = Arc::new(PatchBinding::profile(dir, whole.profile_name(), context)?);
            for (target, spec) in patched {
                let target = crate::expand_tilde(target, crate::FILE_TARGET_ROLE)?;
                edits.add(&target, Edit::Patch(spec.clone(), binding.clone()));
            }
        }
        for (rc_path, line) in super::env::source_lines(state, whole, modules)? {
            edits.add(&rc_path, Edit::SourceLine(line));
        }
        let mut by_name: Vec<&ResolvedModule> = modules
            .iter()
            .filter(|module| module.platform_skip_reason.is_none())
            .filter(|module| module.files.iter().any(|file| file.patch.is_some()))
            .collect();
        by_name.sort_by(|a, b| a.name.cmp(&b.name));
        for module in by_name {
            let Some(dir) = config_dir else { break };
            let binding = PatchBinding::module(dir, whole.profile_name(), context, module)?;
            let binding = Arc::new(binding);
            for file in &module.files {
                if let Some(spec) = &file.patch {
                    edits.add(&file.target, Edit::Patch(spec.clone(), binding.clone()));
                }
            }
        }
        Ok(edits)
    }

    fn add(&mut self, target: &Path, edit: Edit) {
        let key = crate::to_posix_fs_key(target);
        self.by_target.entry(key).or_default().push(edit);
    }

    fn at(&self, target: &Path) -> &[Edit] {
        self.by_target
            .get(&crate::to_posix_fs_key(target))
            .map_or(&[], Vec::as_slice)
    }

    /// Whether the config edits the file at `target`.
    pub fn touch(&self, target: &Path) -> bool {
        !self.at(target).is_empty()
    }

    /// Whether `held`, the content of `target`, is what deploying `whole` there
    /// leaves: `whole` itself, or `whole` with the edits `held` already has. An
    /// edit it lacks is planned on its own, and writes nothing else again.
    pub fn settled(&self, target: &Path, whole: &[u8], held: &[u8]) -> bool {
        if whole == held {
            return true;
        }
        let edits = self.at(target);
        if edits.is_empty() {
            return false;
        }
        let (Ok(whole), Ok(held)) = (std::str::from_utf8(whole), std::str::from_utf8(held)) else {
            return false;
        };
        let mut content = whole.to_string();
        for edit in edits {
            if edit.applied(target, held).as_deref() != Some(held) {
                continue;
            }
            match edit.applied(target, &content) {
                Some(edited) => content = edited,
                None => return false,
            }
        }
        content == held
    }

    /// Whether an edit is what took the hard link to `source` off `target`: an edit
    /// replaces the file, so an edited one cannot stay linked.
    pub fn unlinked(&self, source: &Path, target: &Path) -> bool {
        if !self.touch(target) || target.is_symlink() {
            return false;
        }
        let (Ok(whole), Ok(held)) = (std::fs::read(source), std::fs::read(target)) else {
            return false;
        };
        whole != held && self.settled(target, &whole, &held)
    }

    /// What `target` holds once `whole` is deployed there and edited, `None` where
    /// an edit cannot be made to it.
    pub fn over(&self, target: &Path, whole: &str) -> Option<String> {
        self.at(target)
            .iter()
            .try_fold(whole.to_string(), |content, edit| {
                edit.applied(target, &content)
            })
    }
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
    pub(super) fn of_file_actions(actions: &[FileAction]) -> Self {
        Self(actions.iter().filter_map(whole_write).collect())
    }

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
        self.sources(path).next().is_some()
    }

    fn sources<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a (PathBuf, PathBuf)> {
        self.0
            .iter()
            .filter(move |(source, target)| deploys_file(source, target, path))
    }

    /// Whether writing the file at `path` whole takes an edit away, `edited` being
    /// what that edit makes of a content: one of the sources lacks it, or is
    /// rendered and so cannot say.
    pub(super) fn undo(&self, path: &Path, edited: impl Fn(&str) -> Option<String>) -> bool {
        self.sources(path).any(|(source, target)| {
            let inside = path.strip_prefix(target).unwrap_or(Path::new(""));
            let file = match inside.as_os_str().is_empty() {
                true => source.clone(),
                false => source.join(inside),
            };
            crate::is_tera_template(&file)
                || !std::fs::read_to_string(&file)
                    .is_ok_and(|content| edited(&content).as_ref() == Some(&content))
        })
    }
}

fn whole_write(action: &FileAction) -> Option<(PathBuf, PathBuf)> {
    match action {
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
        } if *strategy != FileStrategy::Patch => Some((source.clone(), target.clone())),
        _ => None,
    }
}

/// What one action does to files, for ordering it among the others.
#[derive(Default)]
struct Touches {
    whole: WholeWrites,
    edits: Vec<PathBuf>,
    mode: Option<PathBuf>,
}

impl Touches {
    fn of(action: &Action) -> Self {
        let mut touches = Self::default();
        match action {
            Action::File(FileAction::SetPermissions { target, .. }) => {
                touches.mode = Some(target.clone());
            }
            Action::File(
                file @ (FileAction::Create { target, .. } | FileAction::Update { target, .. }),
            ) => match whole_write(file) {
                Some(write) => touches.whole.0.push(write),
                None => touches.edits.push(target.clone()),
            },
            Action::Env(EnvAction::InjectSourceLine { rc_path, .. }) => {
                touches.edits.push(rc_path.clone());
            }
            Action::Module(module) => {
                if let ModuleActionKind::DeployFiles { files, .. } = &module.kind {
                    touches.whole.add_module_files(files);
                    let edits = files.iter().filter(|file| file.patch.is_some());
                    touches.edits.extend(edits.map(|file| file.target.clone()));
                }
            }
            _ => {}
        }
        touches
    }
}

/// `actions` in the order they run: an edit waits for every whole write of the
/// same file, and a mode for every write of its file. All others keep their
/// place, and with no such edit the order is the given one. Two actions that each
/// edit a file the other writes whole run in the given order.
pub(super) fn whole_before_edits<T>(actions: Vec<T>, action: impl Fn(&T) -> &Action) -> Vec<T> {
    let touches: Vec<Touches> = actions.iter().map(|a| Touches::of(action(a))).collect();
    let edits_over = |i: usize, j: usize| {
        let edits = &touches[i].edits;
        i != j && edits.iter().any(|path| touches[j].whole.cover(path))
    };
    let edited: HashSet<usize> = (0..actions.len())
        .filter(|&i| (0..actions.len()).any(|j| edits_over(i, j)))
        .collect();
    if edited.is_empty() {
        return actions;
    }
    let waits_for = |i: usize, j: usize| {
        edits_over(i, j)
            || (i != j
                && touches[i].mode.as_ref().is_some_and(|path| {
                    touches[j].whole.cover(path) || touches[j].edits.contains(path)
                }))
    };
    let waits: Vec<Vec<usize>> = (0..actions.len())
        .map(|i| (0..actions.len()).filter(|&j| waits_for(i, j)).collect())
        .collect();
    let mut left: Vec<(usize, T)> = actions.into_iter().enumerate().collect();
    let mut ordered = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|(i, _)| !left.iter().any(|(j, _)| waits[*i].contains(j)))
            .unwrap_or(0);
        ordered.push(left.remove(ready).1);
    }
    ordered
}
