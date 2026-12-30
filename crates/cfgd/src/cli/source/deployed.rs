use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Printer, Role};
use cfgd_core::reconciler::{Judged, KeptFile, Stays};
use cfgd_core::state::{ManagedResource, StateStore};

use super::*;

/// What removing a source or a module does with each file it deployed.
#[derive(Default)]
pub(crate) struct DeployedFiles {
    judged: Judged,
    /// Directories cfgd deploys from: a source's checkout, or the config
    /// directory with its modules and the caches. A link that cfgd deployed into
    /// one goes whatever its destination holds now, which is not deleted.
    own: Vec<PathBuf>,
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
                     with `cfgd source remove {name} --keep-all`",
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
                files.judge_one(state, &r.resource_id)?;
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
                    files.judged.wanted.extend(declared);
                    continue;
                }
                for file in state.module_deployed_files(module)? {
                    files.judge_one(state, &file.file_path)?;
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
            own: cfgd_core::reconciler::DeploySources::of(
                &config_dir(cli),
                None,
                &caches_deployed_from(cli),
                [],
            )
            .roots,
            ..Self::default()
        };
        for file in state.module_deployed_files(module)? {
            files.judge_one(state, &file.file_path)?;
        }
        Ok(files)
    }

    fn judge_one(&mut self, state: &StateStore, id: &str) -> cfgd_core::errors::Result<()> {
        (self.judged).judge(state, &self.still_declared.files, &self.own, id)
    }

    /// The files changed since cfgd deployed them.
    pub(super) fn modified(&self) -> impl Iterator<Item = &str> {
        self.judged
            .kept
            .iter()
            .filter(|(_, why)| *why == Stays::Modified)
            .map(|(path, _)| path.as_str())
    }

    /// Whether the file recorded at `path` is left as it is.
    pub(crate) fn leaves(&self, path: &str) -> bool {
        self.judged.wanted.iter().any(|wanted| wanted == path)
            || self.judged.kept.iter().any(|(kept, _)| kept == path)
    }

    /// The files inside a directory being taken back that stay where they are.
    pub(crate) fn spared(&self) -> &HashSet<String> {
        &self.judged.spared
    }

    /// The files that stay, and why.
    fn left(&self) -> Vec<KeptFile> {
        let kept = (self.judged.kept.iter()).map(|(id, why)| KeptFile::new(id, why));
        let wanted = self
            .judged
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
        if self.judged.going.is_empty()
            && self.judged.kept.is_empty()
            && self.judged.wanted.is_empty()
        {
            return Ok(failed);
        }
        let section = printer.section("Files");
        let _inherit = printer.depth_inheritance();
        for id in &self.judged.going {
            let path = Path::new(id);
            let copies = cfgd_core::reconciler::Sidecars::of(state, path)?;
            let left = if let Some(sidecar) = copies.original {
                let shown = cfgd_core::fold_home_in_text(id);
                match cfgd_core::reconciler::put_back_sidecar(
                    &sidecar,
                    path,
                    &self.judged.spared,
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
            } else {
                crate::cli::profile::restore_or_remove_deployed_files(
                    &[id.as_str()],
                    &self.judged.spared,
                    own,
                    state,
                    &section,
                    printer,
                    kept,
                )
            };
            for copy in &copies.others {
                section
                    .status(Role::Warn, "Left in place")
                    .qualifier(cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(
                        copy,
                    )))
                    .detail(cfgd_core::reconciler::NOT_THE_ORIGINAL);
            }
            if left.is_empty() {
                state.forget_deployed_file(id)?;
            }
            failed.extend(left);
        }
        self.report_left(&section, kept);
        drop(section);
        detach_from_checkout(
            self.judged
                .kept
                .iter()
                .map(|(id, _)| id)
                .chain(&self.judged.wanted)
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
        let files = cfgd_core::reconciler::declared_targets(&desired.resolved, &desired.modules)?;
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
        if !cfgd_core::reconciler::leads_into(path, checkout) || !path.exists() {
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
        // unrecorded-write-ok: a directory left to the user when its source goes
        return std::fs::rename(&copy, link);
    }
    // The rename inside replaces the link itself and carries the mode over.
    cfgd_core::write_recorded(link, &std::fs::read(&destination)?).map(drop)
}
