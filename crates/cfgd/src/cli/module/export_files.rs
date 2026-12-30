//! The module's own files inside an exported Feature: the copy of the module
//! directory its scripts run from, and the `spec.files` the build installs.

use std::borrow::Cow;
use std::fmt::Write as _;

use super::export::{LeftOut, LeftOutKind};
use super::*;
use cfgd_core::config::{FileStrategy, ModuleFileEntry, ScriptShell};
use cfgd_core::output::Printer;

/// The Feature's stand-in for a config directory, which `CFGD_CONFIG_DIR`
/// names. It holds the module where a real one does, under `modules/`.
pub(super) const CARRIED_DIR: &str = "cfgd-config";

/// Installs one declared file, displacing what the image holds there the way an
/// apply with no terminal does: the first copy displaced stays beside it under
/// the plain sidecar name, and a later one under that name with a timestamp.
/// `cmp` answers for regular files alone, so a directory is always kept.
fn place_function() -> String {
    let suffix = cfgd_core::reconciler::CFGD_BACKUP_SUFFIX;
    format!(
        r#"cfgd_place() {{
  mkdir -p "$(dirname "$2")"
  if [ ! -L "$2" ] && cmp -s "$1" "$2"; then
    rm -f "$2"
  elif [ -e "$2" ] || [ -L "$2" ]; then
    cfgd_kept=$2{suffix}
    if [ -e "$cfgd_kept" ] || [ -L "$cfgd_kept" ]; then
      cfgd_stamped=$cfgd_kept.$(date -u +%Y%m%dT%H%M%SZ)
      cfgd_kept=$cfgd_stamped
      cfgd_count=0
      while [ -e "$cfgd_kept" ] || [ -L "$cfgd_kept" ]; do
        cfgd_count=$((cfgd_count + 1))
        cfgd_kept=$cfgd_stamped-$cfgd_count
      done
    fi
    mv "$2" "$cfgd_kept"
  fi
  cp -RP --preserve=mode "$1" "$2"
}}
"#
    )
}

/// `<modules>/<name>`, the module's place under a config directory.
pub(super) fn module_segment(name: &str) -> String {
    cfgd_core::to_posix_string(modules::declared_modules_dir(Path::new("")).join(name))
}

/// A declared path as one shell word: a leading `~` is the home directory, and
/// every other character is literal.
pub(super) fn tilde_word(path: &str) -> String {
    match path.strip_prefix('~') {
        Some("") => "\"$cfgd_home\"".to_string(),
        Some(rest) if rest.starts_with('/') => {
            format!("\"$cfgd_home\"{}", cfgd_core::posix_single_quoted(rest))
        }
        _ => cfgd_core::posix_single_quoted(path),
    }
}

/// A declared target as an apply names the file: a trailing `/`, and a `.` or
/// an empty component, say nothing.
fn file_target(declared: &str) -> String {
    let named: PathBuf = Path::new(declared).components().collect();
    cfgd_core::to_posix_string(named)
}

/// A `spec.files` entry the build installs.
struct PlacedFile {
    /// Relative to [`CARRIED_DIR`].
    source: String,
    /// With no trailing `/`, which `mv` and `cp` read as naming a directory.
    target: String,
    /// Each path under the target (empty for the target itself) with its mode.
    modes: Vec<(String, u32)>,
}

/// The mode of `path` and of everything under it. A devcontainer build makes a
/// Feature's files `0755` before it runs them, so any other mode is restored
/// where the file is installed.
fn modes_under(path: &Path, name: &str, modes: &mut Vec<(String, u32)>) -> std::io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(());
    }
    if let Some(mode) = cfgd_core::file_permissions_mode(&meta).filter(|mode| *mode != 0o755) {
        modes.push((name.to_string(), mode));
    }
    if meta.is_dir() {
        let mut entries = std::fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let child = cfgd_core::to_posix_string(Path::new(&entry.file_name()));
            let child = format!("{name}/{child}");
            modes_under(&entry.path(), &child, modes)?;
        }
    }
    Ok(())
}

/// What of the module's files the Feature holds.
#[derive(Default)]
pub(super) struct FeatureFiles {
    /// The module directory with its links resolved.
    root: PathBuf,
    /// Resolved paths inside the module the Feature must not hold.
    withheld: Vec<PathBuf>,
    placed: Vec<PlacedFile>,
}

impl FeatureFiles {
    /// Remove the files an earlier export left in `feature_dir`.
    pub(super) fn clear(feature_dir: &Path) -> anyhow::Result<()> {
        let carried = feature_dir.join(CARRIED_DIR);
        match carried.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
            Ok(meta) if meta.is_dir() => Ok(std::fs::remove_dir_all(&carried)?),
            Ok(_) => Ok(std::fs::remove_file(&carried)?),
        }
    }

    /// Copy the module into `feature_dir`, leaving out what a Feature cannot or
    /// must not hold.
    pub(super) fn carry<'m>(
        module: &'m modules::LoadedModule,
        feature_dir: &Path,
        cache_base: &Path,
        printer: &Printer,
        left_out: &mut Vec<LeftOut<'m>>,
    ) -> anyhow::Result<Self> {
        Self::clear(feature_dir)?;
        let carried = feature_dir.join(CARRIED_DIR);
        let segment = module_segment(&module.name);
        let copy = carried.join(&segment);
        std::fs::create_dir_all(&copy)?;

        let mut files = Self {
            root: module.dir.canonicalize()?,
            ..Self::default()
        };
        // An export pointed inside the module must not copy its own output.
        if let Ok(output) = cfgd_core::validate_path_within(feature_dir, &files.root) {
            files.withheld.push(output);
        }
        // First, so a copy of a whole directory holds no secret declared in it.
        for entry in &module.spec.files {
            if (entry.private || entry.encryption.is_some())
                && !entry.source.is_empty()
                && !modules::is_git_source(&entry.source)
                && let Ok(path) = module.dir.join(&entry.source).canonicalize()
            {
                files.withheld.push(path);
            }
        }

        let mut links = Vec::new();
        files.copy_tree(&files.root, &copy, &mut links)?;
        left_out.extend(links.into_iter().map(|(path, reason)| {
            let relative = path.strip_prefix(&files.root).unwrap_or(&path);
            LeftOut::new(
                LeftOutKind::File,
                cfgd_core::to_posix_string(relative),
                reason,
            )
        }));

        for (index, entry) in module.spec.files.iter().enumerate() {
            let source = match files.placeable(entry) {
                Ok(source) => source,
                Err(reason) => {
                    left_out.push(LeftOut::new(
                        LeftOutKind::File,
                        entry.target.as_str(),
                        reason,
                    ));
                    continue;
                }
            };
            let mode = entry
                .permissions
                .as_deref()
                .map(cfgd_core::parse_octal_mode)
                .transpose()
                .map_err(cfgd_core::errors::CfgdError::from)?;
            let source = match source {
                Some(relative) if relative.as_os_str().is_empty() => segment.clone(),
                Some(relative) => {
                    format!("{segment}/{}", cfgd_core::to_posix_string(&relative))
                }
                None => {
                    let git = modules::parse_git_source(&entry.source)?;
                    let fetched =
                        modules::fetch_git_source(&git, cache_base, &module.name, printer)?;
                    if !fetched.exists() {
                        let url = cfgd_core::display_url(&entry.source);
                        let reason = format!("its source '{url}' does not exist");
                        left_out.push(LeftOut::new(
                            LeftOutKind::File,
                            entry.target.as_str(),
                            reason,
                        ));
                        continue;
                    }
                    let source = format!("files/{index}");
                    files.copy_fetched(&fetched, &carried.join(&source), entry, left_out)?;
                    source
                }
            };
            let mut modes = Vec::new();
            modes_under(&carried.join(&source), "", &mut modes)?;
            if let Some(mode) = mode {
                modes.retain(|(path, _)| !path.is_empty());
                modes.push((String::new(), mode));
            }
            files.placed.push(PlacedFile {
                source,
                target: file_target(&entry.target),
                modes,
            });
        }
        Ok(files)
    }

    /// Where `entry`'s source sits inside the module, or `None` for one git
    /// holds. The error is why a build cannot install it.
    fn placeable(&self, entry: &ModuleFileEntry) -> Result<Option<PathBuf>, String> {
        if entry.private {
            return Err("it is private to this machine".to_string());
        }
        if entry.encryption.is_some() {
            return Err("it is a secret, and the build has no key to open it".to_string());
        }
        if entry.source.is_empty() || entry.strategy == Some(FileStrategy::Patch) {
            return Err("it patches a file in place, which only an apply does".to_string());
        }
        if entry.strategy == Some(FileStrategy::Template)
            || crate::files::is_tera_template(Path::new(&entry.source))
        {
            return Err("it is a template, and the build renders none".to_string());
        }
        let target = file_target(&entry.target);
        let rooted = target.starts_with('/') || target.starts_with("~/");
        if !rooted || target == "/" || target.ends_with("/..") {
            return Err("its target is not a file path in the image".to_string());
        }
        if modules::is_git_source(&entry.source) {
            return Ok(None);
        }
        let relative = Path::new(&entry.source);
        cfgd_core::validate_no_traversal_allowing_self(relative)
            .map_err(|e| format!("its source '{}' is not usable: {e}", entry.source))?;
        let source = self.root.join(relative);
        if !source.exists() {
            return Err(format!("its source '{}' does not exist", entry.source));
        }
        self.carried_path(&source)
            .map(Some)
            .map_err(|why| format!("its source '{}' {why}", entry.source))
    }

    /// `path` relative to the module, when the Feature holds it there.
    fn carried_path(&self, path: &Path) -> Result<PathBuf, &'static str> {
        let resolved = cfgd_core::validate_path_within(path, &self.root)
            .map_err(|_| "is outside the module")?;
        if self.is_withheld(&resolved) {
            return Err("is private or secret");
        }
        let relative = resolved
            .strip_prefix(&self.root)
            .map_err(|_| "is outside the module")?;
        Ok(relative.to_path_buf())
    }

    fn is_withheld(&self, resolved: &Path) -> bool {
        self.withheld.iter().any(|held| resolved.starts_with(held))
    }

    /// Copy a git file source, naming what of it stays behind.
    fn copy_fetched<'m>(
        &self,
        fetched: &Path,
        to: &Path,
        entry: &'m ModuleFileEntry,
        left_out: &mut Vec<LeftOut<'m>>,
    ) -> anyhow::Result<()> {
        cfgd_core::ensure_parent_dir(to)?;
        let root = fetched.canonicalize()?;
        if root.is_file() {
            // unrecorded-write-ok: a copy in the exported Feature
            std::fs::copy(&root, to)?;
            return Ok(());
        }
        let tree = Self {
            root,
            ..Self::default()
        };
        let mut links = Vec::new();
        std::fs::create_dir_all(to)?;
        tree.copy_tree(&tree.root, to, &mut links)?;
        left_out.extend(links.into_iter().map(|(path, reason)| {
            let relative = path.strip_prefix(&tree.root).unwrap_or(&path);
            let name = format!("{}/{}", entry.target, cfgd_core::to_posix_string(relative));
            LeftOut::new(LeftOutKind::File, name, reason)
        }));
        Ok(())
    }

    /// Copy `from` into the directory `to`, collecting each entry a Feature
    /// cannot hold. Git's own data is not the module's.
    fn copy_tree(
        &self,
        from: &Path,
        to: &Path,
        left_out: &mut Vec<(PathBuf, String)>,
    ) -> std::io::Result<()> {
        let mut entries = std::fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".git" || self.is_withheld(&path) {
                continue;
            }
            let copy = to.join(&name);
            let kind = entry.file_type()?;
            if kind.is_dir() {
                std::fs::create_dir_all(&copy)?;
                self.copy_tree(&path, &copy, left_out)?;
                cfgd_core::carry_dir_mode(&path, &copy);
            } else if kind.is_file() {
                // unrecorded-write-ok: a copy in the exported Feature
                std::fs::copy(&path, &copy)?;
            } else if !kind.is_symlink() {
                left_out.push((path, "it is not a regular file".to_string()));
            } else if let Err(why) = self.carried_path(&path) {
                let reason = format!("the file it links to {why}");
                left_out.push((path, reason));
            } else if path.is_file() {
                // unrecorded-write-ok: a copy in the exported Feature
                std::fs::copy(&path, &copy)?;
            } else {
                let link = std::fs::read_link(&path)?;
                if link.is_relative() {
                    cfgd_core::create_symlink(&link, &copy)?;
                } else {
                    let reason = "it links to a directory by its path on this machine";
                    left_out.push((path, reason.to_string()));
                }
            }
        }
        Ok(())
    }

    /// `run`, with a script file it names inside the module named in the
    /// Feature's copy. The error is why the build cannot run it, the reasons an
    /// apply refuses it included.
    pub(super) fn run_body<'r>(
        &self,
        run: &'r str,
        shell: ScriptShell,
    ) -> Result<Cow<'r, str>, String> {
        let token = run.split(char::is_whitespace).next().unwrap_or(run);
        for command in [run, token] {
            let file = self.root.join(command);
            if !file.is_file() {
                continue;
            }
            return match self.carried_path(&file) {
                Ok(_) if command == run && shell != ScriptShell::Auto => Err(format!(
                    "it sets 'shell' for the script file '{command}', whose first line names \
                     its interpreter"
                )),
                // Nothing on Windows says whether a file is executable elsewhere.
                Ok(_)
                    if command == run
                        && file.metadata().is_ok_and(|meta| {
                            cfgd_core::file_permissions_mode(&meta)
                                .is_some_and(|mode| mode & 0o111 == 0)
                        }) =>
                {
                    Err(format!(
                        "the script it runs, '{command}', is not executable"
                    ))
                }
                // PowerShell reads a quoted path as a value, and the image has
                // no `cmd.exe`.
                Ok(_) if matches!(shell, ScriptShell::Pwsh | ScriptShell::Cmd) => Err(format!(
                    "its 'shell' cannot start the script it names, '{command}'"
                )),
                Ok(relative) => Ok(Cow::Owned(format!(
                    "\"${}\"/{}{}",
                    cfgd_core::CFGD_MODULE_DIR_ENV,
                    cfgd_core::posix_single_quoted(&cfgd_core::to_posix_string(&relative)),
                    &run[command.len()..]
                ))),
                // A program named by its absolute path is the image's own.
                Err(_) if Path::new(command).is_absolute() && !file.starts_with(&self.root) => {
                    Ok(Cow::Borrowed(run))
                }
                Err(why) => Err(format!("the script it runs, '{command}', {why}")),
            };
        }
        Ok(Cow::Borrowed(run))
    }

    pub(super) fn installs_any(&self) -> bool {
        !self.placed.is_empty()
    }

    /// The lines that install the declared files.
    pub(super) fn install_lines(&self) -> String {
        if !self.installs_any() {
            return String::new();
        }
        let mut out = place_function();
        for file in &self.placed {
            let target = tilde_word(&file.target);
            let _ = writeln!(
                out,
                "cfgd_place \"${}\"/{} {target}",
                cfgd_core::CFGD_CONFIG_DIR_ENV,
                cfgd_core::posix_single_quoted(&file.source)
            );
            for (path, mode) in &file.modes {
                let path = tilde_word(&format!("{}{path}", file.target));
                let _ = writeln!(out, "chmod {mode:o} {path}");
            }
        }
        out.push('\n');
        out
    }
}
