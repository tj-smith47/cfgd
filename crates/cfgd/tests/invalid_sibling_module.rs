//! A module whose file does not parse fails the commands that read it, and no
//! command that works on a different module.

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const VALID: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: plain\n  version: 1.2.3\nspec: {}\n";
/// The version is not semver, so the file does not parse.
const INVALID: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: squote\n  version: '0.10'\nspec: {}\n";

/// A lockfile holding the module `locked`.
const LOCK: &str = "modules:\n  - name: locked\n    url: https://example.com/locked.git\n    pinnedRef: v1.0.0\n    commit: 0123456789abcdef0123456789abcdef01234567\n    integrity: sha256:0\n";

/// A config whose active profile names the valid module by registry reference
/// and, when `active` says so, the invalid one.
fn config_dir(active: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in [
        (
            "cfgd.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: p\n"
                .to_string(),
        ),
        (
            "profiles/p/profile.yaml",
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: p\nspec:\n  modules: [{active}]\n"
            ),
        ),
        ("modules/plain/module.yaml", VALID.to_string()),
        ("modules/squote/module.yaml", INVALID.to_string()),
    ] {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    dir
}

/// Run `cfgd` over `dir`, returning its exit code, stdout and stderr.
fn run(dir: &std::path::Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = cfgd_bin()
        .unwrap()
        .current_dir(dir)
        .arg("--config")
        .arg(dir.join("cfgd.yaml"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_command_on_one_module_ignores_an_invalid_sibling() {
    let dir = config_dir("community/plain");
    for args in [
        &["module", "show", "plain"][..],
        &["module", "export", "plain", "--as", "devcontainer"],
        &["status", "--module", "plain"],
        &["diff", "--module", "plain"],
        &["verify", "--module", "plain"],
        &["plan", "--module", "plain"],
        &["plan"],
        &["apply", "--yes", "--module", "plain"],
    ] {
        let (code, stdout, stderr) = run(dir.path(), args);
        assert_eq!(
            code,
            Some(0),
            "{args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
    }
}

#[test]
fn a_command_that_reads_the_invalid_module_names_it_and_its_file() {
    let dir = config_dir("plain, squote");
    for args in [
        &["module", "list"][..],
        &["module", "show", "squote"],
        &["status", "--module", "squote"],
        &["plan"],
    ] {
        let (code, stdout, stderr) = run(dir.path(), args);
        assert_eq!(
            code,
            Some(4),
            "{args:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert!(
            stderr.contains("module 'squote' (") && stderr.contains("modules/squote/module.yaml"),
            "{args:?} names the module and its file: {stderr}"
        );
    }
}

#[test]
fn a_miss_lists_every_declared_module() {
    let dir = config_dir("plain");
    let (code, _, stderr) = run(dir.path(), &["module", "show", "nope"]);
    assert_eq!(code, Some(6), "{stderr}");
    assert!(
        stderr.contains("Available modules: plain, squote"),
        "{stderr}"
    );
}

#[test]
fn doctor_fails_the_invalid_modules_row_alone() {
    let rows = |active: &str| {
        let dir = config_dir(active);
        let (code, stdout, stderr) = run(dir.path(), &["doctor", "-o", "json"]);
        assert_eq!(code, Some(1), "{stdout}\n{stderr}");
        let report: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("doctor -o json: {e}\n{stdout}\n{stderr}"));
        report["modules"].clone()
    };
    let modules = rows("community/plain, squote");
    assert_eq!(modules[0]["name"], "community/plain", "{modules}");
    assert_eq!(modules[0]["valid"], true, "{modules}");
    assert_eq!(modules[1]["valid"], false, "{modules}");
    let error = modules[1]["error"].as_str().unwrap();
    assert!(error.contains("modules/squote/module.yaml"), "{error}");
    let modules = rows("community/plain, absent");
    assert_eq!(modules[1]["error"], "module not found", "{modules}");

    let dir = config_dir("community/plain");
    let (code, stdout, stderr) = run(dir.path(), &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
}

/// Without a cache location the body of a locked module cannot be found, and
/// the row says that of a module the lockfile does declare.
#[test]
fn doctor_reports_a_missing_cache_location_on_a_locked_modules_row() {
    let dir = config_dir("locked");
    std::fs::write(dir.path().join("modules.lock"), LOCK).unwrap();
    let out = cfgd_bin()
        .unwrap()
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CACHE_HOME")
        .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
        .args(["doctor", "-o", "json", "--config"])
        .arg(dir.path().join("cfgd.yaml"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    let report: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("doctor -o json: {e}\n{stdout}"));
    assert_eq!(report["cacheDir"]["accessible"], false, "{stdout}");
    assert_eq!(report["modules"][0]["name"], "locked", "{stdout}");
    assert_eq!(
        report["modules"][0]["error"], report["cacheDir"]["message"],
        "{stdout}"
    );
}

/// A fetched body that does not parse is named as the user named it: by the
/// subdirectory, or by the repository when there is none.
#[test]
fn adding_an_invalid_remote_module_names_it_as_the_url_does() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("dotfiles.git");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    std::fs::create_dir(origin.join("squote")).unwrap();
    let mut index = repo.index().unwrap();
    for file in ["module.yaml", "squote/module.yaml"] {
        std::fs::write(origin.join(file), INVALID).unwrap();
        index.add_path(std::path::Path::new(file)).unwrap();
    }
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let id = repo
        .commit(Some("HEAD"), &sig, &sig, "x", &tree, &[])
        .unwrap();
    repo.tag_lightweight("v1", repo.find_commit(id).unwrap().as_object(), false)
        .unwrap();
    let url = cfgd_core::to_file_url(&origin);

    let dir = config_dir("plain");
    for (url, name) in [
        (format!("{url}//squote@v1"), "module 'squote' ("),
        (format!("{url}@v1"), "module 'dotfiles' ("),
    ] {
        let out = cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .env(cfgd_core::CFGD_CACHE_DIR_ENV, tmp.path().join("cache"))
            .args(["profile", "update", "p", "--module", &url, "--yes"])
            .arg("--config")
            .arg(dir.path().join("cfgd.yaml"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(name), "{url}: {stderr}");
    }
}

/// The targets of a module whose file does not parse are unknown, so nothing
/// is read from a locked module of the same name and the user is told.
#[test]
fn removing_an_invalid_module_says_its_backups_were_not_checked() {
    let dir = config_dir("plain, squote");
    let lock = LOCK
        .replace("locked", "squote")
        .replace("v1.0.0", "0123456789abcdef0123456789abcdef01234567");
    std::fs::write(dir.path().join("modules.lock"), &lock).unwrap();
    let lockfile = cfgd_core::modules::load_lockfile(dir.path()).unwrap();
    let cache = dir.path().join("cache");
    let cached =
        cfgd_core::modules::locked_module_dir(&lockfile.modules[0], &cache.join("modules"))
            .unwrap();
    std::fs::create_dir_all(&cached).unwrap();
    let target = dir.path().join("deployed");
    let body = VALID.replace("plain", "squote").replace(
        "spec: {}",
        &format!(
            "spec:\n  files:\n    - source: f\n      target: '{}'",
            cfgd_core::to_posix_string(&target)
        ),
    );
    std::fs::write(cached.join("module.yaml"), body).unwrap();
    std::fs::write(&target, "deployed").unwrap();
    std::fs::write(dir.path().join("deployed.cfgd-backup"), "original").unwrap();
    let remove = [
        "--cache-dir",
        cache.to_str().unwrap(),
        "profile",
        "update",
        "p",
        "--module=-squote",
        "--yes",
    ];
    let (code, stdout, stderr) = run(dir.path(), &remove);
    let human = format!("{stdout}{stderr}");
    assert_eq!(code, Some(0), "{human}");
    assert!(human.contains("Removed module: squote"), "{human}");
    let row = human
        .lines()
        .find(|line| {
            line.contains("Module 'squote' cannot be read, so its file backups were not checked")
        })
        .unwrap_or_else(|| panic!("{human}"));
    assert!(row.contains("modules/squote/module.yaml"), "{row}");
    assert!(dir.path().join("deployed.cfgd-backup").exists(), "{human}");

    // With the invalid module gone the locked one answers, and its backup is
    // the one `--yes` restores once no file of the user's stands at the target.
    std::fs::remove_dir_all(dir.path().join("modules/squote")).unwrap();
    std::fs::write(dir.path().join("modules.lock"), &lock).unwrap();
    let profile = dir.path().join("profiles/p/profile.yaml");
    let declares = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: p\nspec:\n  modules: [squote]\n";
    std::fs::write(&profile, declares).unwrap();
    let (code, stdout, stderr) = run(dir.path(), &remove);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "deployed");
    assert!(dir.path().join("deployed.cfgd-backup").exists());

    std::fs::remove_file(&target).unwrap();
    std::fs::write(dir.path().join("modules.lock"), &lock).unwrap();
    std::fs::write(&profile, declares).unwrap();
    let (code, stdout, stderr) = run(dir.path(), &remove);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "original",
        "{stdout}{stderr}"
    );
    assert!(!dir.path().join("deployed.cfgd-backup").exists());
}

/// A `~/` target cannot be found without a home, and a lockfile that does not
/// parse names no module. Both stop the removal before it changes a file.
#[test]
fn a_removal_that_cannot_find_the_modules_files_changes_nothing() {
    let homeless = config_dir("plain");
    std::fs::write(
        homeless.path().join("modules/plain/module.yaml"),
        VALID.replace(
            "spec: {}",
            "spec:\n  files:\n    - source: f\n      target: ~/.plainrc",
        ),
    )
    .unwrap();
    std::fs::write(
        homeless.path().join("modules.lock"),
        LOCK.replace("locked", "plain"),
    )
    .unwrap();
    let unparsed = config_dir("plain");
    std::fs::write(unparsed.path().join("modules.lock"), "modules: [\n").unwrap();
    for (dir, home, cause) in [
        (&homeless, false, "~/.plainrc"),
        (&unparsed, true, "cannot parse lockfile"),
    ] {
        let files = ["modules.lock", "profiles/p/profile.yaml"];
        let read = || files.map(|f| std::fs::read_to_string(dir.path().join(f)).unwrap());
        let before = read();
        let mut cmd = cfgd_bin().unwrap();
        if !home {
            cmd.env_remove("HOME").env_remove("USERPROFILE");
        }
        let out = cmd
            .args([
                "profile",
                "update",
                "p",
                "--module=-plain",
                "--yes",
                "--config",
            ])
            .arg(dir.path().join("cfgd.yaml"))
            .output()
            .unwrap();
        let human = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_ne!(out.status.code(), Some(0), "{human}");
        assert!(human.contains(cause), "{human}");
        assert!(!human.contains("Module 'plain' cannot be read"), "{human}");
        assert_eq!(read(), before, "{human}");
    }
}

/// `module upgrade` takes a locked module, and says when the name is a local
/// one.
#[test]
fn upgrading_a_local_module_beside_an_invalid_one_is_refused_as_local() {
    let dir = config_dir("plain");
    let (code, stdout, stderr) = run(dir.path(), &["module", "upgrade", "plain", "--yes"]);
    assert_eq!(code, Some(1), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stderr.contains("Module 'plain' is a local module"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
fn init_applies_a_module_beside_an_invalid_one() {
    for apply_profile in [&[][..], &["--apply-profile", "p"]] {
        let dir = config_dir("plain");
        std::fs::remove_file(dir.path().join("cfgd.yaml")).unwrap();
        let target = dir.path().to_str().unwrap();
        let init = |module: &str| {
            let out = cfgd_bin()
                .unwrap()
                .args(["init", target, "--yes", "--apply-module", module])
                .args(apply_profile)
                .output()
                .unwrap();
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let (code, stderr) = init("nope");
        assert_eq!(code, Some(6), "{apply_profile:?}: {stderr}");
        assert!(
            stderr.contains("Available modules: plain, squote"),
            "{apply_profile:?}: {stderr}"
        );
        // The refused run wrote the config it scaffolds, and `init` leaves an
        // initialized directory alone.
        std::fs::remove_file(dir.path().join("cfgd.yaml")).unwrap();
        let (code, stderr) = init("plain");
        assert_eq!(code, Some(0), "{apply_profile:?}: {stderr}");
    }
}

/// With no home, `doctor` states what `apply` would refuse for. The module that
/// writes under the home is found although its sibling does not parse.
#[test]
fn a_homeless_doctor_reads_past_an_invalid_module() {
    let dir = config_dir("squote, plain");
    std::fs::write(
        dir.path().join("modules/plain/module.yaml"),
        format!(
            "{}spec:\n  env:\n    - name: GREETING\n      value: hi\n",
            VALID.trim_end_matches("spec: {}\n")
        ),
    )
    .unwrap();
    let out = cfgd_bin()
        .unwrap()
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .args(["doctor", "-o", "json", "--config"])
        .arg(dir.path().join("cfgd.yaml"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("doctor -o json: {e}\n{stdout}"));
    assert!(
        report["home"]["refusal"].is_string(),
        "the env var's home use is reported: {stdout}"
    );
}

/// A profile spells an installed registry module `<registry>/<name>`, and the
/// lockfile holds it as `<name>`.
#[test]
fn removing_a_registry_reference_removes_its_lock_entry() {
    let dir = config_dir("plain, community/locked");
    let lock = dir.path().join("modules.lock");
    std::fs::write(&lock, LOCK).unwrap();
    let (code, stdout, stderr) = run(
        dir.path(),
        &[
            "profile",
            "update",
            "p",
            "--module=-community/locked",
            "--yes",
        ],
    );
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let lock = std::fs::read_to_string(&lock).unwrap();
    assert!(!lock.contains("locked"), "{lock}");
}

/// The lock entry belongs to every profile that lists the module, by its own
/// name or through a registry.
#[test]
fn a_lock_entry_stays_while_any_profile_lists_the_module() {
    let profile = |name: &str, modules: &str| {
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec:\n  modules: [{modules}]\n"
        )
    };
    for (mine, other) in [
        ("community/locked", "locked"),
        ("locked", "community/locked"),
    ] {
        let dir = config_dir(mine);
        let lock = dir.path().join("modules.lock");
        std::fs::write(&lock, LOCK).unwrap();
        let q = dir.path().join("profiles/q.yaml");
        std::fs::write(&q, profile("q", other)).unwrap();
        let remove = |name: &str, module: &str| {
            let module = format!("--module=-{module}");
            let (code, stdout, stderr) =
                run(dir.path(), &["profile", "update", name, &module, "--yes"]);
            assert_eq!(code, Some(0), "{stdout}{stderr}");
            format!("{stdout}{stderr}")
        };

        let human = remove("p", mine);
        assert!(human.contains("still listed by q"), "{human}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), LOCK);
        let p = std::fs::read_to_string(dir.path().join("profiles/p/profile.yaml")).unwrap();
        assert!(!p.contains("locked"), "{p}");

        // One profile holding both spellings still lists it after losing one.
        std::fs::write(&q, profile("q", &format!("{other}, {mine}"))).unwrap();
        let human = remove("q", mine);
        assert!(human.contains("still listed by q"), "{human}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), LOCK);

        // A profile that does not parse may list it.
        let broken = dir.path().join("profiles/broken.yaml");
        std::fs::write(&broken, "spec: [\n").unwrap();
        let human = remove("q", other);
        assert!(
            human.contains("broken cannot be read and may list it"),
            "{human}"
        );
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), LOCK);

        std::fs::remove_file(&broken).unwrap();
        std::fs::write(&q, profile("q", other)).unwrap();
        remove("q", other);
        let left = std::fs::read_to_string(&lock).unwrap();
        assert!(!left.contains("locked"), "{left}");
    }
}
