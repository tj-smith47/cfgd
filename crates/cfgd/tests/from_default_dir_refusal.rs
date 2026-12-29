//! A `--from` run that names no destination must not write over the default
//! config directory.
//!
//! An e2e suite pointed `apply --from <scratch repo>` at a scratch `--config`
//! and the run cloned the fixture into the invoking user's own
//! `~/.config/cfgd` instead, because a `--config` that already existed was read
//! as "no destination given". These run the real binary: the refusal is an exit
//! code and a message, and both are what a caller in a `&&` chain sees.
//!
//! A plain directory handed to `init --from` is the user's own too, so a run
//! that reads its config from there leaves its files as they were.

use std::path::Path;

use predicates::prelude::*;

use assert_cmd::prelude::*;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A committed git repository holding a `cfgd.yaml`, for `--from` to clone.
fn source_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: from-src\nspec:\n  profile: base\n",
    )
    .unwrap();
    let repo = git2::Repository::init(dir).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
}

/// The binary under a throwaway home, with every seam that resolves the default
/// config directory pointed into it.
fn run(home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    cfgd_bin()
        .unwrap()
        .args(args)
        .env("HOME", home)
        // Windows resolves `~` from USERPROFILE first.
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, home.join("cache"))
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .assert()
}

/// [`run`] on a machine whose state directory sits inside the default config
/// directory, the way macOS nests the two.
fn run_with_nested_state(home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    cfgd_bin()
        .unwrap()
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            home.join(".config").join("cfgd").join("state"),
        )
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, home.join("cache"))
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .assert()
}

/// Every path under `dir` with the bytes of each file, `None` for a directory.
fn listing(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut found = std::collections::BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path.clone());
                found.insert(path, None);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path, Some(bytes));
            }
        }
    }
    found
}

/// A plain directory holding a config is the user's own, in a repository or
/// not as they chose, so `init` reads it where it is and adds nothing to it.
#[test]
fn init_from_a_plain_directory_leaves_the_directory_as_it_was() {
    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: mine\nspec:\n  profile: base\n";
    let profile =
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n";
    let module = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec: {}\n";
    for extra in [
        &[][..],
        &["--dry-run"],
        &["--apply", "--dry-run"],
        &["--apply-profile", "base", "--dry-run"],
        &["--apply-module", "tool", "--dry-run"],
        &["--install-daemon", "--dry-run"],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (src, home) = (tmp.path().join("src"), tmp.path().join("home"));
        for dir in ["profiles", "modules/tool"] {
            std::fs::create_dir_all(src.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(src.join("cfgd.yaml"), config).unwrap();
        std::fs::write(src.join("profiles").join("base.yaml"), profile).unwrap();
        std::fs::write(src.join("modules/tool").join("module.yaml"), module).unwrap();
        let from = src.display().to_string();
        let state = tmp.path().join("state").display().to_string();
        let args = [&["init", "--from", &from, "--state-dir", &state][..], extra].concat();

        let before = listing(tmp.path());
        for attempt in ["first", "second"] {
            run(&home, &args).success();
            assert_eq!(listing(tmp.path()), before, "{attempt} run, {extra:?}");
        }
    }
}

/// `init --dry-run` prints what it would clone, create and apply, and leaves
/// the machine as it was: no config directory, repository, state store or
/// module cache, and no path of the copy the preview read.
#[test]
fn init_dry_run_leaves_the_machine_as_it_was() {
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: files/rc\n        target: ~/.rc\n";
    let module = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec:\n  files:\n    - source: files/toolrc\n      target: ~/.toolrc\n";
    let cloned = [&[][..], &["--branch", "main"], &["--install-daemon"]];
    let applied = [
        (&["--apply"][..], "~/.rc"),
        (&["--apply-profile", "base"], "~/.rc"),
        (&["--apply-module", "tool"], "~/.toolrc"),
    ];
    for (extra, applies) in cloned.map(|extra| (extra, "")).into_iter().chain(applied) {
        for named in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let (src, home) = (tmp.path().join("src"), tmp.path().join("home"));
            for dir in ["profiles", "files", "modules/tool/files"] {
                std::fs::create_dir_all(src.join(dir)).unwrap();
            }
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(src.join("profiles").join("base.yaml"), profile).unwrap();
            std::fs::write(src.join("files").join("rc"), "rc\n").unwrap();
            std::fs::write(src.join("modules/tool").join("module.yaml"), module).unwrap();
            std::fs::write(src.join("modules/tool/files").join("toolrc"), "t\n").unwrap();
            source_repo_on_main(&src, &[]);
            let repo = git2::Repository::open(&src).unwrap();
            let sig = git2::Signature::now("Test", "test@example.com").unwrap();
            let mut index = repo.index().unwrap();
            index
                .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
                .unwrap();
            index.write().unwrap();
            let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
            let head = repo.head().unwrap().peel_to_commit().unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "all", &tree, &[&head])
                .unwrap();

            let from = src.display().to_string();
            let state = tmp.path().join("state").display().to_string();
            let dest = home.join("dst").display().to_string();
            let path: &[&str] = if named { &[&dest] } else { &[] };
            let base = ["--state-dir", &state, "init", "--from", &from, "--dry-run"];
            let args = [&base[..], extra, path].concat();
            let shown = if named { "~/dst" } else { "~/.config/cfgd" };

            let before = listing(tmp.path());
            let out = run(&home, &args).success();
            assert_eq!(listing(tmp.path()), before, "{args:?}");
            let output = out.get_output();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(text.contains("Would clone "), "{args:?}: {text}");
            assert!(text.contains(&format!("into {shown}")), "{args:?}: {text}");
            assert!(text.contains(applies), "{args:?}: {text}");
            assert!(!text.contains("cfgd-init-preview"), "{args:?}: {text}");
            assert!(!text.contains("Cloned "), "{args:?}: {text}");
        }
    }
}

/// A scaffold's preview names every file it would create and makes none, in a
/// directory that is not there, an empty one, and one holding profiles the
/// previewed apply reads.
#[test]
fn init_dry_run_scaffolds_nothing() {
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: files/rc\n        target: ~/.rc\n";
    for (held, extra) in [
        (None, &[][..]),
        (Some(false), &[]),
        (Some(false), &["--theme", "dracula", "--name", "mine"]),
        (Some(true), &["--apply-profile", "base"]),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let dest = home.join("dst");
        if let Some(profiles) = held {
            std::fs::create_dir_all(&dest).unwrap();
            if profiles {
                std::fs::create_dir_all(dest.join("profiles")).unwrap();
                std::fs::create_dir_all(dest.join("files")).unwrap();
                std::fs::write(dest.join("profiles").join("base.yaml"), profile).unwrap();
                std::fs::write(dest.join("files").join("rc"), "rc\n").unwrap();
            }
        }
        let state = tmp.path().join("state").display().to_string();
        let dest = dest.display().to_string();
        let args = [
            &["--state-dir", &state, "init", &dest, "--dry-run"][..],
            extra,
        ]
        .concat();

        let before = listing(tmp.path());
        let out = run(&home, &args).success();
        assert_eq!(listing(tmp.path()), before, "{args:?}");
        let output = out.get_output();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for created in ["cfgd.yaml", ".gitignore", "README.md", "cfgd-release.yml"] {
            assert!(
                text.lines()
                    .any(|line| line.contains("Would create ") && line.contains(created)),
                "{args:?}: {created}: {text}"
            );
        }
        assert!(
            text.contains("Would initialize at ~/dst"),
            "{args:?}: {text}"
        );
        assert!(!text.contains("cfgd-init-preview"), "{args:?}: {text}");
        assert_eq!(
            text.contains("~/.rc"),
            held == Some(true),
            "{args:?}: {text}"
        );
    }
}

/// A preview refuses the destination the run itself would refuse, and leaves
/// it as it was.
#[test]
fn init_dry_run_refuses_a_destination_git_would_not_clone_into() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, home) = (tmp.path().join("src"), tmp.path().join("home"));
    source_repo(&src);
    let dest = home.join("dst");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
    let (from, dest) = (src.display().to_string(), dest.display().to_string());
    let before = listing(tmp.path());
    for extra in [&["--dry-run"][..], &[]] {
        let args = [&["init", "--from", &from, &dest][..], extra].concat();
        run(&home, &args)
            .code(1)
            .stderr(predicate::str::contains("Clone failed"));
        assert_eq!(
            listing(&home.join("dst")),
            before
                .iter()
                .filter(|(path, _)| path.starts_with(home.join("dst")) && **path != home.join("dst"))
                .map(|(path, bytes)| (path.clone(), bytes.clone()))
                .collect(),
            "{args:?}"
        );
    }
}

/// A preview of a clone that cannot be made fails as the run would, and names
/// the destination the run would have used.
#[test]
fn init_dry_run_fails_on_a_repository_or_branch_that_is_not_there() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, home) = (tmp.path().join("src"), tmp.path().join("home"));
    source_repo(&src);
    std::fs::create_dir_all(&home).unwrap();
    let dest = home.join("dst").display().to_string();
    let from = src.display().to_string();
    let missing = cfgd_core::to_file_url(src.join("nothing-here"));
    let before = listing(tmp.path());
    for args in [
        vec!["init", "--from", &missing, "--dry-run", &dest],
        vec![
            "init",
            "--from",
            &from,
            "--branch",
            "nope",
            "--dry-run",
            &dest,
        ],
    ] {
        run(&home, &args)
            .failure()
            .stderr(predicate::str::contains("cfgd-init-preview").not());
        assert_eq!(listing(tmp.path()), before, "{args:?}");
    }
}

/// Point the default config directory at `real` as a symbolic link, answering
/// whether the host made one.
///
/// Windows makes a directory symlink here just as Unix does, but only for a
/// user who holds the privilege; a stock workstation refuses outright. The
/// refusal is not this pin's subject, so a host that cannot hold a link leaves
/// the case unrun rather than failing on somebody else's wording — and the
/// wording is asserted on the way out, so a different failure is still a
/// failure.
fn link_default_dir_at(real: &Path, link: &Path) -> bool {
    match cfgd_core::create_symlink(real, link) {
        Ok(()) => true,
        Err(err) => {
            assert!(
                err.to_string().contains("Developer Mode"),
                "symlink creation failed for a reason that is not privilege: {err}"
            );
            false
        }
    }
}

/// The default config directory under a throwaway home, created empty.
fn default_config_dir(home: &Path) -> std::path::PathBuf {
    let dir = home.join(".config").join("cfgd");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn init_from_refuses_a_default_dir_that_already_holds_a_config() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    run(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains(
            "Refusing to write into the default config directory",
        ))
        .stderr(predicate::str::contains("it already holds a cfgd.yaml"));

    // The refusal is only worth anything if it left the directory alone.
    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
    assert!(!dest.join(".git").exists(), "nothing was cloned over it");
}

#[test]
fn init_from_refuses_a_non_empty_default_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::create_dir_all(dest.join(".git")).unwrap();
    std::fs::write(dest.join("notes.txt"), "somebody's").unwrap();

    run(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains("it is not empty"));

    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("notes.txt")).unwrap(),
        "somebody's"
    );
}

#[test]
fn init_from_refuses_a_symlinked_default_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let real = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(home.join(".config")).unwrap();
    if !link_default_dir_at(&real, &home.join(".config").join("cfgd")) {
        return;
    }

    run(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains("it is a symlink"));

    assert!(
        std::fs::read_dir(&real).unwrap().next().is_none(),
        "the directory the link points at was left alone"
    );
}

#[test]
fn apply_from_refuses_a_default_dir_that_already_holds_a_config() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // `--config` at the default file is what a plain `cfgd apply --from` sees,
    // and the found config used to be applied against the real machine.
    run(
        &home,
        &[
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
        ],
    )
    .code(1)
    .stderr(predicate::str::contains(
        "Refusing to write into the default config directory",
    ));
}

#[test]
fn init_from_still_clones_into_an_unoccupied_default_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);

    run(&home, &["init", "--from", &src.display().to_string()]).success();

    let cloned = std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap();
    assert!(cloned.contains("name: from-src"), "got: {cloned}");
}

#[test]
fn apply_from_materialises_into_the_directory_config_names() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // The destination `--config` names already holds a config file — the arm
    // that used to fall back to the default directory instead.
    let named = tmp.path().join("named");
    std::fs::create_dir_all(&named).unwrap();
    std::fs::write(
        named.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: named\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::create_dir_all(named.join("profiles")).unwrap();
    std::fs::write(
        named.join("profiles").join("base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  inherits: []\n  modules: []\n",
    )
    .unwrap();

    run(
        &home,
        &[
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
            "--config",
            &named.join("cfgd.yaml").display().to_string(),
            "--state-dir",
            &tmp.path().join("state").display().to_string(),
        ],
    )
    .success();

    // The default directory kept the config it already had.
    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
    assert!(!dest.join(".git").exists());
}

#[test]
fn plan_from_refuses_a_default_dir_that_already_holds_a_config() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // `plan` carries its own copy of the two lines `apply` has, and nothing
    // pinned it: the refusal is documented as covering all three verbs.
    run(&home, &["plan", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains(
            "Refusing to write into the default config directory",
        ));

    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
}

#[test]
fn apply_from_refuses_a_config_that_walks_back_into_the_default_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // `absolutize_path` leaves `..` a literal component, so this spelling names
    // the default directory under a string no comparison with it matches.
    let walked = home
        .join(".config")
        .join("cfgd")
        .join("..")
        .join("cfgd")
        .join("cfgd.yaml");
    run(
        &home,
        &[
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
            "--config",
            &walked.display().to_string(),
        ],
    )
    .code(1)
    .stderr(predicate::str::contains(
        "Refusing to write into the default config directory",
    ));

    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
    assert!(!dest.join(".git").exists(), "nothing was cloned over it");
}

#[test]
fn apply_from_refuses_a_config_walking_back_through_a_component_that_is_not_there() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // `x` does not exist, so this spelling stats nothing and the inode question
    // could only answer "different"; the lexical fold is what still reads it as
    // the default directory.
    let walked = dest.join("x").join("..").join("cfgd.yaml");
    let structured = run(
        &home,
        &[
            "-o",
            "json",
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
            "--config",
            &walked.display().to_string(),
        ],
    )
    .code(1)
    .get_output()
    .stdout
    .clone();
    let payload: serde_json::Value =
        serde_json::from_slice(&structured).expect("one error object on stdout");
    assert_eq!(payload["error"], "config_dir_occupied", "got: {payload}");

    // The refusal fires before anything creates a directory, so the component
    // the caller spelled is not left behind inside somebody's config directory.
    assert!(
        !dest.join("x").exists(),
        "the absent component was not created on the way to the refusal"
    );
    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
}

#[test]
fn apply_from_refuses_a_config_pointed_at_what_the_default_dir_links_to() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let real = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();
    std::fs::create_dir_all(home.join(".config")).unwrap();
    if !link_default_dir_at(&real, &home.join(".config").join("cfgd")) {
        return;
    }

    // The link's target is the same directory under a different name, and the
    // refusal is about the directory.
    run(
        &home,
        &[
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
            "--config",
            &real.join("cfgd.yaml").display().to_string(),
        ],
    )
    .code(1)
    .stderr(predicate::str::contains(
        "Refusing to write into the default config directory",
    ));

    assert!(!real.join(".git").exists(), "nothing was cloned over it");
}

#[test]
fn apply_from_names_what_the_default_dir_holds_when_the_config_is_a_link_to_it() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("notes.txt"), "somebody's").unwrap();

    // A second name for the default directory, matched by its inode rather
    // than by the lexical fold. The fold is a comparison value: it still spells
    // the link, so probing it reported on the caller's spelling instead of on
    // what the default directory holds.
    let link = tmp.path().join("link-to-default");
    if !link_default_dir_at(&dest, &link) {
        return;
    }

    run(
        &home,
        &[
            "apply",
            "--dry-run",
            "--yes",
            "--from",
            &src.display().to_string(),
            "--config",
            &link.join("cfgd.yaml").display().to_string(),
        ],
    )
    .code(1)
    .stderr(predicate::str::contains(
        "Refusing to write into the default config directory",
    ))
    .stderr(predicate::str::contains("it is not empty"));

    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("notes.txt")).unwrap(),
        "somebody's"
    );
    assert!(!dest.join(".git").exists(), "nothing was cloned over it");
}

#[test]
fn the_refusal_is_a_classified_error_with_its_two_ways_forward_as_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    // Human mode: the remediation is a `$` block, not prose inside the subject.
    let human = run(
        &home,
        &[
            "--color",
            "never",
            "init",
            "--from",
            &src.display().to_string(),
        ],
    )
    .code(1)
    .get_output()
    .stderr
    .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human.contains("$ cfgd init <dir> --from <source>")
            && human.contains("$ cfgd apply --from <source> --config <dir>/cfgd.yaml"),
        "both ways forward render as commands, got:\n{human}"
    );
    assert!(
        !human.contains("Name a destination (`cfgd init"),
        "the remediation is no longer inside the error subject:\n{human}"
    );

    // `-o json`: a user error, not an unclassified internal one.
    let structured = run(
        &home,
        &["-o", "json", "init", "--from", &src.display().to_string()],
    )
    .code(1)
    .get_output()
    .stdout
    .clone();
    let payload: serde_json::Value =
        serde_json::from_slice(&structured).expect("one error object on stdout");
    assert_eq!(payload["error"], "config_dir_occupied", "got: {payload}");
    assert_eq!(
        payload["finding"], "it already holds a cfgd.yaml",
        "got: {payload}"
    );
}

/// An install is the one thing `cfgd init` cannot take back, so a run whose
/// destination was always going to be refused refuses before it puts a package
/// manager to work.
///
/// Driven as a real process because the prerequisite check ends the run by
/// exiting rather than by returning: the ordering is only observable from
/// outside. The child sees no `git` on its `PATH`, and every registered
/// manager's seam names one shim, so an install this run decides to attempt is
/// a line in that shim's log instead of a package on the host.
#[test]
fn init_from_refuses_an_occupied_default_dir_before_provisioning_git() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::write(dest.join("cfgd.yaml"), "apiVersion: cfgd.io/v1alpha1\n").unwrap();

    let shim_dir = tmp.path().join("managers");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let shim = cfgd_core::test_helpers::write_tool_shim(
        &shim_dir,
        "manager",
        &[cfgd_core::test_helpers::ShimArm::always("", "", 0)],
    );
    let argv_log = shim_dir.join("argv.log");

    let mut cmd = cfgd_bin().unwrap();
    cmd.args(["init", "--from", &src.display().to_string()])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, home.join("cache"))
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        // git is the whole prerequisite `init` provisions, and an empty PATH is
        // what takes it off the machine for this child alone.
        .env("PATH", "");
    for seam in cfgd_core::test_helpers::MANAGER_SEAMS {
        cmd.env(seam, &shim);
    }

    cmd.assert().code(1).stderr(predicate::str::contains(
        "Refusing to write into the default config directory",
    ));

    assert!(
        !argv_log.exists(),
        "the refusal came first, so no manager was asked for anything: {}",
        // long-line-ok: a hatch is read off its own line, so it cannot wrap
        // absent-file-ok: the assertion above is that this file is absent, and the read only fills the failure message when it is not
        std::fs::read_to_string(&argv_log).unwrap_or_default()
    );
    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap(),
        "apiVersion: cfgd.io/v1alpha1\n"
    );
}

/// macOS keeps the state directory inside the default config directory, so a
/// run that ended before its clone leaves cfgd's own `state/` there. That
/// directory holds nobody's config: the next run clones beside it.
#[test]
fn init_from_clones_beside_the_state_cfgd_left_in_the_default_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::create_dir(dest.join("state")).unwrap();
    std::fs::write(dest.join("state").join("marker"), "kept").unwrap();

    run_with_nested_state(&home, &["init", "--from", &src.display().to_string()]).success();

    let cloned = std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap();
    assert!(cloned.contains("name: from-src"), "got: {cloned}");
    assert!(dest.join(".git").is_dir(), "the checkout is a repository");
    // eol-exact-ok: the test wrote this file itself
    assert_eq!(
        std::fs::read_to_string(dest.join("state").join("marker")).unwrap(),
        "kept"
    );
    let mut beside: Vec<_> = std::fs::read_dir(home.join(".config"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    beside.sort();
    assert_eq!(beside, ["cfgd"], "the clone leaves no directory behind");
}

/// Somebody's file beside cfgd's own `state/` still makes the directory theirs.
#[test]
fn init_from_refuses_a_default_dir_holding_more_than_cfgds_state() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::create_dir(dest.join("state")).unwrap();
    std::fs::write(dest.join("notes.txt"), "somebody's").unwrap();

    run_with_nested_state(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains("it is not empty"));
    assert!(!dest.join(".git").exists(), "nothing was cloned over it");
}

/// A repository carrying a `state` of its own cannot replace the one cfgd keeps.
#[test]
fn init_from_refuses_a_source_whose_files_would_replace_cfgds_state() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let repo = git2::Repository::open(&src).unwrap();
    std::fs::create_dir(src.join("state")).unwrap();
    std::fs::write(src.join("state").join("theirs"), "x").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("state/theirs")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "state", &tree, &[&parent])
        .unwrap();
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    std::fs::create_dir(dest.join("state")).unwrap();

    run_with_nested_state(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains(
            "the repository carries `state`, which cfgd keeps its own files in",
        ));
    let held: Vec<_> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(held, ["state"], "nothing of the source was left behind");
}

/// [`source_repo`] with its default branch renamed to `main`, and `others`
/// beside it, each with a config named after its branch.
fn source_repo_on_main(dir: &Path, others: &[&str]) {
    source_repo(dir);
    let repo = git2::Repository::open(dir).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    for name in ["main"].iter().chain(others) {
        let config = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: on-{name}\nspec:\n  profile: base\n"
        );
        let mut files = repo.treebuilder(Some(&head.tree().unwrap())).unwrap();
        let blob = repo.blob(config.as_bytes()).unwrap();
        files.insert("cfgd.yaml", blob, 0o100644).unwrap();
        let tree = repo.find_tree(files.write().unwrap()).unwrap();
        let commit = repo
            .commit(None, &sig, &sig, name, &tree, &[&head])
            .unwrap();
        repo.reference(&format!("refs/heads/{name}"), commit, true, "test")
            .unwrap();
    }
    repo.set_head("refs/heads/main").unwrap();
    for (branch, _) in repo
        .branches(Some(git2::BranchType::Local))
        .unwrap()
        .map(Result::unwrap)
    {
        let mut branch = branch;
        let name = branch.name().unwrap().unwrap().to_string();
        if name != "main" && !others.contains(&name.as_str()) {
            branch.delete().unwrap();
        }
    }
}

/// The branch HEAD is on in `dir`, and the config file checked out there.
fn checked_out(dir: &Path) -> (String, String) {
    let repo = git2::Repository::open(dir).unwrap();
    let head = repo.head().unwrap().shorthand().unwrap().to_string();
    let config = std::fs::read_to_string(dir.join("cfgd.yaml")).unwrap();
    (head, config)
}

/// Every verb that clones a `--from` source stays on the branch the remote
/// serves by default, whatever its name and whichever others it holds.
#[test]
fn a_from_clone_takes_the_remotes_default_branch() {
    for others in [&[][..], &["master"][..]] {
        for verb in ["init", "plan", "apply"] {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            source_repo_on_main(&src, others);
            let home = tmp.path().join("home");
            std::fs::create_dir(&home).unwrap();
            let dest = tmp.path().join("dest");
            let source = src.display().to_string();
            let document = dest.join("cfgd.yaml").display().to_string();
            let named = dest.display().to_string();
            let args = match verb {
                "init" => vec!["init", &named, "--from", &source],
                _ => vec!["--yes", "--config", &document, verb, "--from", &source],
            };
            // The source holds no profile, so `plan` and `apply` stop after the clone.
            let said = run(&home, &args).get_output().stderr.clone();
            let said = String::from_utf8_lossy(&said);
            assert!(dest.join(".git").exists(), "{verb} {others:?}: {said}");
            let (branch, config) = checked_out(&dest);
            assert_eq!(branch, "main", "{verb} {others:?}: {said}");
            assert!(config.contains("on-main"), "{verb} {others:?}: {config}");
        }
    }
}

/// A `--branch` the remote does not hold leaves the destination as it was, so
/// the next run clones the branch it names. The default directory is cloned
/// into both when it is empty and when it holds cfgd's own state.
#[test]
fn a_missing_branch_leaves_no_clone_behind() {
    for (held, named) in [(&[][..], false), (&["state"][..], false), (&[][..], true)] {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        source_repo_on_main(&src, &["dev"]);
        let home = tmp.path().join("home");
        let default = default_config_dir(&home);
        for own in held {
            std::fs::create_dir(default.join(own)).unwrap();
        }
        let elsewhere = tmp.path().join("dest").display().to_string();
        let source = src.display().to_string();
        let mut init = vec!["init", "--from", &source, "--branch"];
        if named {
            init.insert(1, &elsewhere);
        }
        let dest = if named {
            Path::new(&elsewhere)
        } else {
            &default
        };

        run_with_nested_state(&home, &[&init[..], &["nope"]].concat())
            .code(1)
            .stderr(predicate::str::contains(
                "Branch 'nope' not found in remote",
            ));
        let left: Vec<_> = std::fs::read_dir(dest)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, held, "named: {named}");

        run_with_nested_state(&home, &[&init[..], &["dev"]].concat()).success();
        let (branch, config) = checked_out(dest);
        assert_eq!(branch, "dev", "held: {held:?}, named: {named}");
        assert!(config.contains("on-dev"), "{config}");
    }
}

/// A repository with no commit has no branch to stay on, and the refusal says
/// how to name one.
#[test]
fn a_from_clone_of_a_repository_without_a_commit_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    git2::Repository::init(&src).unwrap();
    let home = tmp.path().join("home");
    let dest = default_config_dir(&home);
    run(&home, &["init", "--from", &src.display().to_string()])
        .code(1)
        .stderr(predicate::str::contains(
            "The remote's default branch holds no commit",
        ))
        .stderr(predicate::str::contains(
            "`cfgd init --from <url> --branch <name>`",
        ));
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
}
