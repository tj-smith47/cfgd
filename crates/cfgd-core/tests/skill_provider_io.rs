//! End-to-end filesystem behavior of the `SkillProvider` default `install` /
//! `remove` / `list` impls: idempotent surgical writes, AGENTS.md
//! managed-block surgery preserving surrounding bytes, whole-file roundtrip with
//! empty-dir cleanup, and the `list` payload + version-stamp staleness flag.
//!
//! Every test that resolves a user-scope path holds a test home, and every test
//! installing a managed section holds a temp runtime dir, where that install
//! takes its lock. Both are per thread, so a worker thread is started through
//! `spawn_thread_with_test_home`.

use cfgd_core::generate::{SkillKind, skill_model_for};
use cfgd_core::providers::skill::{
    ClaudeCodeProvider, CodexProvider, SkillProvider, SkillScope, all_skill_providers,
    install_skill, remove_skill,
};
use cfgd_core::test_helpers::CwdGuard;
use cfgd_core::with_test_home;

/// A temp runtime dir for the calling thread, where the managed-section
/// install takes its lock.
fn temp_runtime_dir() -> (tempfile::TempDir, cfgd_core::DirEnvGuard) {
    let runtime = tempfile::tempdir().expect("runtime tempdir");
    let guard = cfgd_core::with_test_dir_env(
        cfgd_core::CFGD_RUNTIME_DIR_ENV,
        Some(&*runtime.path().to_string_lossy()),
    );
    (runtime, guard)
}

#[test]
#[serial_test::serial]
fn install_then_remove_is_clean_roundtrip() {
    let home = tempfile::tempdir().expect("tempdir");
    with_test_home(home.path(), || {
        let provider = ClaudeCodeProvider;
        let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));

        let path = provider
            .install(&model, SkillScope::User)
            .expect("install writes the SKILL.md");

        // The file lands at the provider's user-scope target under the test HOME,
        // with exactly the rendered contents (not merely "contains").
        let expected_path = provider
            .target_path(SkillKind::Module, SkillScope::User)
            .expect("home resolves")
            .expect("user scope has a target");
        assert_eq!(path, expected_path);
        assert!(
            path.starts_with(home.path()),
            "must write under test HOME: {path:?}"
        );
        assert!(path.ends_with(".claude/skills/cfgd-module/SKILL.md"));
        let on_disk = std::fs::read_to_string(&path).expect("read installed file");
        assert_eq!(
            on_disk,
            provider
                .render(&model, SkillScope::User)
                .expect("render is infallible for these fixtures")
                .contents
        );

        let parent = path.parent().expect("file has a parent dir");
        assert!(parent.is_dir(), "cfgd-module dir created");

        // remove deletes the file AND the now-empty cfgd-<kind> parent dir.
        let removed = remove_skill(
            &provider,
            SkillKind::Module,
            SkillScope::User,
            env!("CARGO_PKG_VERSION"),
            None,
        )
        .expect("remove succeeds");
        assert_eq!(removed.as_deref(), Some(path.as_path()));
        assert!(!path.exists(), "SKILL.md must be gone after remove");
        assert!(!parent.exists(), "emptied cfgd-module dir must be removed");

        // A second remove is a reported no-op (nothing installed → None).
        let again = provider
            .remove(
                SkillKind::Module,
                SkillScope::User,
                env!("CARGO_PKG_VERSION"),
            )
            .expect("second remove succeeds");
        assert_eq!(again, None, "remove on absent skill is a None no-op");
    });
}

#[test]
#[serial_test::serial]
fn agents_md_managed_section_surgery_preserves_user_content() {
    let home = tempfile::tempdir().expect("tempdir");
    let _runtime = temp_runtime_dir();
    with_test_home(home.path(), || {
        let provider = CodexProvider;
        let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));

        let target = provider
            .target_path(SkillKind::Module, SkillScope::User)
            .expect("home resolves")
            .expect("user scope has a target");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir ~/.codex");

        // Seed user content BOTH above and below where the cfgd block will splice.
        // The block appends after existing content, so both halves are "before" the
        // block on disk; this asserts every original byte survives verbatim.
        let seed = "# My AGENTS.md\n\nTop user guidance.\n\nBottom user guidance.\n";
        std::fs::write(&target, seed).expect("seed AGENTS.md");

        let path = provider
            .install(&model, SkillScope::User)
            .expect("codex install splices the block");
        assert_eq!(path, target);

        let after_install = std::fs::read_to_string(&target).expect("read after install");
        // The cfgd block is present, fully delimited by its kind-stamped markers.
        let begin = "<!-- cfgd:skill:module -->";
        let end = "<!-- /cfgd:skill:module -->";
        assert!(after_install.contains(begin), "begin marker present");
        assert!(after_install.contains(end), "end marker present");
        let bpos = after_install.find(begin).expect("begin offset");
        let epos = after_install.find(end).expect("end offset");
        assert!(bpos < epos, "begin precedes end");

        // The user's seed survives byte-identically as the file's leading bytes:
        // splice appends, so `after_install` starts with the trimmed seed + blank.
        assert!(
            after_install.starts_with(seed.trim_end_matches('\n')),
            "user content above the block must be byte-identical, got:\n{after_install}"
        );
        // And the literal user lines are still present, unmangled.
        assert!(after_install.contains("Top user guidance."));
        assert!(after_install.contains("Bottom user guidance."));

        // remove excises ONLY the block, leaving the file with user content intact.
        let removed = provider
            .remove(
                SkillKind::Module,
                SkillScope::User,
                env!("CARGO_PKG_VERSION"),
            )
            .expect("codex remove succeeds");
        assert_eq!(removed.as_deref(), Some(target.as_path()));
        let after_remove =
            std::fs::read_to_string(&target).expect("file still exists after remove");
        assert!(target.exists(), "codex remove leaves the shared file");
        assert!(
            !after_remove.contains(begin),
            "block markers gone after remove"
        );
        assert!(!after_remove.contains(end));
        // Surrounding bytes restored byte-identical to the original seed (the
        // excise collapses the trailing whitespace it added back to the seed).
        assert_eq!(
            after_remove, seed,
            "removing the block must restore the original user bytes verbatim"
        );
    });
}

#[test]
#[serial_test::serial]
fn agents_md_inplace_block_preserves_trailing_user_content() {
    let home = tempfile::tempdir().expect("tempdir");
    let _runtime = temp_runtime_dir();
    with_test_home(home.path(), || {
        let provider = CodexProvider;
        let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));

        let target = provider
            .target_path(SkillKind::Module, SkillScope::User)
            .expect("home resolves")
            .expect("user scope has a target");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir ~/.codex");

        let begin = "<!-- cfgd:skill:module -->";
        let end = "<!-- /cfgd:skill:module -->";
        let leading = "# My AGENTS.md\n\nTop user guidance.\n\n";
        // An already-present cfgd block with a STALE body, plus user prose AFTER the end
        // marker. This forces install down `splice_block`'s in-place REPLACE path
        // (block_span returns Some) rather than the append path — the only path that
        // can drop or duplicate trailing bytes if the splice ever appended instead.
        let trailing = "\n\n## My custom section\n\nTRAILING_SENTINEL line below the block.\n";
        let seed = format!("{leading}{begin}\nSTALE BODY — must be replaced.\n{end}{trailing}");
        std::fs::write(&target, &seed).expect("seed AGENTS.md with an existing block");

        let path = provider
            .install(&model, SkillScope::User)
            .expect("codex install splices in place");
        assert_eq!(path, target);

        let after = std::fs::read_to_string(&target).expect("read after install");
        // The block was replaced in place, not appended: exactly one begin/end pair.
        assert_eq!(
            after.matches(begin).count(),
            1,
            "in-place replace must not duplicate the begin marker, got:\n{after}"
        );
        assert_eq!(after.matches(end).count(), 1, "exactly one end marker");
        // Leading user prose is byte-preserved as the file head.
        assert!(
            after.starts_with(leading),
            "leading user bytes must survive verbatim, got:\n{after}"
        );
        // Trailing user prose after the end marker survives — the in-place splice
        // re-emits `existing[end..]` unchanged, so the sentinel and its section header
        // remain. This is the assertion that goes red if splice ever appended.
        assert!(
            after.contains("## My custom section"),
            "trailing user section header must survive, got:\n{after}"
        );
        assert!(
            after.contains("TRAILING_SENTINEL line below the block."),
            "trailing user sentinel must survive in place, got:\n{after}"
        );
        // The block body was actually refreshed: the stale body is gone and the
        // freshly-rendered guidance landed between the markers.
        assert!(
            !after.contains("STALE BODY — must be replaced."),
            "stale block body must be replaced, got:\n{after}"
        );
        let fresh_body = provider
            .render(&model, SkillScope::User)
            .expect("render is infallible for these fixtures")
            .managed_section
            .expect("codex renders a managed section")
            .body;
        assert!(
            after.contains(&fresh_body),
            "the rendered body must be spliced in, got:\n{after}"
        );

        // remove excises only the block; both halves of user prose round-trip
        // (modulo the documented blank-line collapse around the excised span).
        let removed = provider
            .remove(
                SkillKind::Module,
                SkillScope::User,
                env!("CARGO_PKG_VERSION"),
            )
            .expect("codex remove succeeds");
        assert_eq!(removed.as_deref(), Some(target.as_path()));
        let after_remove = std::fs::read_to_string(&target).expect("file survives remove");
        assert!(
            !after_remove.contains(begin) && !after_remove.contains(end),
            "block markers gone after remove, got:\n{after_remove}"
        );
        assert!(
            after_remove.contains("Top user guidance."),
            "leading user prose round-trips, got:\n{after_remove}"
        );
        assert!(
            after_remove.contains("## My custom section")
                && after_remove.contains("TRAILING_SENTINEL line below the block."),
            "trailing user prose round-trips after excise, got:\n{after_remove}"
        );
    });
}

#[test]
#[serial_test::serial]
fn project_scope_install_leaves_no_lock_file_in_project_dir() {
    // Regression: the managed-section advisory lock used to be taken in the
    // target file's PARENT, which for codex Project scope is the user's project
    // repo root (`<cwd>/AGENTS.md`). That littered a pid-stamped `apply.lock`
    // beside the user's content. The lock must live in cfgd's owner-private
    // runtime dir instead, keyed by a hash of the absolute target path — the
    // project dir must stay clean.
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let runtime = tempfile::tempdir().expect("runtime tempdir");

    let _runtime_env = cfgd_core::with_test_dir_env(
        cfgd_core::CFGD_RUNTIME_DIR_ENV,
        Some(&*runtime.path().join("not/yet").to_string_lossy()),
    );
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");

    with_test_home(home.path(), || {
        let provider = CodexProvider;
        let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));

        let target = provider
            .target_path(SkillKind::Module, SkillScope::Project)
            .expect("home resolves")
            .expect("project scope has a target");
        // The target is the project-root AGENTS.md (its parent is the cwd).
        // `target_path` derives the parent from `std::env::current_dir()`; the
        // two sides can carry different but equivalent spellings of the same
        // dir: macOS resolves the `TMPDIR` symlink (`/var/...` → `/private/var/...`)
        // and Windows hands back an 8.3 short name (`RUNNER~1`) without the
        // `\\?\` verbatim prefix that `canonicalize` adds. Canonicalize BOTH
        // sides and fold the verbatim prefix away so the comparison is in one
        // normalized space on every OS.
        let target_parent = target.parent().expect("target has a parent");
        let canon_parent =
            std::fs::canonicalize(target_parent).expect("canonicalize target parent");
        let project_root = std::fs::canonicalize(project.path()).expect("canonicalize project dir");
        assert_eq!(
            cfgd_core::strip_windows_verbatim(&canon_parent.to_string_lossy()),
            cfgd_core::strip_windows_verbatim(&project_root.to_string_lossy()),
            "codex Project target must be rooted at the project cwd: {target:?}"
        );

        let path = provider
            .install(&model, SkillScope::Project)
            .expect("codex project install splices the block");
        assert_eq!(path, target);

        // (a) AGENTS.md exists in the project dir with the managed block.
        let on_disk = std::fs::read_to_string(&target).expect("read AGENTS.md");
        assert!(
            on_disk.contains("<!-- cfgd:skill:module -->"),
            "managed block must be written, got:\n{on_disk}"
        );

        // (b) THE REGRESSION: no apply.lock litters the project dir.
        let stray_lock = project.path().join("apply.lock");
        assert!(
            !stray_lock.exists(),
            "install must not drop a lock file in the project repo: {stray_lock:?}"
        );
        // No stray files at all beyond AGENTS.md.
        let entries: Vec<_> = std::fs::read_dir(project.path())
            .expect("read project dir")
            .map(|entry| {
                entry
                    .expect("the walk must read every directory entry")
                    .file_name()
            })
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("AGENTS.md")],
            "project dir must contain only AGENTS.md, got: {entries:?}"
        );

        // (c) The lock is gone too, with every directory it was taken in.
        assert_no_entries(runtime.path());
    });
}

/// Fail on anything a released lock left in the runtime directory.
fn assert_no_entries(dir: &std::path::Path) {
    let left: Vec<_> = std::fs::read_dir(dir)
        .expect("read the runtime dir")
        .map(|entry| entry.expect("the walk must read every entry").file_name())
        .collect();
    assert!(left.is_empty(), "left behind in {dir:?}: {left:?}");
}

/// Install and remove the codex module skill in `project`, the working directory.
fn codex_project_round_trip(project: &std::path::Path) {
    let agents = project.join("AGENTS.md");
    let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));
    CodexProvider
        .install(&model, SkillScope::Project)
        .expect("install");
    assert!(
        std::fs::read_to_string(&agents)
            .expect("read AGENTS.md")
            .contains("<!-- cfgd:skill:module -->")
    );
    CodexProvider
        .remove(
            SkillKind::Module,
            SkillScope::Project,
            env!("CARGO_PKG_VERSION"),
        )
        .expect("remove")
        .expect("the block was installed");
}

#[test]
#[serial_test::serial]
fn a_codex_install_and_remove_give_the_project_back_as_it_was() {
    let _runtime = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    let agents = project.path().join("AGENTS.md");

    codex_project_round_trip(project.path());
    assert!(!agents.exists(), "remove takes the file install created");

    for user in ["", "# mine\n\nkeep this", "# mine\n\nkeep this\n\n\n"] {
        std::fs::write(&agents, user).expect("write AGENTS.md");
        codex_project_round_trip(project.path());
        assert_eq!(
            std::fs::read_to_string(&agents).expect("the user's file stays"),
            user
        );
    }
}

#[test]
#[serial_test::serial]
fn removing_a_skill_takes_the_directories_its_install_made() {
    let _runtime = temp_runtime_dir();
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let state = tempfile::tempdir().expect("state tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    let version = env!("CARGO_PKG_VERSION");
    with_test_home(home.path(), || {
        for provider in all_skill_providers() {
            for scope in [SkillScope::Project, SkillScope::User] {
                let Some(target) = provider
                    .target_path(SkillKind::Module, scope)
                    .expect("both roots resolve")
                else {
                    continue;
                };
                let install = |kind| {
                    let model = skill_model_for(kind, version);
                    install_skill(provider.as_ref(), &model, scope, Some(state.path()))
                        .expect("install")
                };
                let remove = |kind| {
                    remove_skill(provider.as_ref(), kind, scope, version, Some(state.path()))
                        .expect("remove")
                };
                let root = match scope {
                    SkillScope::Project => project.path(),
                    SkillScope::User => home.path(),
                };

                let outermost = target
                    .ancestors()
                    .skip(1)
                    .take_while(|dir| !dir.exists())
                    .last();

                install(SkillKind::Module);
                let kept = install(SkillKind::Profile);
                remove(SkillKind::Module);
                assert!(kept.is_file(), "{}: a sibling skill stays", provider.id());
                remove(SkillKind::Profile);
                assert_no_entries(root);
                assert_no_entries(state.path());

                // A directory the user made first is kept, empty as it was.
                let Some(own) = outermost else { continue };
                std::fs::create_dir(own).expect("the user's directory");
                install(SkillKind::Module);
                remove(SkillKind::Module);
                assert_no_entries(own);
                assert_no_entries(state.path());
                std::fs::remove_dir(own).expect("still there");
            }
        }
    });
}

/// The directories above `target` that are missing, outermost first.
fn missing_above(target: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut missing: Vec<_> = target
        .ancestors()
        .skip(1)
        .take_while(|dir| !dir.exists())
        .map(std::path::Path::to_path_buf)
        .collect();
    missing.reverse();
    missing
}

/// Run `check` for each provider and scope with a target, under a home and a
/// project of its own, handing it the target and the state directory.
fn for_each_target(
    check: impl Fn(&dyn SkillProvider, SkillScope, &std::path::Path, &std::path::Path),
) {
    let _runtime = temp_runtime_dir();
    for provider in all_skill_providers() {
        for scope in [SkillScope::Project, SkillScope::User] {
            let home = tempfile::tempdir().expect("home tempdir");
            let project = tempfile::tempdir().expect("project tempdir");
            let state = tempfile::tempdir().expect("state tempdir");
            let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
            with_test_home(home.path(), || {
                if let Some(target) = provider
                    .target_path(SkillKind::Module, scope)
                    .expect("both roots resolve")
                {
                    check(provider.as_ref(), scope, &target, state.path());
                }
            });
        }
    }
}

fn install_module(
    provider: &dyn SkillProvider,
    scope: SkillScope,
    state: Option<&std::path::Path>,
) {
    let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));
    install_skill(provider, &model, scope, state).expect("install");
}

fn remove_module(provider: &dyn SkillProvider, scope: SkillScope, state: Option<&std::path::Path>) {
    let version = env!("CARGO_PKG_VERSION");
    remove_skill(provider, SkillKind::Module, scope, version, state)
        .expect("remove")
        .expect("it was installed");
}

/// Whichever of the directories the user made first, `cfgd-module` included,
/// stays after the removal, and the ones below it go.
#[test]
#[serial_test::serial]
fn a_directory_made_before_the_install_stays_at_every_level() {
    for_each_target(|provider, scope, target, state| {
        for own in missing_above(target) {
            std::fs::create_dir_all(&own).expect("the user's directory");
            install_module(provider, scope, Some(state));
            // A second install over the first makes nothing of its own.
            install_module(provider, scope, Some(state));
            remove_module(provider, scope, Some(state));
            assert!(own.is_dir(), "{}: {}", provider.id(), own.display());
            assert_no_entries(&own);
            assert_no_entries(state);
        }
    });
}

/// An install whose directories were deleted by hand leaves a record of them,
/// and one the user made again under the same name is theirs.
#[test]
#[serial_test::serial]
fn a_directory_made_again_by_the_user_is_not_the_first_installs() {
    for_each_target(|provider, scope, target, state| {
        let missing = missing_above(target);
        let Some(outermost) = missing.first() else {
            return;
        };
        for own in &missing {
            install_module(provider, scope, Some(state));
            std::fs::remove_dir_all(outermost).expect("deleted by hand");
            std::fs::create_dir_all(own).expect("the user's directory");
            install_module(provider, scope, Some(state));
            remove_module(provider, scope, Some(state));
            assert!(own.is_dir(), "{}: {}", provider.id(), own.display());
            assert_no_entries(own);
            assert_no_entries(state);
            std::fs::remove_dir_all(outermost).expect("still there");
        }
    });
}

/// A skill installed with no record, as releases before the record did, has only
/// the name of its directory to go by.
#[test]
#[serial_test::serial]
fn an_unrecorded_install_loses_the_directory_named_for_the_skill() {
    for_each_target(|provider, scope, target, state| {
        for record in [None, Some(state)] {
            install_module(provider, scope, None);
            // An update of that skill records nothing either.
            install_module(provider, scope, record);
            remove_module(provider, scope, record);
            let parent = target.parent().expect("a target has a directory");
            let named = parent
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("cfgd-"));
            assert_eq!(parent.exists(), !named, "{}", provider.id());
            assert_no_entries(state);
        }
    });
}

/// A record that cannot be read may name the directory as the user's, so the
/// removal leaves it.
#[test]
#[serial_test::serial]
fn a_removal_that_cannot_read_the_record_keeps_every_directory() {
    for_each_target(|provider, scope, target, state| {
        install_module(provider, scope, Some(state));
        std::fs::write(state.join("skill-dirs.json"), "{").expect("a damaged record");
        remove_module(provider, scope, Some(state));
        assert!(!target.exists(), "{}", provider.id());
        assert!(target.parent().is_some_and(|dir| dir.is_dir()));
    });
}

/// An install that fails takes away the directories it made.
#[test]
fn a_failed_install_leaves_no_directory_behind() {
    let _runtime = temp_runtime_dir();
    let home = tempfile::tempdir().expect("home tempdir");
    let state = tempfile::tempdir().expect("state tempdir");
    with_test_home(home.path(), || {
        let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));
        install_skill(
            &FailsAfterMkdir,
            &model,
            SkillScope::User,
            Some(state.path()),
        )
        .expect_err("the write fails");
        assert_no_entries(home.path());
        assert_no_entries(state.path());
    });
}

/// Claude Code whose install makes the directories and then fails.
struct FailsAfterMkdir;

impl SkillProvider for FailsAfterMkdir {
    fn id(&self) -> &'static str {
        ClaudeCodeProvider.id()
    }
    fn detect(
        &self,
        scope: SkillScope,
    ) -> cfgd_core::errors::Result<cfgd_core::providers::skill::Detection> {
        ClaudeCodeProvider.detect(scope)
    }
    fn target_path(
        &self,
        kind: SkillKind,
        scope: SkillScope,
    ) -> cfgd_core::errors::Result<Option<std::path::PathBuf>> {
        ClaudeCodeProvider.target_path(kind, scope)
    }
    fn render(
        &self,
        model: &cfgd_core::generate::SkillModel,
        scope: SkillScope,
    ) -> cfgd_core::errors::Result<cfgd_core::providers::skill::RenderedSkill> {
        ClaudeCodeProvider.render(model, scope)
    }
    fn install(
        &self,
        model: &cfgd_core::generate::SkillModel,
        scope: SkillScope,
    ) -> cfgd_core::errors::Result<std::path::PathBuf> {
        let target = self.target_path(model.kind, scope)?.expect("a target");
        std::fs::create_dir_all(target.parent().expect("a parent")).expect("mkdir");
        Err(cfgd_core::errors::SkillError::Write(std::io::Error::other("disk full")).into())
    }
}

/// A failed install releases its lock and the directories the lock was taken in.
#[test]
#[serial_test::serial]
fn a_codex_install_that_fails_leaves_the_runtime_directory_empty() {
    let (runtime, _env) = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    std::fs::create_dir(project.path().join("AGENTS.md")).expect("a directory in the way");

    CodexProvider
        .install(
            &skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION")),
            SkillScope::Project,
        )
        .expect_err("a directory cannot be edited");

    assert_no_entries(runtime.path());
}

/// A block missing one of its markers is not listed, and remove leaves the file as
/// it is.
#[test]
#[serial_test::serial]
fn a_codex_block_missing_a_marker_is_neither_listed_nor_removed() {
    let _runtime = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    let agents = project.path().join("AGENTS.md");
    let version = env!("CARGO_PKG_VERSION");
    CodexProvider
        .install(
            &skill_model_for(SkillKind::Module, version),
            SkillScope::Project,
        )
        .expect("install");
    let whole = std::fs::read_to_string(&agents).expect("read AGENTS.md");
    let list = || {
        CodexProvider
            .list(SkillScope::Project, version)
            .expect("list")
    };
    assert_eq!(list().len(), 1);

    for marker in ["<!-- cfgd:skill:module -->", "<!-- /cfgd:skill:module -->"] {
        let edited = whole.replacen(marker, "", 1);
        assert_ne!(edited, whole);
        std::fs::write(&agents, &edited).expect("write AGENTS.md");
        assert!(list().is_empty(), "without {marker}");
        let removed = CodexProvider
            .remove(SkillKind::Module, SkillScope::Project, version)
            .expect("remove");
        assert_eq!(removed, None, "without {marker}");
        assert_eq!(
            std::fs::read_to_string(&agents).expect("read AGENTS.md"),
            edited
        );
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_dangling_agents_md_link_is_replaced_by_a_regular_file() {
    let _runtime = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    let agents = project.path().join("AGENTS.md");
    std::os::unix::fs::symlink("gone.md", &agents).expect("link AGENTS.md");
    CodexProvider
        .install(
            &skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION")),
            SkillScope::Project,
        )
        .expect("install");
    assert!(!agents.is_symlink() && agents.is_file());
    assert!(!project.path().join("gone.md").exists());
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_codex_install_and_remove_write_through_a_symlinked_agents_md() {
    let _runtime = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    let agents = project.path().join("AGENTS.md");
    let shared = project.path().join("shared.md");
    std::os::unix::fs::symlink("shared.md", &agents).expect("link AGENTS.md");

    std::fs::write(&shared, "# mine\n").expect("write the shared file");
    let model = skill_model_for(SkillKind::Module, env!("CARGO_PKG_VERSION"));
    CodexProvider
        .install(&model, SkillScope::Project)
        .expect("install");
    assert!(agents.is_symlink(), "install keeps the link");
    let installed = std::fs::read_to_string(&shared).expect("read the shared file");
    assert!(installed.starts_with("# mine\n\n<!-- cfgd:skill:module -->"));
    codex_project_round_trip(project.path());
    assert!(agents.is_symlink(), "remove keeps the link");
    assert_eq!(
        std::fs::read_to_string(&shared).expect("read the shared file"),
        "# mine\n"
    );

    // A file cfgd created, moved elsewhere and linked back by the user.
    let block = &installed["# mine\n\n".len()..];
    std::fs::write(&shared, block).expect("write the shared file");
    codex_project_round_trip(project.path());
    assert!(agents.is_symlink(), "an emptied file keeps its link");
    assert_eq!(
        std::fs::read_to_string(&shared).expect("the linked file stays"),
        ""
    );
}

#[test]
#[serial_test::serial]
fn list_reads_each_codex_kinds_version_from_its_own_block() {
    let _runtime = temp_runtime_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let _cwd = CwdGuard::set(project.path()).expect("set cwd to project dir");
    for (kind, version) in [(SkillKind::Module, "9.9.1"), (SkillKind::Profile, "9.9.0")] {
        CodexProvider
            .install(&skill_model_for(kind, version), SkillScope::Project)
            .expect("install");
    }
    let listed: Vec<_> = CodexProvider
        .list(SkillScope::Project, "9.9.1")
        .expect("list")
        .into_iter()
        .map(|skill| (skill.kind, skill.cfgd_version, skill.stale))
        .collect();
    assert_eq!(
        listed,
        [
            (SkillKind::Module, Some("9.9.1".to_string()), false),
            (SkillKind::Profile, Some("9.9.0".to_string()), true),
        ]
    );
}

#[test]
#[serial_test::serial]
fn concurrent_installs_of_different_kinds_dont_corrupt_delimiters() {
    // Two concurrent installs of DIFFERENT kinds into the same AGENTS.md
    // must not corrupt delimiters. The advisory lock (`acquire_apply_lock`) is
    // non-blocking — a contending install fails fast with a lock-held error rather
    // than racing into the read-modify-write, so the integrity guarantee holds by
    // serialization. A real caller retries on that transient lock-held error; each
    // thread does the same here, which is precisely what forces them to interleave
    // on the flock. Each worker starts through `spawn_thread_with_test_home`, so
    // both resolve the same user-scope target and the same runtime dir, and
    // contend on one flock keyed off a hash of that target's absolute path.
    let home = tempfile::tempdir().expect("tempdir");

    let runtime = tempfile::tempdir().expect("runtime tempdir");
    let _runtime_env = cfgd_core::with_test_dir_env(
        cfgd_core::CFGD_RUNTIME_DIR_ENV,
        Some(&*runtime.path().to_string_lossy()),
    );
    let _home = cfgd_core::with_test_home_guard(home.path());

    let begin_profile = "<!-- cfgd:skill:profile -->";
    let end_profile = "<!-- /cfgd:skill:profile -->";
    let begin_source = "<!-- cfgd:skill:source -->";
    let end_source = "<!-- /cfgd:skill:source -->";

    let target = CodexProvider
        .target_path(SkillKind::Profile, SkillScope::User)
        .expect("home resolves")
        .expect("user scope has a target");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir ~/.codex");

    // Loop the contended spawn-join so the two installs reliably interleave on the
    // lock; kept to a bound that runs well under a second.
    const ROUNDS: usize = 200;
    let install_kind = |kind: SkillKind| {
        cfgd_core::spawn_thread_with_test_home(move || {
            let model = skill_model_for(kind, env!("CARGO_PKG_VERSION"));
            loop {
                match CodexProvider.install(&model, SkillScope::User) {
                    Ok(_) => break,
                    // The non-blocking lock surfaces contention as a lock-held
                    // error; a real caller retries, which is the contention this
                    // test means to exercise. Any other error is a genuine fault.
                    Err(e) if e.to_string().to_lowercase().contains("lock") => {
                        std::thread::yield_now();
                    }
                    Err(e) => panic!("concurrent codex install failed: {e}"),
                }
            }
        })
    };

    for _ in 0..ROUNDS {
        let t_profile = install_kind(SkillKind::Profile);
        let t_source = install_kind(SkillKind::Source);
        t_profile.join().expect("profile install thread");
        t_source.join().expect("source install thread");
    }

    let final_contents = std::fs::read_to_string(&target).expect("read final AGENTS.md");

    // Exactly one well-formed block per kind — no duplication from a lost-update race.
    for (begin, end, label) in [
        (begin_profile, end_profile, "profile"),
        (begin_source, end_source, "source"),
    ] {
        assert_eq!(
            final_contents.matches(begin).count(),
            1,
            "exactly one {label} begin marker, got:\n{final_contents}"
        );
        assert_eq!(
            final_contents.matches(end).count(),
            1,
            "exactly one {label} end marker, got:\n{final_contents}"
        );
    }

    // No torn/interleaved delimiters: each begin is immediately closed by its own end
    // with no second begin opening before it closes. Walking the markers in document
    // order must yield a strict begin→end→begin→end sequence with matching kinds.
    let mut markers: Vec<(usize, &str, bool)> = Vec::new();
    for (begin, end, _) in [
        (begin_profile, end_profile, "profile"),
        (begin_source, end_source, "source"),
    ] {
        let b = final_contents.find(begin).expect("begin present");
        let e = final_contents.find(end).expect("end present");
        markers.push((b, begin, true));
        markers.push((e, end, false));
    }
    markers.sort_by_key(|(pos, _, _)| *pos);
    let mut open_block: Option<&str> = None;
    for (_, marker, is_begin) in &markers {
        if *is_begin {
            assert!(
                open_block.is_none(),
                "a block opened before the previous one closed (torn delimiters): {marker}"
            );
            // The matching end is the begin marker with a leading slash inserted.
            open_block = Some(marker.trim_start_matches("<!-- cfgd:skill:"));
        } else {
            let opener = open_block.take().expect("an end marker with no open block");
            let closing = marker.trim_start_matches("<!-- /cfgd:skill:");
            assert_eq!(
                opener, closing,
                "end marker closes a different kind than was opened: {marker}"
            );
        }
    }
    assert!(open_block.is_none(), "unclosed block at end of file");
    assert_no_entries(runtime.path());

    // Both kinds' bodies are present and the version stamp parses out of the file.
    let profile_body = CodexProvider
        .render(
            &skill_model_for(SkillKind::Profile, env!("CARGO_PKG_VERSION")),
            SkillScope::User,
        )
        .expect("render is infallible for these fixtures")
        .managed_section
        .expect("profile section")
        .body;
    let source_body = CodexProvider
        .render(
            &skill_model_for(SkillKind::Source, env!("CARGO_PKG_VERSION")),
            SkillScope::User,
        )
        .expect("render is infallible for these fixtures")
        .managed_section
        .expect("source section")
        .body;
    assert!(
        final_contents.contains(&profile_body),
        "profile body present, got:\n{final_contents}"
    );
    assert!(
        final_contents.contains(&source_body),
        "source body present, got:\n{final_contents}"
    );
}

#[test]
#[serial_test::serial]
fn reinstall_is_idempotent_noop_diff() {
    let home = tempfile::tempdir().expect("tempdir");
    let _runtime = temp_runtime_dir();
    with_test_home(home.path(), || {
        // Whole-file provider (claude-code): second write == first write byte-for-byte.
        let claude = ClaudeCodeProvider;
        let cmodel = skill_model_for(SkillKind::Profile, env!("CARGO_PKG_VERSION"));
        let cpath = claude
            .install(&cmodel, SkillScope::User)
            .expect("first claude install");
        let first = std::fs::read_to_string(&cpath).expect("read first");
        let cpath2 = claude
            .install(&cmodel, SkillScope::User)
            .expect("second claude install");
        assert_eq!(cpath, cpath2, "same target on reinstall");
        let second = std::fs::read_to_string(&cpath2).expect("read second");
        assert_eq!(
            first, second,
            "claude-code reinstall must be byte-identical"
        );

        // Managed-section provider (codex): re-splicing the same block must not
        // duplicate it or drift surrounding bytes.
        let codex = CodexProvider;
        let xmodel = skill_model_for(SkillKind::Profile, env!("CARGO_PKG_VERSION"));
        let xtarget = codex
            .target_path(SkillKind::Profile, SkillScope::User)
            .expect("home resolves")
            .expect("codex user target");
        std::fs::create_dir_all(xtarget.parent().expect("parent")).expect("mkdir ~/.codex");
        std::fs::write(&xtarget, "# AGENTS\n\nuser line\n").expect("seed");

        let xp1 = codex
            .install(&xmodel, SkillScope::User)
            .expect("first codex install");
        let xfirst = std::fs::read_to_string(&xp1).expect("read first codex");
        let xp2 = codex
            .install(&xmodel, SkillScope::User)
            .expect("second codex install");
        assert_eq!(xp1, xp2, "same target on reinstall");
        let xsecond = std::fs::read_to_string(&xp2).expect("read second codex");
        assert_eq!(
            xfirst, xsecond,
            "codex reinstall must be byte-identical (no block duplication)"
        );
        // Exactly one cfgd block, not two.
        assert_eq!(
            xsecond.matches("<!-- cfgd:skill:profile -->").count(),
            1,
            "reinstall must not duplicate the managed block"
        );
    });
}

#[test]
#[serial_test::serial]
fn list_reports_installed_skill_with_current_version_not_stale() {
    let home = tempfile::tempdir().expect("tempdir");
    with_test_home(home.path(), || {
        let provider = ClaudeCodeProvider;
        let model = skill_model_for(SkillKind::Source, env!("CARGO_PKG_VERSION"));

        // Nothing installed yet: list at this scope is empty.
        let before = provider
            .list(SkillScope::User, env!("CARGO_PKG_VERSION"))
            .expect("list before install");
        assert!(
            before.is_empty(),
            "no skills installed yet, got: {before:?}"
        );

        let path = provider.install(&model, SkillScope::User).expect("install");

        let listed = provider
            .list(SkillScope::User, env!("CARGO_PKG_VERSION"))
            .expect("list after install");
        assert_eq!(
            listed.len(),
            1,
            "exactly the one installed skill, got: {listed:?}"
        );
        let entry = &listed[0];
        assert_eq!(entry.kind, SkillKind::Source);
        assert_eq!(entry.provider, "claude-code");
        assert_eq!(entry.path, path);
        // The stamp written at install time is the running cfgd version, so it must
        // parse back out and read as NOT stale (stamped == running).
        assert_eq!(
            entry.cfgd_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION")),
            "list must read back the stamped running version"
        );
        assert!(
            !entry.stale,
            "freshly installed skill at current version is not stale"
        );
    });
}
