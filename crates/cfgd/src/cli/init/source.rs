use std::path::{Path, PathBuf};

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{HintCommands, Printer, Role};

/// Returns true if the value is a clonable source: a git URL, a `file://` URL,
/// a repository directory named `<name>.git`, or a local directory that is a
/// git work tree.
///
/// The remote half is [`cfgd_core::modules::is_git_source`], the workspace's one
/// git-URL predicate. The three extra arms exist only for `--from`, which may be
/// pointed at a repository on the same machine: a module file source naming a
/// local checkout must stay a path, so no arm may widen the shared predicate.
///
/// `file://` is answered here rather than deferred to the shared predicate,
/// which gates it behind the process-global `CFGD_ALLOW_LOCAL_SOURCES`. That
/// gate protects COMPOSED sources — a subscription that pushes files and scripts
/// onto the machine — from naming the local filesystem. `--from` is the user
/// naming their own config repo on the command line, and a `file://` URL cannot
/// be opened as a path anyway, so classifying it by an env var no `--from`
/// caller sets would only make the answer depend on whatever else the process
/// has done.
pub(super) fn is_clonable_source(value: &str) -> cfgd_core::errors::Result<bool> {
    if cfgd_core::modules::is_git_source(value)
        || value.starts_with("file://")
        || value.ends_with(".git")
    {
        return Ok(true);
    }
    // home-refusal-ok: a `--from` argument, refused before the verb clones, writes or plans
    // anything
    let path = cfgd_core::expand_tilde(Path::new(value), FROM_ROLE)?;
    Ok(path.join(".git").exists())
}

/// The role a no-home refusal names for a `--from` path.
const FROM_ROLE: &str = "--from source";

/// The config document `dir` holds, `cfgd.yaml` or `cfgd.toml`, when it holds one.
pub(super) fn held_config_document(dir: &Path) -> Option<PathBuf> {
    Some(cfgd_core::config::config_document_in(dir)).filter(|document| document.is_file())
}

/// The directory a `--from` run materialises into, read off the `--config` the
/// caller gave: `None` when that is the default config directory, which
/// [`resolve_from`] resolves for itself and then guards through
/// [`refuse_occupied_default_destination`].
///
/// The path is absolutized first, so a relative `--config cfgd.yaml` names the
/// working directory. A `--config` naming an existing directory is that
/// directory; any other `--config` names a document, and its parent is the
/// destination. Whether the document already exists is deliberately not part
/// of the answer: reading an existing `--config` as "no destination given" is
/// what sent a run pointed at a scratch directory into the invoking user's own
/// config directory.
pub(crate) fn from_destination(config: &Path) -> cfgd_core::errors::Result<Option<PathBuf>> {
    // A `--config` still spelled with `~` found no home; absolutized, it would
    // name a `~` directory under the working directory.
    // home-refusal-ok: the `--config` destination of a `--from` verb, refused before it writes
    // anything
    let config = cfgd_core::absolutize_path(&cfgd_core::expand_tilde(config, "config document")?);
    let dir = if config.is_dir() {
        config.as_path()
    } else {
        let Some(parent) = config.parent() else {
            return Ok(None);
        };
        parent
    };
    Ok(
        cfgd_core::named_default_config_dir(dir, cfgd_core::Scope::User)
            .is_none()
            .then(|| dir.to_path_buf()),
    )
}

/// Where a `--from` value will materialise, and every refusal that answer
/// earns, decided before this run puts anything on the machine.
///
/// The half of [`resolve_from`] that needs no tool: a destination the run is
/// going to refuse must be refused before the prerequisite check provisions
/// git for a clone that will never happen. A caller that goes on to clone
/// calls `resolve_from`, which asks this again and gets the same answer.
pub(super) fn plan_from(from: &str, target: Option<&Path>) -> anyhow::Result<std::path::PathBuf> {
    let from = &*cfgd_core::resolve_repo_reference(from)?;
    if is_clonable_source(from)? {
        let dest = match target {
            Some(path) => path.to_path_buf(),
            None => cfgd_core::default_config_dir()?,
        };
        refuse_occupied_default_destination(&dest)?;
        return Ok(dest);
    }
    // home-refusal-ok: a `--from` argument, refused before the verb clones, writes or plans
    // anything
    let path = cfgd_core::expand_tilde(Path::new(from), FROM_ROLE)?;
    if !path.exists() {
        return Err(crate::cli::cli_error(
            cfgd_core::to_posix_string(&path),
            "not_found",
            format!("Path does not exist: {}", path.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&path) }),
        ));
    }
    if held_config_document(&path).is_none() {
        return Err(crate::cli::cli_error(
            cfgd_core::to_posix_string(&path),
            "no_config",
            format!("No cfgd.yaml or cfgd.toml found in {}", path.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&path) }),
        ));
    }
    Ok(path)
}

/// Resolve a --from value to a config directory path.
/// Git sources (URLs or local repos) are cloned to the target dir.
/// Plain local paths are used directly (must contain a cfgd.yaml or cfgd.toml).
pub(crate) fn resolve_from(
    from: &str,
    target: Option<&Path>,
    branch: Option<&str>,
    printer: &Printer,
) -> anyhow::Result<std::path::PathBuf> {
    let from = &*cfgd_core::resolve_repo_reference(from)?;
    let dest = plan_from(from, target)?;
    if is_clonable_source(from)? {
        if held_config_document(&dest).is_none() {
            std::fs::create_dir_all(&dest)?;
            clone_into(&dest, from, branch, printer)?;
        } else {
            let mut row = printer.status(
                Role::Info,
                format!(
                    "Already initialized at {}",
                    cfgd_core::fold_home_in_text(&dest.display_posix())
                ),
            );
            if let Some(detail) = checkout_detail(&dest) {
                row = row.detail(detail);
            }
            drop(row);
        }
    }
    Ok(dest)
}

/// The config document a `--from` run reads once [`resolve_from`] has put the
/// source at `dest`.
///
/// A plain directory is the config the reader named, so its own document is
/// read. A clone lands where `config` points, and the repository decides
/// whether it carries a `cfgd.yaml` or a `cfgd.toml`, so a `config` naming the
/// destination directory, or its document by either default name, is resolved
/// again after the clone; a `config` naming any other file is kept as written.
pub(crate) fn from_run_config(
    from: &str,
    config: &Path,
    dest: &Path,
) -> cfgd_core::errors::Result<PathBuf> {
    let from = &*cfgd_core::resolve_repo_reference(from)?;
    let names_the_default_document = config.file_name().is_some_and(|name| {
        name == cfgd_core::config::CONFIG_FILENAME
            || name == cfgd_core::config::CONFIG_FILENAME_TOML
    });
    if is_clonable_source(from)? && !names_the_default_document && !config.is_dir() {
        return Ok(config.to_path_buf());
    }
    Ok(cfgd_core::config::config_document_in(dest))
}

/// The `Cli` and the config document a `plan --from` / `apply --from` run
/// reads: the source resolved to its destination through [`from_destination`]
/// and [`resolve_from`], `--config` pointed at the document it put there, and
/// that document loaded, since the startup read could not have seen it.
pub(crate) fn from_run(
    cli: &crate::cli::Cli,
    from: &str,
    printer: &Printer,
) -> anyhow::Result<(crate::cli::Cli, crate::cli::startup::StartupDocument)> {
    let target = from_destination(&cli.config)?;
    let dest = resolve_from(from, target.as_deref(), None, printer)?;
    let from_cli = crate::cli::Cli {
        config: from_run_config(from, &cli.config, &dest)?,
        ..cli.clone()
    };
    let document = crate::cli::startup::StartupDocument::load(&from_cli.config);
    Ok((from_cli, document))
}

/// Whether `entry` of the directory `dir` is one cfgd resolves its own state,
/// cache or runtime directory to. macOS nests all of them but the cache inside
/// the config directory, so a run that ended before its clone leaves them
/// there.
fn is_own_directory(dir: &Path, entry: &std::fs::DirEntry) -> bool {
    if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
        return false;
    }
    // home-optional-ok: with no home cfgd has kept no directory of its own here
    let Ok(own) = cfgd_core::ResolvedDirs::resolve(None, None, None, None, cfgd_core::Scope::User)
    else {
        return false;
    };
    let path = dir.join(entry.file_name());
    [Some(own.state), Some(own.cache), own.runtime]
        .iter()
        .flatten()
        .any(|own| cfgd_core::names_the_same_path(own, &path))
}

/// What the default config directory was found to hold, worded for the refusal
/// below, or `None` when it is free for this run to write into.
///
/// The three findings are ordered by what the reader has to act on first: a
/// symlink is reported as a symlink even when it points at a config repository,
/// because the directory that would be written is not the one the path names.
fn occupied_default_destination(dest: &Path) -> Option<&'static str> {
    if std::fs::symlink_metadata(dest).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Some("it is a symlink");
    }
    if let Some(document) = held_config_document(dest) {
        return Some(if document.extension().is_some_and(|ext| ext == "toml") {
            "it already holds a cfgd.toml"
        } else {
            "it already holds a cfgd.yaml"
        });
    }
    match std::fs::read_dir(dest) {
        Ok(entries) => entries
            .into_iter()
            .any(|entry| !entry.is_ok_and(|entry| is_own_directory(dest, &entry)))
            .then_some("it is not empty"),
        // An unreadable directory is a directory this run cannot prove is
        // free, and the whole point of the check is that the cost of being
        // wrong is somebody's config repository.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some("it could not be read"),
    }
}

/// Refuse to write a `--from` source into the default config directory when
/// `dest` names it and it is already somebody's.
///
/// A verb that materialises a config from `--from` resolves a missing
/// destination to [`cfgd_core::default_config_dir`], and the only guard there
/// used to be a `cfgd.yaml` at the top of it: a directory holding a git
/// checkout, a symlink into one, or anything else at all was cloned straight
/// over. The `cfgd.yaml` arm was no guard either — it skipped the clone and
/// handed the directory back, so `apply --from` went on to apply whatever
/// config it found against the real machine.
///
/// The question is asked about the DIRECTORY, not about the string
/// [`from_destination`] compared: [`cfgd_core::absolutize_path`] leaves `..` as
/// a literal component, so `--config ~/.config/cfgd/../cfgd/cfgd.yaml` named
/// the default directory under a spelling no string comparison matches, and a
/// `--config` pointed at whatever the default directory is a symlink to named
/// it under another.
///
/// Both answers are [`cfgd_core::names_the_same_path`]'s, which folds the
/// spellings before it asks the inode question: a `..` walking back through a
/// component that does not exist (`<default>/absent/../cfgd.yaml`) stats
/// nothing, so the inode question cannot be asked about it at all.
/// The occupancy probe then reads the DEFAULT directory, which is the
/// directory the refusal is about: the fold is a comparison value, so where the
/// match came from the inode it names a path that is not that directory, and
/// probing it answered about the caller's spelling instead of about what the
/// default holds. The message still names the path the caller wrote.
fn refuse_occupied_default_destination(dest: &Path) -> anyhow::Result<()> {
    let Some(default) = cfgd_core::named_default_config_dir(dest, cfgd_core::Scope::User) else {
        return Ok(());
    };
    let Some(finding) = occupied_default_destination(&default) else {
        return Ok(());
    };
    let shown = cfgd_core::fold_home_in_text(&dest.display_posix());
    Err(crate::cli::cli_error_with_hints(
        shown.clone(),
        "config_dir_occupied",
        format!("Refusing to write into the default config directory {shown}: {finding}."),
        serde_json::json!({ "destination": shown, "finding": finding }),
        vec![HintCommands::new(
            "Name a destination, or point --config at the config you want this run to use:",
            [
                "cfgd init <dir> --from <source>",
                "cfgd apply --from <source> --config <dir>/cfgd.yaml",
            ],
        )],
    ))
}

/// The origin URL and HEAD commit a checkout is really at.
///
/// Read off the repository rather than taken from the caller's argument: the
/// rows below report on a directory somebody else may have populated, and
/// echoing the requested URL there would state as fact the one thing those rows
/// cannot know. Either half answers `None` when it cannot be read.
fn checkout_facts(dir: &Path) -> (Option<String>, Option<String>) {
    let Ok(repo) = git2::Repository::open(dir) else {
        return (None, None);
    };
    let origin = repo
        .find_remote("origin")
        .ok()
        .and_then(|remote| remote.url().ok().map(cfgd_core::display_url));
    let commit = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .map(|commit| commit.id().to_string())
        .map(|id| cfgd_core::short_commit(&id).to_string());
    (origin, commit)
}

/// The detail slot of any row naming a config directory `init` did not create
/// on this run: which origin, at which revision.
///
/// `init` is the surface that MINTS the checkout every later surface reports
/// on, and it is the only one that runs before there is any state to read the
/// answer back out of. A row naming only the directory cfgd picked tells the
/// reader where the files went and nothing about which repository, or which
/// revision of it, the machine is about to reconcile from — and on the
/// already-populated arms that directory may hold a different remote entirely.
///
/// `None` for a directory that is no checkout at all (a scaffolded config), so
/// a row about one renders exactly as it always has.
pub(super) fn checkout_detail(dir: &Path) -> Option<String> {
    match checkout_facts(dir) {
        (Some(url), Some(commit)) => Some(format!("{url} {}", commit_detail(&commit))),
        (Some(url), None) => Some(url),
        (None, Some(commit)) => Some(commit_detail(&commit)),
        (None, None) => None,
    }
}

/// The revision half of a checkout detail, spelled once: `at <commit>`.
///
/// `short_commit` owns a commit's display FORM; nothing owned its SPELLING,
/// and the gap let the clone row put a bare `27d1d2046c0a` in the same slot,
/// after the same em dash, in the same dim style as every other detail the run
/// prints — each of which names its unit (`3 vars, 3 aliases`, `5 already
/// deployed`, `4 already installed`). Nothing there names the hex token a commit, and a
/// second `cfgd init` reports the same fact about the same directory in the
/// other shape.
///
/// A commit rendered into a named table COLUMN takes neither: the header is
/// its noun.
pub(super) fn commit_detail(commit: &str) -> String {
    format!("at {commit}")
}

/// A clone of `url`, or the checkout that follows it, that did not complete.
fn clone_refusal(url: &str, message: String) -> anyhow::Error {
    crate::cli::cli_error(url, "clone_failed", message, serde_json::json!({}))
}

/// Clone `url` into `target_dir`, which may already hold cfgd's own
/// directories, and check out `branch` when one is named. A clone or a branch
/// that fails leaves `target_dir` holding what it held before.
///
/// git clones into an empty directory alone, so beside those the checkout is
/// made in a sibling directory and its entries are moved in. A repository
/// entry named like one that is already there refuses the clone before
/// anything moves, and a move that fails puts the moved entries back.
fn clone_beside_own_directories(
    target_dir: &Path,
    url: &str,
    branch: Option<&str>,
    printer: &Printer,
) -> anyhow::Result<()> {
    let refusal = |e: String| clone_refusal(url, format!("Clone failed: {e}"));
    let held: Vec<_> = std::fs::read_dir(target_dir)
        .into_iter()
        .flatten()
        .collect::<Result<_, _>>()?;
    let parent = target_dir
        .parent()
        .filter(|_| !held.is_empty() && held.iter().all(|e| is_own_directory(target_dir, e)));
    let Some(parent) = parent else {
        cfgd_core::sources::git_clone_with_fallback(url, target_dir, printer).map_err(refusal)?;
        // git clones into an empty directory alone, so all of it is the clone's.
        return check_out_branch(target_dir, url, branch).inspect_err(|_| {
            if let Err(e) = empty_directory(target_dir) {
                printer
                    .status(
                        Role::Warn,
                        format!(
                            "Could not remove the clone in {}; delete it before trying again",
                            cfgd_core::fold_home_in_text(&target_dir.display_posix())
                        ),
                    )
                    .detail(e.to_string());
            }
        });
    };

    let staging = tempfile::Builder::new()
        .prefix(".cfgd-clone-")
        .tempdir_in(parent)?;
    cfgd_core::sources::git_clone_with_fallback(url, staging.path(), printer).map_err(refusal)?;
    check_out_branch(staging.path(), url, branch)?;
    let names = names_beside_own_directories(staging.path(), target_dir, url)?;
    for (moved, name) in names.iter().enumerate() {
        // unrecorded-write-ok: moves the user's own cloned repository into place
        if let Err(e) = std::fs::rename(staging.path().join(name), target_dir.join(name)) {
            for name in &names[..moved] {
                // unrecorded-write-ok: undoes the moves of a clone that stopped halfway
                std::fs::rename(target_dir.join(name), staging.path().join(name))?;
            }
            return Err(refusal(e.to_string()));
        }
    }
    Ok(())
}

/// The names of the entries of `clone`, refused when `target_dir` already holds
/// one of them.
fn names_beside_own_directories(
    clone: &Path,
    target_dir: &Path,
    url: &str,
) -> anyhow::Result<Vec<std::ffi::OsString>> {
    let names = std::fs::read_dir(clone)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    match names
        .iter()
        .find(|name| target_dir.join(name).symlink_metadata().is_ok())
    {
        Some(taken) => Err(clone_refusal(
            url,
            format!(
                "Clone failed: the repository carries `{}`, which cfgd keeps its own files in",
                cfgd_core::to_posix_string(Path::new(taken))
            ),
        )),
        None => Ok(names),
    }
}

/// Clone `url` into `scratch` for a preview of a run that would clone it into
/// `planned`, and say so. `planned` is left as it is, and one the run could not
/// clone into is refused here too.
pub(super) fn clone_for_preview(
    scratch: &Path,
    planned: &Path,
    url: &str,
    branch: Option<&str>,
    printer: &Printer,
) -> anyhow::Result<()> {
    let held: Vec<_> = match std::fs::read_dir(planned) {
        Ok(entries) => entries.collect::<Result<_, _>>()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(clone_refusal(url, format!("Clone failed: {e}"))),
    };
    let shown = cfgd_core::fold_home_in_text(&planned.display_posix());
    if !held.iter().all(|entry| is_own_directory(planned, entry)) {
        return Err(clone_refusal(
            url,
            format!("Clone failed: {shown} is not an empty directory"),
        ));
    }
    // git's transcript names the directory it writes, which this run removes.
    let quiet = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
    printer
        .narrate_silent(format!("Cloning {}", cfgd_core::display_url(url)), |_| {
            cfgd_core::sources::git_clone_with_fallback(url, scratch, &quiet)
        })
        .map_err(|e| {
            // absolute-path-ok: searched for in git's message, which spells it so
            let made = scratch.display().to_string(); // native-ok: git's own spelling, searched for
            clone_refusal(url, format!("Clone failed: {}", e.replace(&made, &shown)))
        })?;
    check_out_branch(scratch, url, branch)?;
    names_beside_own_directories(scratch, planned, url)?;

    let mut row = printer.status(
        Role::Pending,
        format!("Would clone {} into {shown}", cfgd_core::display_url(url)),
    );
    if let Some(commit) = checkout_facts(scratch).1 {
        row = row.detail(commit_detail(&commit));
    }
    drop(row);
    if let Some(branch) = branch {
        printer
            .status(Role::Pending, "Would check out branch")
            .qualifier(branch);
    }
    Ok(())
}

/// Remove everything inside `dir` and keep `dir` itself.
fn empty_directory(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Put a fresh clone of `url` on `branch`, following the remote's branch of
/// that name. `None` stays on the remote's default branch, which has to hold a
/// commit.
pub(super) fn check_out_branch(
    clone: &Path,
    url: &str,
    branch: Option<&str>,
) -> anyhow::Result<()> {
    let repo = git2::Repository::open(clone)
        .map_err(|e| clone_refusal(url, format!("Failed to open cloned repo: {e}")))?;
    let not_found = |subject: &str, message: String| {
        crate::cli::cli_error(
            subject,
            "not_found",
            message,
            serde_json::json!({ "url": url }),
        )
    };
    let Some(branch) = branch else {
        return repo.head().map(|_| ()).map_err(|_| {
            not_found(
                url,
                "The remote's default branch holds no commit; clone another one with \
                 `cfgd init --from <url> --branch <name>`"
                    .to_string(),
            )
        });
    };
    if repo.head().is_ok_and(|head| head.shorthand() == Ok(branch)) {
        return Ok(());
    }
    let remote_branch = format!("origin/{branch}");
    // A clone made with a depth holds the default branch alone.
    let held = repo.revparse_single(&remote_branch).is_ok()
        || cfgd_core::sources::git_fetch_branch(clone, url, branch)
            .map_err(|e| clone_refusal(url, format!("Failed to fetch branch '{branch}': {e}")))?;
    if !held {
        return Err(not_found(
            branch,
            format!("Branch '{branch}' not found in remote"),
        ));
    }
    let obj = repo
        .revparse_single(&remote_branch)
        .map_err(|e| clone_refusal(url, format!("Failed to read branch '{branch}': {e}")))?;
    repo.checkout_tree(&obj, None)
        .map_err(|e| clone_refusal(url, format!("Failed to checkout '{branch}': {e}")))?;
    // HEAD on a branch that does not exist would have no commit, and every file
    // would count as added.
    obj.peel_to_commit()
        .and_then(|commit| repo.branch(branch, &commit, false))
        .and_then(|mut local| local.set_upstream(Some(&remote_branch)))
        .map_err(|e| clone_refusal(url, format!("Failed to create branch '{branch}': {e}")))?;
    repo.set_head(&format!("refs/heads/{branch}"))
        .map_err(|e| clone_refusal(url, format!("Failed to set HEAD to '{branch}': {e}")))
}

/// Clone a remote repo into the target directory, on `branch` or on the
/// remote's default branch.
pub(super) fn clone_into(
    target_dir: &Path,
    url: &str,
    branch: Option<&str>,
    printer: &Printer,
) -> anyhow::Result<()> {
    // Named here because this is the one row the clone path prints about it.
    if target_dir.join(".git").exists() {
        let mut row = printer.status(
            Role::Info,
            format!(
                "Skipped clone into {}",
                cfgd_core::fold_home_in_text(&target_dir.posix().to_string())
            ),
        );
        if let Some(detail) = checkout_detail(target_dir) {
            row = row.detail(detail);
        }
        drop(row);
        return Ok(());
    }

    clone_beside_own_directories(target_dir, url, branch, printer)?;

    let mut row = printer.status(
        Role::Ok,
        format!(
            "Cloned {} into {}",
            cfgd_core::display_url(url),
            cfgd_core::fold_home_in_text(&target_dir.posix().to_string())
        ),
    );
    // The subject already carries the URL, so this arm cannot take
    // `checkout_detail` wholesale — only its revision spelling.
    if let Some(commit) = checkout_facts(target_dir).1 {
        row = row.detail(commit_detail(&commit));
    }
    drop(row);

    if let Some(branch) = branch {
        printer
            .status(Role::Info, "Checked out branch")
            .qualifier(branch);
    }

    Ok(())
}
