//! A module whose file does not parse fails the commands that read it, and no
//! command that works on a different module.

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const VALID: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: plain\n  version: 1.2.3\nspec: {}\n";
/// The version is not semver, so the file does not parse.
const INVALID: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: squote\n  version: '0.10'\nspec: {}\n";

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
    let dir = config_dir("community/plain, squote, absent");
    let (_, stdout, stderr) = run(dir.path(), &["doctor", "-o", "json"]);
    let report: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("doctor -o json: {e}\n{stdout}\n{stderr}"));
    let row = |name: &str| {
        report["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("no row for {name}: {stdout}"))
            .clone()
    };
    assert_eq!(row("community/plain")["valid"], true, "{stdout}");
    assert_eq!(row("squote")["valid"], false);
    let error = row("squote")["error"].as_str().unwrap().to_string();
    assert!(error.contains("modules/squote/module.yaml"), "{error}");
    assert_eq!(row("absent")["error"], "module not found");
}

/// `module upgrade` takes a locked module, and says when the name is a local
/// one.
#[test]
fn upgrading_a_local_module_beside_an_invalid_one_is_refused_as_local() {
    let dir = config_dir("plain");
    let (_, stdout, stderr) = run(dir.path(), &["module", "upgrade", "plain", "--yes"]);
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
