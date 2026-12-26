use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Printer, Role};
use cfgd_core::reconciler::KeptFile;
use cfgd_core::state::{ManagedResource, StateStore};

use super::*;

/// Why a deployed file outlives the source that delivered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// The bytes on disk are no longer the ones cfgd recorded.
    Modified,
    /// cfgd holds no record of the bytes it deployed.
    Unrecorded,
}

/// What removing a source or a module does with each file it deployed.
#[derive(Default)]
pub(crate) struct DeployedFiles {
    /// Files still holding what cfgd deployed, to delete or restore.
    going: Vec<String>,
    kept: Vec<(String, Kept)>,
    /// Files another part of the config still declares.
    wanted: Vec<String>,
    /// Directories cfgd deploys from: a source's checkout, or the config
    /// directory with its modules and the caches. A link that cfgd deployed into
    /// one goes whatever its destination holds now, which is not deleted.
    own: Vec<PathBuf>,
    /// Files inside a directory in `going` that stay where they are.
    spared: HashSet<String>,
    /// Modules nothing declares once the source is gone.
    modules: Vec<String>,
    still_declared: StillDeclared,
}

/// What the rest of the config declares.
#[derive(Default)]
pub(super) struct StillDeclared {
    files: HashSet<String>,
    modules: HashSet<String>,
    /// The layer declaring each row asked about, under its type and id.
    owners: HashMap<(String, String), String>,
}

fn names_module(r: &ManagedResource) -> Option<&str> {
    (r.resource_type == "module").then(|| cfgd_core::reconciler::module_row_owner(&r.resource_id))
}

impl DeployedFiles {
    /// Judge every file behind `resources`, touching none of them.
    ///
    /// # Errors
    ///
    /// The config left after the removal does not resolve. Whether another layer
    /// still wants a file is then unknown.
    pub(super) fn judge(
        run: &RunContext<'_>,
        state: &StateStore,
        name: &str,
        resources: &[ManagedResource],
        checkout: &Path,
    ) -> anyhow::Result<Self> {
        if resources.is_empty() {
            return Ok(Self::default());
        }
        let deletes_files = resources
            .iter()
            .any(|r| r.resource_type == "file" || names_module(r).is_some());
        let still_declared = match StillDeclared::without(run, name, resources) {
            Ok(declared) => declared,
            // No file is deleted, and the next apply takes nothing away while the
            // config does not resolve.
            Err(_) if !deletes_files => return Ok(Self::default()),
            Err(e) => {
                return Err(crate::cli::cli_error(
                    name,
                    "config_not_resolved",
                    format!(
                        "Source '{name}' was not removed: the config without it does not resolve, so \
                     what else declares its files is unknown ({}). Fix that, or keep the files \
                     with `--keep-all`",
                        cfgd_core::output::collapse_to_subject_line(format!("{e:#}"))
                    ),
                    serde_json::json!({}),
                ));
            }
        };
        let mut files = Self {
            still_declared,
            own: vec![checkout.to_path_buf()],
            ..Self::default()
        };
        let mut seen = HashSet::new();
        for r in resources {
            if r.resource_type == "file" {
                files.judge_one(state, &r.resource_id, r.last_hash.as_deref())?;
            } else if let Some(module) = names_module(r)
                && seen.insert(module)
            {
                if files.still_declared.modules.contains(module) {
                    let deployed = state.module_deployed_files(module)?;
                    let paths = deployed.into_iter().map(|file| file.file_path);
                    let declared = paths.filter(|path| {
                        (files.still_declared.files)
                            .contains(&cfgd_core::to_posix_fs_key(Path::new(path)))
                    });
                    files.wanted.extend(declared);
                    continue;
                }
                for file in state.module_deployed_files(module)? {
                    let recorded = Some(file.content_hash.as_str()).filter(|h| !h.is_empty());
                    files.judge_one(state, &file.file_path, recorded)?;
                }
                files.modules.push(module.to_string());
            }
        }
        Ok(files)
    }

    /// Judge every file `module` deployed, once the saved config no longer lists
    /// it, touching none of them.
    ///
    /// # Errors
    ///
    /// The remaining config does not resolve, or a record cannot be read. What
    /// else wants a file is then unknown, so the caller leaves all of them.
    pub(crate) fn judge_module(
        run: &RunContext<'_>,
        state: &StateStore,
        module: &str,
    ) -> anyhow::Result<Self> {
        let cli = run.cli();
        let mut files = Self {
            still_declared: StillDeclared::in_config(run, &[], |_| {})?,
            own: dirs_deployed_from(cli),
            ..Self::default()
        };
        for file in state.module_deployed_files(module)? {
            let recorded = Some(file.content_hash.as_str()).filter(|h| !h.is_empty());
            files.judge_one(state, &file.file_path, recorded)?;
        }
        Ok(files)
    }

    fn judge_one(
        &mut self,
        state: &StateStore,
        id: &str,
        recorded: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = Path::new(id);
        let key = cfgd_core::to_posix_fs_key(path);
        if path.symlink_metadata().is_err() {
            return Ok(());
        }
        if self.still_declared.files.contains(&key) {
            self.wanted.push(id.to_string());
            return Ok(());
        }
        if cfgd_core::reconciler::is_real_dir(path) {
            for file in state.recorded_paths_under(&key)? {
                if self.still_declared.files.contains(&file) {
                    self.wanted.push(file.clone());
                    self.spared.insert(file);
                } else if !cfgd_core::reconciler::is_real_dir(Path::new(&file)) {
                    let kept = self.kept.len();
                    self.judge_one(state, &file, None)?;
                    match self.kept.len() > kept {
                        true => drop(self.spared.insert(file)),
                        // It goes with the directory.
                        false => drop(self.going.pop_if(|going| *going == file)),
                    }
                }
            }
            self.going.push(id.to_string());
            return Ok(());
        }
        // Ahead of the hashes: the content such a link leads to changes with every
        // update of the source it came from.
        if self.own.iter().any(|root| leads_into(path, root)) {
            self.going.push(id.to_string());
            return Ok(());
        }
        let recorded = match recorded {
            Some(hash) => Some(hash.to_string()),
            None => state.deployed_hash_for_path(&key)?,
        };
        // Resolved, because the hash recorded for a link is the one of the file
        // it leads to.
        let current = cfgd_core::capture_file_resolved_state(path).ok().flatten();
        let kept = match (recorded, current) {
            (Some(recorded), Some(current)) => {
                // A rollback leaves an earlier content than the row names.
                let deployed = current.content_hash == recorded
                    || state.deployed_hash_for_path(&key)? == Some(current.content_hash);
                (!deployed).then_some(Kept::Modified)
            }
            _ => Some(Kept::Unrecorded),
        };
        match kept {
            Some(why) => self.kept.push((id.to_string(), why)),
            None => self.going.push(id.to_string()),
        }
        Ok(())
    }

    /// The files changed since cfgd deployed them.
    pub(super) fn modified(&self) -> impl Iterator<Item = &str> {
        self.kept
            .iter()
            .filter(|(_, why)| *why == Kept::Modified)
            .map(|(path, _)| path.as_str())
    }

    /// Whether the file recorded at `path` is left as it is.
    pub(crate) fn leaves(&self, path: &str) -> bool {
        self.wanted.iter().any(|wanted| wanted == path)
            || self.kept.iter().any(|(kept, _)| kept == path)
    }

    /// The files inside a directory being taken back that stay where they are.
    pub(crate) fn spared(&self) -> &HashSet<String> {
        &self.spared
    }

    /// The files that stay, and why.
    fn left(&self) -> Vec<KeptFile> {
        let kept = self.kept.iter().map(|(id, why)| {
            let why = match why {
                Kept::Modified => "modified since cfgd deployed it",
                Kept::Unrecorded => "cfgd has no record of the content it deployed",
            };
            KeptFile::new(id, why)
        });
        let wanted = self
            .wanted
            .iter()
            .map(|id| KeptFile::new(id, "another part of the config declares it"));
        kept.chain(wanted).collect()
    }

    /// Name each file that stays, and why, and add it to `kept`.
    pub(crate) fn report_left(
        &self,
        section: &cfgd_core::output::section_guard::SectionGuard<'_>,
        kept: &mut Vec<KeptFile>,
    ) {
        let left = self.left();
        for file in &left {
            section
                .status(Role::Info, "Left in place")
                .qualifier(cfgd_core::fold_home_in_text(&file.path))
                .detail(&file.reason);
        }
        kept.extend(left);
    }

    /// The layer that still declares what `r` names, once the source is gone.
    pub(super) fn still_declared_by(&self, r: &ManagedResource) -> Option<&str> {
        self.still_declared.owner(r)
    }

    /// Drop the records of the modules that go with the source.
    pub(super) fn forget_modules(&self, state: &StateStore) -> cfgd_core::errors::Result<()> {
        self.modules.iter().try_for_each(|module| {
            state.delete_module_files(module)?;
            state.remove_module_state(module)
        })
    }

    /// Delete the files that go, putting back whatever each one replaced, and
    /// name the ones that stay. Each file's record goes right after the file, so
    /// a removal that stops half-way is finished by running it again.
    ///
    /// Returns the files a delete or a restore failed on; those that stay on
    /// purpose are added to `kept`.
    pub(super) fn clear_away(
        &self,
        state: &StateStore,
        checkout: &Path,
        own: &cfgd_core::reconciler::DeploySources,
        printer: &Printer,
        kept: &mut Vec<KeptFile>,
    ) -> cfgd_core::errors::Result<Vec<String>> {
        let mut failed = Vec::new();
        if self.going.is_empty() && self.kept.is_empty() && self.wanted.is_empty() {
            return Ok(failed);
        }
        let section = printer.section("Files");
        let _inherit = printer.depth_inheritance();
        for id in &self.going {
            let path = Path::new(id);
            let sidecar = crate::cli::cfgd_backup_path(path, "");
            let left = if sidecar.symlink_metadata().is_err() {
                crate::cli::profile::restore_or_remove_deployed_files(
                    &[id.as_str()],
                    &self.spared,
                    own,
                    state,
                    &section,
                    printer,
                    kept,
                )
            } else {
                let shown = cfgd_core::fold_home_in_text(id);
                match crate::cli::profile::put_back_sidecar(
                    &sidecar,
                    path,
                    &self.spared,
                    own,
                    state,
                    printer,
                    kept,
                ) {
                    Ok(()) => {
                        section.status(Role::Ok, "Restored").qualifier(shown);
                        Vec::new()
                    }
                    Err(e) => {
                        section
                            .status(Role::Warn, "Left in place")
                            .qualifier(shown)
                            .detail(cfgd_core::output::collapse_to_subject_line(format!(
                                "the original beside it was not put back: {e}"
                            )));
                        vec![id.clone()]
                    }
                }
            };
            if left.is_empty() {
                state.forget_deployed_file(id)?;
            }
            failed.extend(left);
        }
        self.report_left(&section, kept);
        drop(section);
        detach_from_checkout(
            self.kept
                .iter()
                .map(|(id, _)| id)
                .chain(&self.wanted)
                .map(String::as_str),
            checkout,
            printer,
        );
        Ok(failed)
    }
}

impl StillDeclared {
    pub(super) fn without(
        run: &RunContext<'_>,
        name: &str,
        rows: &[ManagedResource],
    ) -> anyhow::Result<Self> {
        Self::in_config(run, rows, |cfg| cfg.spec.sources.retain(|s| s.name != name))
    }

    /// The layer declaring `r`, one of the rows this was asked about.
    pub(super) fn owner(&self, r: &ManagedResource) -> Option<&str> {
        let key = (r.resource_type.clone(), r.resource_id.clone());
        self.owners.get(&key).map(String::as_str)
    }

    /// What the config on disk declares after `edit`, and the layer declaring
    /// each of `rows`.
    fn in_config(
        run: &RunContext<'_>,
        rows: &[ManagedResource],
        edit: impl FnOnce(&mut CfgdConfig),
    ) -> anyhow::Result<Self> {
        let quiet = run
            .printer()
            .at_verbosity(cfgd_core::output::Verbosity::Quiet);
        let ctx = RunContext::new(run.cli(), &quiet, run.startup());
        let (cfg, _, local) = ctx.config_and_profile()?;
        let mut rest = cfg.clone();
        edit(&mut rest);
        let mut desired = resolve_desired_state(
            &ctx,
            &rest,
            local,
            &[],
            false,
            &quiet,
            false,
            composition::ConstraintMode::Report,
            &cfgd_core::modules::refuse_floor_bootstrap,
        )?;
        let registry = desired.take_registry(&rest);
        let declared =
            cfgd_core::reconciler::RowOwners::of(&desired.resolved, &desired.modules, &registry)?;
        let owners = rows
            .iter()
            .filter_map(|r| {
                let owner = declared.owner(r)?.to_string();
                Some(((r.resource_type.clone(), r.resource_id.clone()), owner))
            })
            .collect();
        let managed = desired
            .resolved
            .merged
            .files
            .managed
            .iter()
            .map(|f| &f.target);
        let delivered = desired
            .modules
            .iter()
            .flat_map(|m| &m.files)
            .map(|f| &f.target);
        let files = managed
            .chain(delivered)
            .map(|target| {
                cfgd_core::expand_tilde(target, cfgd_core::FILE_TARGET_ROLE)
                    .map(|path| cfgd_core::to_posix_fs_key(&path))
            })
            .collect::<std::result::Result<_, _>>()?;
        Ok(Self {
            files,
            modules: desired.modules.iter().map(|m| m.name.clone()).collect(),
            owners,
        })
    }
}

/// Every path cfgd deployed for `resources`: the file rows, and the files of
/// each module row.
pub(super) fn deployed_paths(
    state: &StateStore,
    resources: &[ManagedResource],
) -> anyhow::Result<Vec<String>> {
    let mut paths = Vec::with_capacity(resources.len());
    let mut seen = HashSet::new();
    for r in resources {
        if r.resource_type == "file" {
            paths.push(r.resource_id.clone());
        } else if let Some(module) = names_module(r)
            && seen.insert(module)
        {
            let files = state.module_deployed_files(module)?;
            paths.extend(files.into_iter().map(|f| f.file_path));
        }
    }
    Ok(paths)
}

/// Whether `path` is a link whose destination, present or not, is in `checkout`.
fn leads_into(path: &Path, checkout: &Path) -> bool {
    let Ok(destination) = std::fs::read_link(path) else {
        return false;
    };
    destination.starts_with(checkout)
        || match (path.canonicalize(), checkout.canonicalize()) {
            (Ok(destination), Ok(checkout)) => destination.starts_with(checkout),
            _ => false,
        }
}

/// Whether the link at `path` still leads somewhere once `replacement` takes
/// the place of `checkout`.
pub(super) fn survives_in(path: &Path, checkout: &Path, replacement: &Path) -> bool {
    std::fs::read_link(path).is_ok_and(|destination| {
        destination
            .strip_prefix(checkout)
            .is_ok_and(|inside| replacement.join(inside).exists())
    })
}

/// Replace each link into `checkout` with a copy of what it leads to, so the
/// content outlives the checkout. A failure is reported and the link left.
pub(super) fn detach_from_checkout<'a>(
    paths: impl Iterator<Item = &'a str>,
    checkout: &Path,
    printer: &Printer,
) {
    for id in paths {
        let path = Path::new(id);
        if !leads_into(path, checkout) || !path.exists() {
            continue;
        }
        if let Err(e) = replace_link_with_copy(path) {
            printer
                .status(Role::Warn, "Could not copy a linked file out of the source")
                .qualifier(cfgd_core::fold_home_in_text(&path.display_posix()))
                .detail(cfgd_core::output::collapse_to_subject_line(&e));
        }
    }
}

fn replace_link_with_copy(link: &Path) -> std::io::Result<()> {
    let destination = link.canonicalize()?;
    if destination.is_dir() {
        let parent = link.parent().unwrap_or(Path::new("."));
        let staged = tempfile::Builder::new()
            .prefix(".cfgd-")
            .tempdir_in(parent)?;
        let copy = staged.path().join("tree");
        cfgd_core::copy_dir_recursive_preserving_symlinks(&destination, &copy)?;
        // A directory cannot be renamed over a link.
        std::fs::remove_file(link)?;
        return std::fs::rename(&copy, link);
    }
    // The rename inside replaces the link itself and carries the mode over.
    cfgd_core::atomic_write(link, &std::fs::read(&destination)?).map(drop)
}
