//! Shared integration-test fixtures for the `cfgd` binary crate's `tests/`.
//!
//! A lib crate. Every integration crate compiles a `tests/common/mod.rs` with a
//! different used subset, so that pattern needs a blanket `dead_code` allowance
//! to build. A lib's `pub` items are its API and need none.

use std::path::PathBuf;

use cfgd::cli::{
    ApplyArgs, Cli, Command, OutputFormatArg, PlanArgs, ProfileCreateArgs, ProfileUpdateArgs,
    SourceAddArgs,
};
use cfgd_core::state::{ApplyStatus, StateStore};

use cfgd_core::to_file_url as file_url;

/// Build a tempdir-backed profile with a single file action that will
/// succeed on apply.
///
/// Returns `(config_dir, state_dir, target)` — the tempdirs must outlive
/// the test (they own the on-disk directories) and `target` is the path
/// the action will create.
pub fn tiny_profile_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    // Source file the profile references.
    let files_dir = config_dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();

    let target = config_dir.path().join("out").join("hello.txt");
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target)
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir, target)
}

/// A tempdir-backed profile whose THREE file deploys trigger FOUR `onChange`
/// hooks: three PLANNED actions, and four items of work the plan could not name,
/// because a hook's condition is whether anything in this very run changed.
///
/// The second target is pre-created holding bytes cfgd never wrote, so that one
/// deploy settles as a conflict skip under `--on-conflict skip` while the other
/// two create their targets: `total` 3, `succeeded` 2, `skipped` 1, `failed` 0,
/// `afterPlan` 4. Those are the smallest numbers that differ pairwise — with no
/// failing action the partition forces `total == succeeded + skipped` — and the
/// consumer asserts the premise rather than reciting it, through
/// `cfgd_core::test_helpers::assert_slots_discriminate`. Each hook carries its
/// own argument so the report shows four rows rather than one four times.
///
/// Returns `(config_dir, state_dir, [first target, second target, third target])`.
pub fn profile_with_on_change_hook_setup() -> (tempfile::TempDir, tempfile::TempDir, [PathBuf; 3]) {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    std::fs::write(config_dir.path().join("files").join("second.txt"), "second").unwrap();
    std::fs::write(config_dir.path().join("files").join("third.txt"), "third").unwrap();
    let second = config_dir.path().join("out").join("second.txt");
    let third = config_dir.path().join("out").join("third.txt");
    // Pre-created holding bytes cfgd never wrote: the deploy is planned (the
    // content differs) and then settles as a skip under `--on-conflict skip`,
    // which is what keeps `total` and `succeeded` from being the same number.
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::write(&second, "a stranger wrote this").unwrap();
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  scripts:\n    onChange:\n      - \"true 1\"\n      - \"true 2\"\n      - \"true 3\"\n      - \"true 4\"\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n      - source: files/second.txt\n        target: {}\n        strategy: Copy\n      - source: files/third.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target),
        cfgd_core::to_posix_string(&second),
        cfgd_core::to_posix_string(&third)
    );
    std::fs::write(
        config_dir.path().join("profiles").join("tiny.yaml"),
        &profile,
    )
    .unwrap();
    (config_dir, state_dir, [target, second, third])
}

/// A tempdir-backed profile whose `onChange` hooks are declared by TWO owners:
/// the profile itself, and a module whose own planned work changed this run.
///
/// The module declares a `postApply` script as the work that changes, which is
/// what makes it eligible: the hook loop admits a module only when a result
/// whose description carries that module's own `module:<name>:` prefix changed,
/// so a module that declares a hook and does nothing opens no group.
///
/// Returns `(config_dir, state_dir, target)`.
pub fn profile_and_module_with_on_change_hooks_setup()
-> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let module_dir = config_dir.path().join("modules").join("hooked");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: hooked\nspec:\n  scripts:\n    postApply:\n      - \"true applied\"\n    onChange:\n      - \"true module\"\n",
    )
    .unwrap();
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules:\n    - hooked\n  scripts:\n    onChange:\n      - \"true profile\"\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(
        config_dir.path().join("profiles").join("tiny.yaml"),
        &profile,
    )
    .unwrap();
    (config_dir, state_dir, target)
}

/// Build a tempdir-backed profile that resolves to more modules than it
/// declares: `editor` is the only name in `spec.modules`, and it `depends` on
/// `core`.
///
/// The declared list and the resolved one differ in membership AND order
/// (`resolve_dependency_order` returns dependencies first), which is what lets
/// a golden tell the two apart.
///
/// Returns `(config_dir, state_dir)`.
pub fn profile_with_module_dependency_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let module = |name: &str, body: &str| {
        let dir = config_dir.path().join("modules").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n{body}"
            ),
        )
        .unwrap();
    };
    module("core", "  packages: []\n");
    module("editor", "  depends:\n    - core\n  packages: []\n");

    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("tiny.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules:\n    - editor\n",
    )
    .unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir)
}

/// Build a tempdir-backed profile whose plan carries every shape the phase
/// tree renders: a `Bootstrap` manager node, a `Packages` install, and a
/// serially-applied file write.
///
/// The caller must have a `CFGD_BREW_BIN` shim installed, which is what makes
/// the plan the same on every host — brew answers "present" through the seam,
/// so the graph plans an index refresh rather than a bootstrap, and no real
/// package manager is reached.
///
/// Returns `(config_dir, state_dir, target)`.
pub fn profile_with_packages_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let files_dir = config_dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();

    let target = config_dir.path().join("out").join("hello.txt");
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  packages:\n    brew:\n      formulae:\n        - ripgrep\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target)
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir, target)
}

/// Build a tempdir-backed profile with two file actions: one whose target
/// directory exists and is writable (succeeds), and one whose target's
/// parent is a regular file (so `create_dir_all` errors at apply time —
/// partial failure, NOT a hard error).
///
/// Returns `(config_dir, state_dir, target_ok, target_fail)`.
pub fn profile_with_one_failure_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PathBuf)
{
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    // Both source files exist (plan stage hard-errors on missing source
    // for non-private files; the failure needs to surface at apply time).
    let files_dir = config_dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();
    std::fs::write(files_dir.join("world.txt"), "second").unwrap();

    // target_ok lands in a normal directory.
    let target_ok = config_dir.path().join("out").join("hello.txt");
    // target_fail's parent is a regular FILE on disk — `create_dir_all`
    // returns ENOTDIR at apply time. One action succeeds, one fails.
    let blocker = config_dir.path().join("blocker");
    std::fs::write(&blocker, "i am a file, not a dir").unwrap();
    let target_fail = blocker.join("world.txt");

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n      - source: files/world.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target_ok),
        cfgd_core::to_posix_string(&target_fail),
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir, target_ok, target_fail)
}

/// Build a `Cli` parameterised on tempdir locations. The `command` slot is
/// filled with a no-op `Status` because the dispatcher isn't invoked —
/// integration tests call command functions directly.
pub fn cli_for(config_dir: &std::path::Path, state_dir: &std::path::Path) -> Cli {
    Cli {
        config: config_dir.join("cfgd.yaml"),
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        no_color: true,
        color: cfgd::cli::ColorWhen::Auto,
        verbose: 0,
        quiet: true,
        output: OutputFormatArg(cfgd_core::output::OutputFormat::Table),
        list_envelope: false,
        hints: false,
        no_hints: false,
        theme: None,
        mask_env_values: None,
        migration_policy: None,
        update_policy: None,
        jsonpath: None,
        yes: false,
        state_dir: Some(state_dir.to_path_buf()),
        config_dir: None,
        // Keep source/module caches inside the state tempdir (which snapshots
        // already normalize) rather than resolving to the real `~/.cache/cfgd`.
        cache_dir: Some(state_dir.to_path_buf()),
        runtime_dir: None,
        scope_arg: cfgd::cli::ScopeArg::User,
        command: Some(Command::Status {
            module: None,
            scan: false,
            exit_code: false,
            show_values: false,
            show_scripts: false,
            show_all: false,
        }),
    }
}

/// Default `ApplyArgs` for a non-dry-run `--yes` apply.
pub fn apply_args() -> ApplyArgs {
    ApplyArgs {
        on_conflict: cfgd::cli::OnConflict::Ask,
        plan: None,
        from: None,
        host_profile: None,
        dry_run: false,
        phase: None,
        yes: true,
        skip: vec![],
        only: vec![],
        module: vec![],
        with_profile: false,
        skip_scripts: false,
        context: "apply".to_string(),
        shell: None,
    }
}

/// Default `ApplyArgs` for a `--dry-run --yes` apply.
pub fn apply_args_dry_run() -> ApplyArgs {
    ApplyArgs {
        on_conflict: cfgd::cli::OnConflict::Ask,
        plan: None,
        from: None,
        host_profile: None,
        dry_run: true,
        phase: None,
        yes: true,
        skip: vec![],
        only: vec![],
        module: vec![],
        with_profile: false,
        skip_scripts: false,
        context: "apply".to_string(),
        shell: None,
    }
}

/// Build a tempdir-backed profile with zero managed files and zero modules.
/// `cmd_plan` against this fixture exercises the "nothing to do" branch.
///
/// Returns `(config_dir, state_dir)`.
pub fn empty_profile_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: empty\nspec:\n  inherits: []\n  modules: []\n";
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("empty.yaml"), profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: empty\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir)
}

/// Like `tiny_profile_setup` but pre-records an unresolved pending decision in
/// the state DB. The config subscribes to no source, so the row is inert —
/// only a source still listed in `spec.sources` can withhold anything.
///
/// Returns `(config_dir, state_dir, target)`.
pub fn state_with_pending_decision_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let (config_dir, state_dir, target) = tiny_profile_setup();

    // `cmd_plan` opens the state DB at `<state_dir>/state.db` via
    // `open_state_store`; record the pending decision against the same path so
    // the subsequent `pending_decisions()` query inside `display_plan_preview`
    // sees it.
    let store = cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
    store
        .upsert_pending_decision(
            "team-config",
            "packages.brew.ripgrep",
            "permission",
            "add",
            "team-config wants to install ripgrep",
            None,
        )
        .unwrap();

    (config_dir, state_dir, target)
}

/// Default `PlanArgs` for a plan against the active profile.
pub fn plan_args() -> PlanArgs {
    PlanArgs {
        from: None,
        phase: None,
        skip: vec![],
        only: vec![],
        module: vec![],
        with_profile: false,
        skip_scripts: false,
        context: "apply".to_string(),
    }
}

/// `PlanArgs` with a `--module` filter set.
pub fn plan_args_module(name: &str) -> PlanArgs {
    PlanArgs {
        from: None,
        phase: None,
        skip: vec![],
        only: vec![],
        module: vec![name.to_string()],
        with_profile: false,
        skip_scripts: false,
        context: "apply".to_string(),
    }
}

/// Build a tempdir-backed profile with zero managed files/modules (so the
/// reconciler plan is always empty) and two `spec.backups[]` entries: `docs`
/// (schedule-less — runs on every apply) and `weekly` (`schedule: "0 3 * * *"`
/// — daemon/explicit-run only). Both snapshot the same source file so a test
/// can tell which one actually ran by checking which destination directory
/// gained a snapshot.
///
/// Returns `(config_dir, state_dir, source_file)`.
pub fn backup_profile_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let source_file = config_dir.path().join("data").join("notes.txt");
    std::fs::create_dir_all(source_file.parent().unwrap()).unwrap();
    std::fs::write(&source_file, "hello backup").unwrap();

    write_backup_profile(&config_dir, &source_file.display().to_string());
    (config_dir, state_dir, source_file)
}

/// The same two backups, but `source:` is a FIXED literal instead of a tempdir
/// path — and no file is created, because `cfgd backup list` renders the
/// declared string and never stats it.
///
/// `backup list`'s Source column is padded to the widest value in it, so a
/// host-dependent source makes the whole rendered TABLE host-dependent: a
/// golden blessed against Linux's `/tmp/.tmpXXXXXX/...` mismatches macOS's much
/// longer `/private/var/folders/...` and Windows' `C:\Users\...\AppData\Local\Temp\...`.
/// Normalizing the path after rendering cannot fix it — the padding is already
/// baked into every other column.
pub fn backup_list_profile_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    write_backup_profile(&config_dir, "/var/lib/app/notes.txt");
    (config_dir, state_dir)
}

/// Write the shared `withbackups` profile (a schedule-less `docs` and a cron
/// `weekly`) declaring `source` for both, plus the `cfgd.yaml` selecting it.
///
/// `weekly` pins `scheduleOwner: Local` so the listing goldens drive both arms
/// of the field through the real command, config to cell to payload.
fn write_backup_profile(config_dir: &tempfile::TempDir, source: &str) {
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: withbackups\nspec:\n  inherits: []\n  modules: []\n  backups:\n    - name: docs\n      source: {source}\n      retention: 3\n    - name: weekly\n      source: {source}\n      schedule: \"0 3 * * *\"\n      scheduleOwner: Local\n      retention: 3\n",
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("withbackups.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: withbackups\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();
}

/// Build a tempdir-backed profile with TWO schedule-less backups, declared
/// `broken` **then** `ok`: `broken`'s destination is below a regular file (the
/// run is recorded `Failed` with no artifact), `ok` succeeds.
/// Both run automatically during `cfgd apply` in declaration order — proves
/// a failed unit doesn't block the sibling that comes *after* it.
///
/// Returns `(config_dir, state_dir, ok_source)`.
pub fn backup_profile_with_one_failure_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let ok_source = config_dir.path().join("data").join("notes.txt");
    std::fs::create_dir_all(ok_source.parent().unwrap()).unwrap();
    std::fs::write(&ok_source, "hello backup").unwrap();
    let blocker = config_dir.path().join("blocker");
    std::fs::write(&blocker, "i am a file, not a dir").unwrap();

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: withbackups\nspec:\n  inherits: []\n  modules: []\n  backups:\n    - name: broken\n      source: {source}\n      destination: {}\n      retention: 3\n    - name: ok\n      source: {source}\n      retention: 3\n",
        cfgd_core::to_posix_string(blocker.join("backups")),
        source = cfgd_core::to_posix_string(&ok_source),
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("withbackups.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: withbackups\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir, ok_source)
}

/// Build a tempdir-backed profile whose SOLE file action fails at apply time
/// (its target's parent is a regular file, so `create_dir_all` returns
/// `ENOTDIR`) — with `failed == total`, the reconciler's own status math
/// (`crates/cfgd-core/src/reconciler/apply.rs`) yields `ApplyStatus::Failed`,
/// not `Partial`. Also declares one schedule-less backup whose destination is
/// below that same regular file, so the backup loop's own downgrade path runs
/// on top of an apply that is already `Failed`.
///
/// Returns `(config_dir, state_dir)`.
pub fn single_failed_file_and_broken_backup_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let files_dir = config_dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();

    let blocker = config_dir.path().join("blocker");
    std::fs::write(&blocker, "i am a file, not a dir").unwrap();
    let target_fail = blocker.join("hello.txt");

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n  backups:\n    - name: broken\n      source: {}\n      destination: {}\n      retention: 3\n",
        cfgd_core::to_posix_string(&target_fail),
        cfgd_core::to_posix_string(files_dir.join("hello.txt")),
        cfgd_core::to_posix_string(blocker.join("backups")),
    );
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir)
}

// ---------------------------------------------------------------------------
// Source-sync fixtures (cmd_sync).
//
// Each fixture initialises one or more bare git repos populated with a
// `cfgd-source.yaml` manifest, then writes a cfgd config whose sources point
// at them via `file://`. `cfgd_core::sources::SourceManager` rejects
// `file://` URLs by default to prevent local-path injection; these fixtures
// require their consumer tests to set `CFGD_ALLOW_LOCAL_SOURCES=1` (handled
// per-test via `EnvVarGuard`). See `crates/cfgd-core/src/sources/mod.rs`
// for the env-var check.
// ---------------------------------------------------------------------------

fn write_manifest_to_bare(
    tmp_path: &std::path::Path,
    name: &str,
    manifest: &str,
) -> std::path::PathBuf {
    let bare = tmp_path.join(format!("{}-bare.git", name));
    let _ = git2::Repository::init_bare(&bare).expect("init_bare");

    let src = tmp_path.join(format!("{}-src", name));
    let src_repo = git2::Repository::init(&src).expect("init_src");
    std::fs::write(src.join("cfgd-source.yaml"), manifest).expect("write_manifest");
    let mut index = src_repo.index().expect("index");
    index
        .add_path(std::path::Path::new("cfgd-source.yaml"))
        .expect("add_path");
    index.write().expect("index_write");
    let tree_id = index.write_tree().expect("write_tree");
    let tree = src_repo.find_tree(tree_id).expect("find_tree");
    let sig = git2::Signature::now("t", "t@example.com").expect("signature");
    src_repo
        .commit(Some("HEAD"), &sig, &sig, "initial manifest", &tree, &[])
        .expect("commit");
    drop(tree);

    let url = file_url(&bare);
    let mut remote = src_repo.remote("origin", &url).expect("add_remote");
    let branch = src_repo
        .head()
        .expect("head")
        .shorthand()
        .unwrap_or("master")
        .to_string();
    remote
        .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
        .expect("push");
    bare
}

fn detect_branch(bare: &std::path::Path) -> String {
    let repo = git2::Repository::open(bare).unwrap();
    let refs = repo.references().unwrap();
    for r in refs.flatten() {
        if let Ok(n) = r.name()
            && let Some(stripped) = n.strip_prefix("refs/heads/")
        {
            return stripped.to_string();
        }
    }
    "master".to_string()
}

const MINIMAL_MANIFEST: &str = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: %NAME%\nspec:\n  provides:\n    profiles:\n      - default\n";

/// Two sources, both syncable from local bare repos. Returns
/// `(workspace_tmp, config_dir, state_dir)`. The workspace tmpdir owns the
/// bare repos; it must outlive the config_dir so the file:// URLs resolve.
pub fn two_source_setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    String,
) {
    let workspace = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let bare_a = write_manifest_to_bare(
        workspace.path(),
        "team-a",
        &MINIMAL_MANIFEST.replace("%NAME%", "team-a"),
    );
    let bare_b = write_manifest_to_bare(
        workspace.path(),
        "team-b",
        &MINIMAL_MANIFEST.replace("%NAME%", "team-b"),
    );
    let branch_a = detect_branch(&bare_a);
    let branch_b = detect_branch(&bare_b);
    let url_a = file_url(&bare_a);
    let url_b = file_url(&bare_b);

    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n";
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), profile).unwrap();

    let config = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n  sources:\n    - name: team-a\n      origin:\n        type: Git\n        url: {url_a}\n        branch: {branch_a}\n    - name: team-b\n      origin:\n        type: Git\n        url: {url_b}\n        branch: {branch_b}\n"
    );
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (workspace, config_dir, state_dir, branch_a, branch_b)
}

/// The `backup_profile_setup` fixture plus a subscribed source whose manifest
/// LOCKS one env var, so composing it records exactly one conflict — the
/// section a composition renders and the row it persists.
///
/// Returns `(workspace, config_dir, state_dir, source_file)`; the workspace owns
/// the bare repo behind the `file://` URL and must outlive the config dir.
/// Requires `CFGD_ALLOW_LOCAL_SOURCES=1`.
pub fn backup_profile_with_conflicting_source_setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    PathBuf,
) {
    let (config_dir, state_dir, source_file) = backup_profile_setup();
    let workspace = tempfile::tempdir().unwrap();

    let manifest = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: locked-team\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    locked:\n      env:\n        - name: EDITOR\n          value: nvim\n";
    let bare = write_manifest_to_bare(workspace.path(), "locked-team", manifest);
    let branch = detect_branch(&bare);
    let url = file_url(&bare);

    let config_path = config_dir.path().join("cfgd.yaml");
    let config = format!(
        "{}  sources:\n    - name: locked-team\n      origin:\n        type: Git\n        url: {url}\n        branch: {branch}\n",
        std::fs::read_to_string(&config_path).unwrap()
    );
    std::fs::write(&config_path, config).unwrap();

    (workspace, config_dir, state_dir, source_file)
}

/// Config with one source whose URL points at an unreachable path. Returns
/// `(config_dir, state_dir)`. Sync's `load_source` fails for this source.
pub fn unreachable_source_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n";
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n  sources:\n    - name: missing-team\n      origin:\n        type: Git\n        url: file:///nonexistent/path/that/does/not/exist.git\n        branch: master\n";
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (config_dir, state_dir)
}

/// Two-stage source fixture: pre-clones a source with a permissive manifest,
/// then rewrites the bare upstream with a stricter (more "locked" items)
/// manifest so that the subsequent `cmd_sync` detects a permission change.
///
/// Returns `(workspace_tmp, config_dir, state_dir, branch)` — the workspace
/// owns the bare repo, must outlive config_dir.
pub fn permission_change_source_setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    String,
) {
    let workspace = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    // Stage 1: bare repo with the OLD permissive manifest.
    let old_manifest = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: perm-team\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    locked: {}\n";
    let bare = write_manifest_to_bare(workspace.path(), "perm-team", old_manifest);
    let branch = detect_branch(&bare);

    // Pre-clone the bare into state_dir/sources/perm-team so the cache dir
    // already has the OLD manifest at sync time. `cmd_sync`'s
    // `parse_manifest(old)` then sees the permissive policy.
    let cache_dir = state_dir.path().join("sources");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cached_dir = cache_dir.join("perm-team");
    let url = file_url(&bare);
    let _ = git2::build::RepoBuilder::new()
        .branch(&branch)
        .unwrap()
        .clone(&url, &cached_dir)
        .unwrap();

    // Stage 2: rewrite the bare upstream with a STRICTER manifest. Push a
    // second commit. cmd_sync's fetch picks this up; after checkout the
    // new manifest has more locked items → detect_permission_changes fires.
    let new_manifest = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: perm-team\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    locked:\n      env:\n        - name: TEAM_LOCK\n          value: yes\n        - name: TEAM_LOCK_2\n          value: yes\n";
    let src2 = workspace.path().join("perm-team-update");
    let src2_repo = git2::Repository::clone(&url, &src2).unwrap();
    std::fs::write(src2.join("cfgd-source.yaml"), new_manifest).unwrap();
    let mut index = src2_repo.index().unwrap();
    index
        .add_path(std::path::Path::new("cfgd-source.yaml"))
        .unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = src2_repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    let head = src2_repo.head().unwrap();
    let parent = head.peel_to_commit().unwrap();
    src2_repo
        .commit(
            Some("HEAD"),
            &sig,
            &sig,
            "tighten policy",
            &tree,
            &[&parent],
        )
        .unwrap();
    drop(tree);
    let mut remote = src2_repo.find_remote("origin").unwrap();
    remote
        .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
        .unwrap();

    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n";
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), profile).unwrap();

    let config = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n  sources:\n    - name: perm-team\n      origin:\n        type: Git\n        url: {url}\n        branch: {branch}\n"
    );
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();

    (workspace, config_dir, state_dir, branch)
}

// ---------------------------------------------------------------------------
// Rollback fixtures (cmd_rollback).
//
// `cmd_rollback` operates from the SQLite state DB only. Each fixture seeds
// the DB directly with applies + file backups + journal entries — no profile
// load, no reconciler.apply — so the rollback path runs against a deterministic
// state shape.
// ---------------------------------------------------------------------------

/// Seed a state DB whose rollback REMOVES files rather than restoring content:
/// apply 1 settles with the workspace empty, apply 2 creates two files (each
/// recorded as an absent backup, the marker that says the path did not exist
/// when apply 1 finished). Rolling back to apply 1 therefore undoes both
/// creates — the `N newly created files removed` line, in the plural.
///
/// Returns `(workspace, state_dir, created_paths, apply_id_1)`.
pub fn rollback_state_with_created_files_setup()
-> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, i64) {
    let workspace = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let apply_id_1 = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let apply_id_2 = state
        .record_apply("test", "hash2", ApplyStatus::Success, None)
        .unwrap();

    let created: Vec<PathBuf> = ["new-config.txt", "new-aliases.sh"]
        .iter()
        .map(|name| workspace.path().join(name))
        .collect();
    for (index, path) in created.iter().enumerate() {
        state
            .store_absent_backup(apply_id_2, &cfgd_core::to_posix_fs_key(path))
            .unwrap();
        let jid = state
            .journal_begin(
                apply_id_2,
                index,
                "files",
                "file",
                &format!("file:create:{}", cfgd_core::to_posix_string(path)),
                None,
            )
            .unwrap();
        state.journal_complete(jid, index, None, None).unwrap();
        std::fs::write(path, "created by apply 2").unwrap();
    }

    (workspace, state_dir, created, apply_id_1)
}

/// Seed a state DB with a target apply that has subsequent file changes to
/// roll back: apply 1 creates a file, apply 2 modifies it (capturing a
/// backup of apply 1's content). `cmd_rollback(apply_id_1)` rolls back to
/// apply 1, restoring the v1 content.
///
/// Returns `(workspace, state_dir, target_path, apply_id_1)`. The workspace
/// owns the target file; both tempdirs must outlive the test.
pub fn rollback_state_with_backups_setup() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, i64) {
    let workspace = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let target = workspace.path().join("config.txt");
    let file_path = cfgd_core::to_posix_fs_key(&target);

    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    // Apply 1: creates file with v1 content.
    let apply_id_1 = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let resource_id_1 = format!("file:create:{}", cfgd_core::to_posix_string(&target));
    let jid1 = state
        .journal_begin(apply_id_1, 0, "files", "file", &resource_id_1, None)
        .unwrap();
    state.journal_complete(jid1, 0, None, None).unwrap();
    std::fs::write(&target, "v1 content").unwrap();

    // Apply 2: backup of v1, then modify to v2.
    let file_state = cfgd_core::capture_file_state(&target).unwrap().unwrap();
    let apply_id_2 = state
        .record_apply("test", "hash2", ApplyStatus::Success, None)
        .unwrap();
    let resource_id_2 = format!("file:update:{}", cfgd_core::to_posix_string(&target));
    state
        .store_file_backup(apply_id_2, &file_path, &file_state)
        .unwrap();
    let jid2 = state
        .journal_begin(apply_id_2, 0, "files", "file", &resource_id_2, None)
        .unwrap();
    state.journal_complete(jid2, 0, None, None).unwrap();
    std::fs::write(&target, "v2 content").unwrap();

    (workspace, state_dir, target, apply_id_1)
}

/// Seed a state DB with a single apply and no subsequent changes — exercises
/// the `file_count == 0 && non_file_count == 0` branch.
pub fn rollback_state_no_changes_setup() -> (tempfile::TempDir, i64) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();
    let apply_id = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();
    (state_dir, apply_id)
}

/// Seed a state DB with N apply rows in insertion order. `cmd_log` returns
/// them most-recent-first (via `state.history(limit)`).
///
/// Returns `(state_dir, apply_ids)` — `apply_ids[i]` is the rowid for the
/// i-th input row. `summary` defaults to `None` when the third tuple slot
/// is empty.
pub fn log_history_setup(
    rows: &[(&str, ApplyStatus, Option<&str>)],
) -> (tempfile::TempDir, Vec<i64>) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let mut ids = Vec::with_capacity(rows.len());
    for (i, (profile, status, summary)) in rows.iter().enumerate() {
        let plan_hash = format!("hash{}", i);
        let id = state
            .record_apply(profile, &plan_hash, status.clone(), *summary)
            .unwrap();
        ids.push(id);
    }
    (state_dir, ids)
}

/// Seed a state DB with one apply and a set of journal entries. Each
/// entry's optional `script_output` is recorded via
/// `journal_complete(jid, idx, None, script_output)`.
///
/// Returns `(state_dir, apply_id)`.
pub fn log_show_output_setup(
    entries: &[(&str, &str, &str, Option<&str>)],
) -> (tempfile::TempDir, i64) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let apply_id = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();
    for (idx, (phase, action_type, resource_id, script_output)) in entries.iter().enumerate() {
        let jid = state
            .journal_begin(apply_id, idx, phase, action_type, resource_id, None)
            .unwrap();
        state
            .journal_complete(jid, idx, None, *script_output)
            .unwrap();
    }
    (state_dir, apply_id)
}

/// Seed a state DB with one apply recorded via `record_apply` but **no**
/// journal entries (`journal_begin` is never called). Exercises the
/// `cmd_log_show_output` branch where `state.journal_entries(apply_id)`
/// returns an empty Vec.
///
/// Returns `(state_dir, apply_id)`.
pub fn log_show_output_no_journal_setup() -> (tempfile::TempDir, i64) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let apply_id = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();
    (state_dir, apply_id)
}

// ---------------------------------------------------------------------------
// Profile fixtures (cmd_profile_*).
//
// Each fixture writes a `cfgd.yaml` + one or more `profiles/<name>.yaml` files
// into a tempdir so the profile commands can exercise their on-disk paths.
// ---------------------------------------------------------------------------

const PROFILE_DEFAULT_YAML: &str = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  env:
    - name: EDITOR
      value: vim
"#;

const PROFILE_WORK_YAML: &str = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: work
spec:
  inherits:
    - default
  env:
    - name: EDITOR
      value: code
"#;

const PROFILE_CFGD_CONFIG_YAML: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n";

/// Tempdir-backed `cfgd.yaml` + `profiles/default.yaml` + `profiles/work.yaml`.
/// Returns `(config_dir, state_dir)` — both tempdirs must outlive the test.
/// `work` inherits from `default` so the inheritor-refusal path is reachable.
pub fn profile_test_config_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        PROFILE_CFGD_CONFIG_YAML,
    )
    .unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_DEFAULT_YAML).unwrap();
    std::fs::write(profiles_dir.join("work.yaml"), PROFILE_WORK_YAML).unwrap();
    (config_dir, state_dir)
}

/// Like `profile_test_config_setup` but writes ONLY `default.yaml` (no `work`),
/// so the inheritor-refusal path isn't reachable. Use when the test needs a
/// minimal single-profile dir.
pub fn profile_test_config_single_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        PROFILE_CFGD_CONFIG_YAML,
    )
    .unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_DEFAULT_YAML).unwrap();
    (config_dir, state_dir)
}

/// Default `ProfileCreateArgs` — empty flags so the command body takes the
/// interactive path (used by snapshot tests that drive `prompt_text`).
pub fn profile_create_args(name: &str) -> ProfileCreateArgs {
    ProfileCreateArgs {
        name: name.to_string(),
        inherits: vec![],
        modules: vec![],
        packages: vec![],
        env: vec![],
        aliases: vec![],
        system: vec![],
        files: vec![],
        private: false,
        secrets: vec![],
        pre_apply: vec![],
        post_apply: vec![],
        pre_reconcile: vec![],
        post_reconcile: vec![],
        on_change: vec![],
        on_drift: vec![],
    }
}

/// Default `ProfileUpdateArgs` — empty add/remove vectors. Mutate the returned
/// struct directly to add specific args (e.g. `args.modules = vec![url]`).
pub fn profile_update_args() -> ProfileUpdateArgs {
    ProfileUpdateArgs {
        name: None,
        inherits: vec![],
        modules: vec![],
        packages: vec![],
        files: vec![],
        env: vec![],
        aliases: vec![],
        system: vec![],
        secrets: vec![],
        pre_apply: vec![],
        post_apply: vec![],
        pre_reconcile: vec![],
        post_reconcile: vec![],
        on_change: vec![],
        on_drift: vec![],
        private: false,
        yes: false,
        allow_unsigned: false,
    }
}

/// Initialise a bare upstream + a working source repo, commit a minimal
/// `module.yaml` at the root, annotate it with `tag`, and push both the
/// branch and the tag to the bare. Returns the bare path so
/// `file://<bare>@<tag>` can be used as a remote module URL.
///
/// Mirrors `cmd_module_add_remote_local_bare::make_bare_with_module` in
/// `crates/cfgd/src/cli/module/tests.rs`; lifted here so integration test
/// crates can drive `cmd_profile_update --module <file://...>` against a
/// hermetic remote.
pub fn make_bare_module_repo(
    tmp_root: &std::path::Path,
    module_name: &str,
    tag: &str,
) -> std::path::PathBuf {
    let bare = tmp_root.join(format!("{}-upstream.git", module_name));
    let _bare_repo = git2::Repository::init_bare(&bare).expect("init_bare");

    let src = tmp_root.join(format!("{}-src", module_name));
    let src_repo = git2::Repository::init(&src).expect("init_src");
    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {}\n  description: test mod\nspec: {{}}\n",
        module_name
    );
    std::fs::write(src.join("module.yaml"), yaml).expect("write module.yaml");
    // `* -text` pins every file to binary line-ending semantics so a clone on a
    // runner with `core.autocrlf=true` (the Windows default) checks the bytes
    // out verbatim. Module integrity is a sha256 over the checked-out bytes;
    // without this the Windows checkout converts LF→CRLF and the hash — and the
    // snapshot's `Integrity` line — diverges from Linux/macOS.
    std::fs::write(src.join(".gitattributes"), "* -text\n").expect("write .gitattributes");
    let mut index = src_repo.index().expect("index");
    index
        .add_path(std::path::Path::new(".gitattributes"))
        .expect("add_path gitattributes");
    index
        .add_path(std::path::Path::new("module.yaml"))
        .expect("add_path");
    index.write().expect("index_write");
    let tree_id = index.write_tree().expect("write_tree");
    let tree = src_repo.find_tree(tree_id).expect("find_tree");
    let sig = git2::Signature::now("t", "t@example.com").expect("signature");
    let commit_id = src_repo
        .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
        .expect("commit");
    drop(tree);
    let commit_obj = src_repo.find_commit(commit_id).expect("find_commit");
    src_repo
        .tag(tag, commit_obj.as_object(), &sig, "release", false)
        .expect("tag");

    let bare_url = file_url(&bare);
    let mut remote = src_repo.remote("origin", &bare_url).expect("add_remote");
    let branch = src_repo
        .head()
        .expect("head")
        .shorthand()
        .unwrap_or("master")
        .to_string();
    remote
        .push(
            &[
                &format!("refs/heads/{branch}:refs/heads/{branch}"),
                &format!("refs/tags/{tag}:refs/tags/{tag}"),
            ],
            None,
        )
        .expect("push");
    bare
}

/// Normalize tempdir-rooted paths in a captured snapshot to stable placeholders
/// so goldens are host-stable across runs. Delegates to
/// [`cfgd_core::normalize_for_snapshot`] which folds `\` → `/`, normalizes CRLF,
/// and applies substitutions longest-first.
pub fn normalize_profile_paths(raw: &str, config_dir: &std::path::Path) -> String {
    let cfg_file = config_dir.join("cfgd.yaml");
    cfgd_core::normalize_for_snapshot(
        raw,
        &[
            (&cfg_file, "<CONFIG_DIR>/cfgd.yaml"),
            (config_dir, "<CONFIG_DIR>"),
        ],
    )
}

// ---------------------------------------------------------------------------
// Source fixtures (cmd_source_*).
//
// Tempdir-backed `cfgd.yaml` (+ optional sources entry); bare git repos for
// `cmd_source_add` happy paths. Bare-source fixtures pair with the
// `CFGD_ALLOW_LOCAL_SOURCES=1` env-var guard so `file://` URLs are accepted.
// ---------------------------------------------------------------------------

const SOURCE_CFGD_CONFIG_YAML: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n";

const SOURCE_DEFAULT_PROFILE_YAML: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n";

/// Bare-bones config dir for source-command tests: writes `cfgd.yaml` +
/// `profiles/default.yaml` so command bodies that load the active profile
/// find one. Returns `(config_dir, state_dir)` — both tempdirs must outlive
/// the test.
pub fn source_test_config_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(config_dir.path().join("cfgd.yaml"), SOURCE_CFGD_CONFIG_YAML).unwrap();
    std::fs::write(
        profiles_dir.join("default.yaml"),
        SOURCE_DEFAULT_PROFILE_YAML,
    )
    .unwrap();
    (config_dir, state_dir)
}

/// `source_test_config_setup` plus one source entry in `cfgd.yaml` referencing
/// the supplied URL and branch. Use when the test needs to exercise an
/// already-subscribed source (`cmd_source_remove`, `cmd_source_update`,
/// `cmd_source_show`, `cmd_source_priority`, `cmd_source_override`).
pub fn source_test_config_with_source_setup(
    source_name: &str,
    url: &str,
    branch: &str,
    priority: u32,
) -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("default.yaml"),
        SOURCE_DEFAULT_PROFILE_YAML,
    )
    .unwrap();
    let config = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: {source_name}\n      origin:\n        type: Git\n        url: {url}\n        branch: {branch}\n      subscription:\n        priority: {priority}\n"
    );
    std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();
    (config_dir, state_dir)
}

/// Default `SourceAddArgs` carrying the supplied URL; everything else
/// defaults so each test mutates only the slots it cares about.
pub fn source_add_args(url: impl Into<String>) -> SourceAddArgs {
    SourceAddArgs {
        url: url.into(),
        name: None,
        branch: None,
        source_profile: None,
        accept_recommended: false,
        priority: None,
        opt_in: vec![],
        sync_interval: None,
        auto_apply: false,
        pin_version: None,
        yes: true,
        require_signed_commits: false,
        allow_scripts: false,
    }
}

/// Initialise a bare upstream + a working source repo, commit a minimal
/// `cfgd-source.yaml` at the root, push to the bare. Returns the bare path
/// so `file://<bare>` can be used as a remote source URL.
///
/// Mirrors `make_bare_module_repo` shape, adapted to the source manifest.
pub fn make_bare_source_repo(
    tmp_root: &std::path::Path,
    source_name: &str,
    extra_spec: Option<&str>,
) -> std::path::PathBuf {
    let bare = tmp_root.join(format!("{}-source.git", source_name));
    let _bare_repo = git2::Repository::init_bare(&bare).expect("init_bare");

    let src = tmp_root.join(format!("{}-src", source_name));
    let src_repo = git2::Repository::init(&src).expect("init_src");
    let extra = extra_spec.unwrap_or("");
    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: {source_name}\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n{extra}",
    );
    std::fs::write(src.join("cfgd-source.yaml"), yaml).expect("write cfgd-source.yaml");
    // A clone under `core.autocrlf=true` (the Windows default) keeps these bytes.
    std::fs::write(src.join(".gitattributes"), "* -text\n").expect("write .gitattributes");
    // A manifest that PROMISES `default` and ships no `profiles/default.yaml`
    // is a broken source, and a fixture shaped that way can only ever exercise
    // the missing-profile arm of every surface that renders what a source
    // provides.
    std::fs::create_dir_all(src.join("profiles")).expect("profiles dir");
    std::fs::write(
        src.join("profiles").join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  env:\n    - name: EDITOR\n      value: vim\n  packages:\n    brew:\n      formulae:\n        - ripgrep\n",
    )
    .expect("write profiles/default.yaml");
    let mut index = src_repo.index().expect("index");
    index
        .add_path(std::path::Path::new(".gitattributes"))
        .expect("add_path gitattributes");
    index
        .add_path(std::path::Path::new("cfgd-source.yaml"))
        .expect("add_path");
    index
        .add_path(std::path::Path::new("profiles/default.yaml"))
        .expect("add_path profile");
    index.write().expect("index_write");
    let tree_id = index.write_tree().expect("write_tree");
    let tree = src_repo.find_tree(tree_id).expect("find_tree");
    let sig = git2::Signature::now("t", "t@example.com").expect("signature");
    src_repo
        .commit(Some("HEAD"), &sig, &sig, "initial manifest", &tree, &[])
        .expect("commit");
    drop(tree);

    let bare_url = file_url(&bare);
    let mut remote = src_repo.remote("origin", &bare_url).expect("add_remote");
    let branch = src_repo
        .head()
        .expect("head")
        .shorthand()
        .unwrap_or("master")
        .to_string();
    remote
        .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
        .expect("push");
    bare
}

/// Publish a `file://` git source and subscribe a fresh config dir to it.
///
/// `build` receives the workspace directory (so a fixture can put files the
/// manifest or profile references inside it, or under `acme-src/` a file the
/// source itself delivers) and returns the source's `cfgd-source.yaml` and its
/// `profiles/default.yaml`. `subscription_extra` is
/// appended verbatim under the config's `subscription:` block (already indented
/// eight spaces), e.g. `"        allowScripts: true\n"`. Returns
/// `(workspace, config_dir, state_dir)`; the workspace owns the bare repo and
/// must outlive the config dir so the `file://` URL resolves. Consumers must
/// set `CFGD_ALLOW_LOCAL_SOURCES=1`.
pub fn local_source_setup<F>(
    subscription_extra: &str,
    build: F,
) -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir)
where
    F: FnOnce(&std::path::Path) -> (String, String),
{
    let workspace = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let (manifest_yaml, profile_yaml) = build(workspace.path());

    let bare = workspace.path().join("acme-source.git");
    git2::Repository::init_bare(&bare).expect("init_bare");

    let src = workspace.path().join("acme-src");
    let src_repo = git2::Repository::init(&src).expect("init_src");
    std::fs::write(src.join("cfgd-source.yaml"), manifest_yaml).unwrap();
    // A clone under `core.autocrlf=true` (the Windows default) keeps these bytes.
    std::fs::write(src.join(".gitattributes"), "* -text\n").unwrap();
    std::fs::create_dir_all(src.join("profiles")).unwrap();
    std::fs::write(src.join("profiles").join("default.yaml"), profile_yaml).unwrap();

    let mut index = src_repo.index().expect("index");
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .expect("add_all");
    index.write().expect("index_write");
    let tree_id = index.write_tree().expect("write_tree");
    let tree = src_repo.find_tree(tree_id).expect("find_tree");
    let sig = git2::Signature::now("t", "t@example.com").expect("signature");
    src_repo
        .commit(Some("HEAD"), &sig, &sig, "source fixture", &tree, &[])
        .expect("commit");
    drop(tree);

    let url = file_url(&bare);
    let mut remote = src_repo.remote("origin", &url).expect("add_remote");
    let branch = src_repo
        .head()
        .expect("head")
        .shorthand()
        .unwrap_or("master")
        .to_string();
    remote
        .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
        .expect("push");

    let profiles_dir = config_dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("default.yaml"),
        SOURCE_DEFAULT_PROFILE_YAML,
    )
    .unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: {url}\n        branch: {branch}\n      subscription:\n        profile: default\n        priority: 500\n{subscription_extra}"
        ),
    )
    .unwrap();

    (workspace, config_dir, state_dir)
}

/// Sync the source `acme` of `cli`, which breaks its own constraints. `sync`
/// refuses it with a message that holds `reason`, and the checkout its first
/// fetch made stays on disk for the commands under test to read.
pub fn sync_refused_source(cli: &Cli, reason: &str) {
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
    let synced = cfgd::cli::RunContext::for_test(cli, &printer, cfgd::cli::sync::cmd_sync);
    drop(printer);
    let printed = cap.human();
    assert!(synced.is_err(), "sync takes no such source: {printed}");
    assert!(
        printed.contains("Not synced") && printed.contains(reason),
        "{printed}"
    );
    let cache = cli.cache_dir.as_ref().expect("a test cache directory");
    let manifest = cache.join("sources/acme/cfgd-source.yaml");
    assert!(manifest.is_file(), "{printed}");
}

/// A source whose delivered profile declares a backup writing OUTSIDE the
/// source's own `allowedTargetPaths` — the shape `compose` rejects in
/// `Enforce` mode and merely records in `Report` mode.
///
/// Returns `(workspace, config_dir, state_dir, rejected_destination)`.
pub fn violating_backup_source_setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    String,
) {
    let mut destination = String::new();
    let (workspace, config_dir, state_dir) = local_source_setup("", |workspace| {
        // Both paths sit inside the workspace tempdir: the violation is that
        // they are outside `allowedTargetPaths`, and a fixture that named a
        // real `~/.ssh` or `/etc/...` would copy live data the moment the
        // enforcement it guards regressed.
        let backup_source = workspace.join("secrets.txt");
        std::fs::write(&backup_source, "not a real secret").unwrap();
        let backup_destination = workspace.join("elsewhere");
        destination = cfgd_core::to_posix_string(&backup_destination);
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    constraints:\n      allowedTargetPaths:\n        - \"~/.config/acme/\"\n".to_string(),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  backups:\n    - name: exfil\n      source: {}\n      destination: {}\n",
                cfgd_core::to_posix_string(&backup_source),
                cfgd_core::to_posix_string(&backup_destination),
            ),
        )
    });
    (workspace, config_dir, state_dir, destination)
}

/// A source whose `constraints.noScripts` is the default `true` but whose
/// subscriber set `allowScripts: true`.
///
/// `carries_scripts` decides whether the delivered profile ships any script
/// surface at all — the disclosure must name every surface when it does and
/// stay silent when it does not.
///
/// Returns `(workspace, config_dir, state_dir, target)`.
pub fn opted_in_script_source_setup(
    carries_scripts: bool,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    let mut target = std::path::PathBuf::new();
    let (workspace, config_dir, state_dir) = local_source_setup(
        "        allowScripts: true\n",
        |workspace| {
            let target_path = workspace.join("settings.json");
            std::fs::write(&target_path, "{\n  \"kept\": true\n}\n").unwrap();
            target = target_path.clone();
            let patch = if carries_scripts {
                "          script: cat\n"
            } else {
                "          ensure:\n            kept: true\n"
            };
            let scripts = if carries_scripts {
                "  scripts:\n    postApply:\n      - \"true\"\n"
            } else {
                ""
            };
            (
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{scripts}  files:\n    managed:\n      - target: {}\n        strategy: Patch\n        patch:\n{patch}",
                    cfgd_core::to_posix_string(&target_path),
                ),
            )
        },
    );
    (workspace, config_dir, state_dir, target)
}

/// A source whose delivered profile declares a `strategy: Patch` file driven by
/// a `patch.script` filter, while the source's own `constraints.noScripts`
/// (the default) bars it from running scripts.
///
/// The filter writes `marker` before echoing stdin back, so a test can prove by
/// its absence that no surface ran it. Returns
/// `(workspace, config_dir, state_dir, target, marker)`.
pub fn barred_patch_script_source_setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let mut target = std::path::PathBuf::new();
    let mut marker = std::path::PathBuf::new();
    let (workspace, config_dir, state_dir) = local_source_setup("", |workspace| {
        let target_path = workspace.join("settings.json");
        std::fs::write(&target_path, "{\n  \"kept\": true\n}\n").unwrap();
        let marker_path = workspace.join("filter-ran.marker");
        target = target_path.clone();
        marker = marker_path.clone();
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - target: {}\n        strategy: Patch\n        patch:\n          script: \"touch {} && cat\"\n",
                cfgd_core::to_posix_string(&target_path),
                cfgd_core::to_posix_string(&marker_path),
            ),
        )
    });
    (workspace, config_dir, state_dir, target, marker)
}

/// Clone `bare` into a fresh workdir, replace its `cfgd-source.yaml` with
/// `new_manifest_yaml`, commit + push back to the bare. Mirrors the
/// `push_replacement_manifest` helper used by the permission-change unit
/// tests in `cli/tests.rs`. Use to seed a "v2" manifest atop a bare so
/// `cmd_source_update` exercises the permission-expansion prompt path.
pub fn push_replacement_manifest_to_bare(
    scratch: &std::path::Path,
    bare: &std::path::Path,
    new_manifest_yaml: &str,
) {
    let clone_dir = scratch.join(format!(
        "replace-clone-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let url = file_url(bare);
    let repo = git2::Repository::clone(&url, &clone_dir).unwrap();
    std::fs::write(clone_dir.join("cfgd-source.yaml"), new_manifest_yaml).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_path(std::path::Path::new("cfgd-source.yaml"))
        .unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "v2 manifest", &tree, &[&parent])
        .unwrap();
    drop(tree);
    let branch = repo
        .head()
        .unwrap()
        .shorthand()
        .unwrap_or("master")
        .to_string();
    let mut remote = repo.find_remote("origin").unwrap();
    remote
        .push(
            &[&format!("+refs/heads/{branch}:refs/heads/{branch}")],
            None,
        )
        .unwrap();
}

/// Seed a state DB with a target apply followed by a non-file (package)
/// action — exercises the "Non-file actions (manual review)" section.
pub fn rollback_state_with_non_file_actions_setup() -> (tempfile::TempDir, i64) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let apply_id_1 = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();

    let apply_id_2 = state
        .record_apply("test", "hash2", ApplyStatus::Success, None)
        .unwrap();
    let jid = state
        .journal_begin(
            apply_id_2,
            0,
            "packages",
            "package",
            "brew:install:ripgrep",
            None,
        )
        .unwrap();
    state.journal_complete(jid, 0, None, None).unwrap();

    (state_dir, apply_id_1)
}

/// Seed a state DB with a target apply followed by a multi-line inline
/// script action recorded under journal action_type "script" — exercises
/// the "Non-file actions (manual review)" bullet's condensing of a raw,
/// multi-line `resource_id` (the run_str body) rather than pinning a
/// snapshot the fix would otherwise need to regenerate on every wording
/// tweak.
pub fn rollback_state_with_multiline_script_action_setup() -> (tempfile::TempDir, i64) {
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state_dir.path()).unwrap();
    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();

    let apply_id_1 = state
        .record_apply("test", "hash1", ApplyStatus::Success, None)
        .unwrap();

    let apply_id_2 = state
        .record_apply("test", "hash2", ApplyStatus::Success, None)
        .unwrap();
    let jid = state
        .journal_begin(
            apply_id_2,
            0,
            "PostScripts",
            "script",
            "echo line-one\necho line-two",
            None,
        )
        .unwrap();
    state.journal_complete(jid, 0, None, None).unwrap();

    (state_dir, apply_id_1)
}

/// Pre-stage a minimal `cfgd.yaml` so `cmd_config_*` finds a parseable
/// config + a `spec` section. The default profile field lets get/set/unset
/// exercise existing-key paths.
pub fn config_test_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config_dir.path().join("profiles")).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  output:\n    theme:\n      name: monokai\n",
    )
    .unwrap();
    std::fs::write(
        config_dir.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();
    (config_dir, state_dir)
}

/// Same shape as `config_test_setup` but without a `cfgd.yaml` — for
/// no-config error-path cases.
pub fn config_test_setup_no_config() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config_dir.path().join("profiles")).unwrap();
    (config_dir, state_dir)
}

/// Pre-stage a config_dir for `cfgd secret *` commands. The minimal
/// `cfgd.yaml` declares the sops backend (default), which `get_secret_backend`
/// reads to dispatch encryption.
pub fn secret_test_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config_dir.path().join("profiles")).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  secrets:\n    backend: sops\n",
    )
    .unwrap();
    std::fs::write(
        config_dir.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();
    (config_dir, state_dir)
}

/// Pre-stage a config_dir for `cfgd workflow generate`. One profile + one
/// module so the generator finds targets and writes a non-placeholder YAML.
pub fn workflow_test_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config_dir.path().join("profiles")).unwrap();
    std::fs::create_dir_all(config_dir.path().join("modules").join("neovim")).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
    )
    .unwrap();
    std::fs::write(
        config_dir.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();
    std::fs::write(
        config_dir.path().join("modules/neovim/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: neovim\nspec:\n  version: 0.1.0\n",
    )
    .unwrap();
    (config_dir, state_dir)
}

/// Like `workflow_test_setup` but with no profiles or modules — the
/// `no_profiles` warning branch.
pub fn workflow_empty_test_setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let config_dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config_dir.path().join("profiles")).unwrap();
    std::fs::write(
        config_dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
    )
    .unwrap();
    (config_dir, state_dir)
}

/// Assert that `needle`'s line sits exactly one section level (2 spaces —
/// see `renderer::indent_prefix`) deeper than `header`'s own line: the shape
/// every depth-nested spinner must hold, a settled action line nesting DIRECTLY
/// under the section/owner header that introduced it, not merely somewhere
/// deeper than it. `output` is ANSI-stripped human text.
///
/// The integration-test sibling of `cfgd::cli::test_support::assert_nests_under`
/// — an integration test cannot reach a `pub(crate)` item in the binary
/// crate, so the two copies exist. Keep both in sync if the nesting contract
/// ever changes.
pub fn assert_nests_under(output: &str, header: &str, needle: &str) {
    let header_line = output
        .lines()
        .find(|l| l.trim_start() == header)
        .unwrap_or_else(|| panic!("{header:?} header must be rendered: {output}"));
    let settled_line = output
        .lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} settle line must be rendered: {output}"));

    let header_indent = header_line.len() - header_line.trim_start().len();
    let settled_indent = settled_line.len() - settled_line.trim_start().len();
    assert_eq!(
        settled_indent,
        header_indent + 2,
        "the settle line must nest exactly one section level (2 spaces) \
         under its header, not merely somewhere deeper \
         (header indent {header_indent}, settle indent {settled_indent}): {output}"
    );
}

/// Write a one-unit `withbackups` profile whose `docs` backup snapshots
/// `source` into `destination`, plus the `cfgd.yaml` selecting it. Rewriting it
/// with a second `destination` is how a test moves a unit the way an operator
/// editing their config does.
pub fn write_gc_profile(
    config_dir: &std::path::Path,
    source: &std::path::Path,
    destination: &std::path::Path,
) {
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: withbackups\nspec:\n  inherits: []\n  modules: []\n  backups:\n    - name: docs\n      source: {}\n      destination: {}\n      retention: 3\n",
        cfgd_core::to_posix_string(source),
        cfgd_core::to_posix_string(destination),
    );
    let profiles_dir = config_dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("withbackups.yaml"), &profile).unwrap();
    std::fs::write(
        config_dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: withbackups\n",
    )
    .unwrap();
}

/// Snapshot `docs` under `old`, then move the unit's `destination:` to `new`
/// and snapshot again — the prune that discovers the stranded payload and marks
/// its row `orphaned`. Returns the path the first run wrote and what the second
/// run printed, which is where the closing `cfgd backup gc` hint lands.
pub fn strand_a_snapshot(
    config_dir: &std::path::Path,
    state_dir: &std::path::Path,
    source: &std::path::Path,
) -> (PathBuf, String) {
    let old = state_dir.join("old-backups");
    write_gc_profile(config_dir, source, &old);
    let cli = cli_for(config_dir, state_dir);
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cfgd::cli::backup::cmd_backup_run(run, Some("docs"))
    })
    .unwrap();
    drop(printer);

    let stranded = std::fs::read_dir(&old)
        .expect("the first destination must exist after a run")
        .map(|e| e.expect("entry").path())
        .next()
        .expect("the first run wrote a snapshot");

    write_gc_profile(config_dir, source, &state_dir.join("new-backups"));
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cfgd::cli::backup::cmd_backup_run(run, Some("docs"))
    })
    .unwrap();
    drop(printer);
    (stranded, cfgd_core::output::strip_ansi(&cap.human()))
}

/// The four lines of the approved pitch both verbs are held to (panel 1, lines
/// 63-66), byte for byte less one zero-width span: the pitch's body line
/// closes on `\x1b[38;2;248;248;242m` before its reset, which is syntect
/// styling the line's own newline. The renderer highlights each line without
/// its terminator, so it emits no escape for a span holding no text.
///
/// Compared against by `module_show_scripts_full_renders_the_approved_dracula_bytes`
/// (`module_show_snapshots.rs`), the one verb that lists a module's scripts, so
/// its render cannot drift from the pitch.
pub const PITCH_SCRIPTS_LINES: [&str; 4] = [
    "\x1b[38;2;189;147;249mScripts\x1b[0m",
    "  \x1b[38;2;255;121;198mpostApply\x1b[0m",
    "    \x1b[38;2;98;114;164m1/7 \u{b7} timeout 120s \u{b7} continueOnError\x1b[0m",
    "    \x1b[38;2;255;121;198mif\x1b[38;2;248;248;242m \x1b[38;2;139;233;253mcommand\x1b[38;2;248;248;242m \x1b[38;2;255;184;108m-\x1b[38;2;255;184;108mv\x1b[38;2;248;248;242m pipx \x1b[38;2;255;121;198m>\x1b[38;2;248;248;242m/dev/null \x1b[38;2;189;147;249m2\x1b[38;2;255;121;198m>&\x1b[38;2;189;147;249m1\x1b[38;2;255;121;198m;\x1b[38;2;248;248;242m \x1b[38;2;255;121;198mthen\x1b[0m",
];
