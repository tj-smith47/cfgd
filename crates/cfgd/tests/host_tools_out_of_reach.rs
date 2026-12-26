//! A `cfgd` a test spawns finds no package manager, installer or `sudo` this
//! host has, so a missing stand-in fails as "not found".

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const HEAD: &str = "apiVersion: cfgd.io/v1alpha1\nkind:";

/// Run `args` against a config whose profile holds `spec`.
fn run(spec: &str, args: &[&str]) -> std::process::Output {
    let config = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(config.path().join("profiles")).unwrap();
    std::fs::write(
        config.path().join("cfgd.yaml"),
        format!("{HEAD} Config\nmetadata:\n  name: t\nspec:\n  profile: p\n"),
    )
    .unwrap();
    std::fs::write(
        config.path().join("profiles/p.yaml"),
        format!("{HEAD} Profile\nmetadata:\n  name: p\nspec:\n{spec}"),
    )
    .unwrap();
    cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(config.path().join("cfgd.yaml"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn a_spawned_cfgd_finds_none_of_this_hosts_package_managers() {
    let out = run("  packages: {}\n", &["doctor", "-o", "json"]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    let managers = report["packageManagers"].as_array().unwrap();
    assert!(managers.len() > 10, "{managers:?}");
    let reachable: Vec<_> = managers.iter().filter(|m| m["available"] == true).collect();
    assert!(reachable.is_empty(), "{reachable:?}");
}

/// What a hook sees is the `PATH` of the `cfgd` that runs it.
#[cfg(unix)]
#[test]
fn a_spawned_cfgd_finds_no_installer_downloader_or_sudo_on_its_path() {
    let found = tempfile::tempdir().unwrap();
    let list = found.path().join("found");
    let out = run(
        &format!(
            "  scripts:\n    preApply:\n      - run: \"for t in sh git apt-get apt dnf brew cargo npm pip3 pipx sudo doas curl wget op; do command -v $t >> '{}'; done; true\"\n",
            list.display()
        ),
        &["apply", "--yes"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let found = std::fs::read_to_string(&list).unwrap();
    let names: Vec<_> = found
        .lines()
        .filter_map(|line| line.rsplit('/').next())
        .collect();
    assert_eq!(names, ["sh", "git"]);
}

/// With neither `op` nor a manager to install it from, the plan says so and an
/// apply installs nothing.
#[test]
fn a_secret_whose_stand_in_is_missing_is_reported_as_not_installed() {
    let secret = "  secrets:\n    - source: op://vault/item/field\n      envs: [TOKEN]\n";
    for args in [&["plan"][..], &["apply", "--yes"]] {
        let out = run(secret, args);
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            printed.contains("op is not installed"),
            "{args:?}: {printed}"
        );
        assert!(
            printed.contains("is available on this host"),
            "{args:?}: {printed}"
        );
        assert!(!printed.contains("Installing"), "{args:?}: {printed}");
    }
}
