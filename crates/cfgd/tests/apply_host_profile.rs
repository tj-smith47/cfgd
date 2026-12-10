//! `cfgd apply --from <repo> --host-profile <entry>` binds this machine to a
//! `spec.hostProfiles` entry of the config it materialises. These run the real
//! binary: the binding is a `state.db` row, and only a writing run leaves one.

use std::path::{Path, PathBuf};

use predicates::prelude::*;

use assert_cmd::prelude::*;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const PROFILE: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: NAME\nspec: {}\n";

/// A committed git repository whose config declares two `spec.hostProfiles`
/// entries, neither matching the fixed hostname the binary sees under test.
fn source_repo(dir: &Path) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: from-src\nspec:\n  profile: base\n  hostProfiles:\n    laptop: work\n    desk: base\n",
    )
    .unwrap();
    for name in ["base", "work"] {
        std::fs::write(
            dir.join("profiles").join(format!("{name}.yaml")),
            PROFILE.replace("NAME", name),
        )
        .unwrap();
    }
    let repo = git2::Repository::init(dir).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let mut index = repo.index().unwrap();
    std::fs::create_dir_all(dir.join("modules").join("m")).unwrap();
    std::fs::write(
        dir.join("modules").join("m").join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {}\n",
    )
    .unwrap();
    for path in [
        "cfgd.yaml",
        "profiles/base.yaml",
        "profiles/work.yaml",
        "modules/m/module.yaml",
    ] {
        index.add_path(Path::new(path)).unwrap();
    }
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
}

struct Fixture {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    config: PathBuf,
    state: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    source_repo(&src);
    let config = tmp.path().join("dest").join("cfgd.yaml");
    let state = tmp.path().join("state");
    Fixture {
        src,
        config,
        state,
        _tmp: tmp,
    }
}

fn apply(f: &Fixture, extra: &[&str]) -> assert_cmd::assert::Assert {
    let mut args = vec![
        "apply".to_string(),
        "--yes".to_string(),
        "--from".to_string(),
        f.src.display().to_string(),
        "--config".to_string(),
        f.config.display().to_string(),
        "--state-dir".to_string(),
        f.state.display().to_string(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    cfgd_bin()
        .unwrap()
        .args(&args)
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .assert()
}

fn bound_entry(f: &Fixture) -> Option<String> {
    match cfgd_core::state::read_host_binding(&f.state.join("state.db"), &f.config) {
        cfgd_core::state::HostBindingLookup::Bound(b) => b.name,
        _ => None,
    }
}

#[test]
fn apply_from_with_host_profile_binds_the_named_entry() {
    let f = fixture();
    apply(&f, &["--host-profile", "laptop"])
        .success()
        .stderr(predicate::str::contains(
            "Profile  work (hostProfiles: laptop)",
        ));
    assert_eq!(bound_entry(&f).as_deref(), Some("laptop"));
}

#[test]
fn apply_from_with_host_profile_binds_the_named_entry_on_a_module_only_run() {
    let f = fixture();
    apply(&f, &["--host-profile", "laptop", "--module", "m"]).success();
    assert_eq!(
        bound_entry(&f).as_deref(),
        Some("laptop"),
        "the entry the reader named is bound whatever the run applies"
    );
}

#[test]
fn apply_from_with_host_profile_under_dry_run_binds_nothing() {
    let f = fixture();
    apply(&f, &["--host-profile", "laptop", "--dry-run"])
        .success()
        .stderr(predicate::str::contains(
            "Profile  work (hostProfiles: laptop)",
        ));
    assert_eq!(bound_entry(&f), None, "a preview records no binding");
}

#[test]
fn apply_from_with_an_unknown_host_profile_is_refused_and_writes_no_state() {
    let f = fixture();
    apply(&f, &["--host-profile", "server"])
        .code(6)
        .stderr(predicate::str::contains("server"))
        .stderr(predicate::str::contains("desk, laptop"));
    assert!(
        !f.state.join("state.db").exists(),
        "a refused run writes no state.db"
    );
}
