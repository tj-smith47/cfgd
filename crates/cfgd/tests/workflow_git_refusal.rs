//! What `cfgd workflow generate` says when git will not read the repository, and
//! how it tells that apart from no repository at all.

// Git reads its own ownership override and the stand-in below is a shell script,
// so the run is staged for a Unix child process.
#![cfg(unix)]

mod cfgd_binary;
use cfgd_binary::{cfgd_bin, search_path};

fn config_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in [
        (
            "cfgd.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec: {}\n",
        ),
        (
            "modules/a/module.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: a\nspec: {}\n",
        ),
    ] {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    dir
}

/// Run `workflow generate` with `env` set, returning its exit code and output.
fn generate(dir: &std::path::Path, env: &[(&str, &str)], json: bool) -> (Option<i32>, String) {
    let mut cmd = cfgd_bin().unwrap();
    cmd.envs(env.iter().copied())
        .args(["workflow", "generate", "--force", "--config"])
        .arg(dir.join("cfgd.yaml"));
    if json {
        cmd.args(["-o", "json"]);
    }
    let out = cmd.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let shown = if json {
        stdout.into_owned()
    } else {
        format!("{stdout}{stderr}")
    };
    (out.status.code(), shown)
}

/// Another user's repository is refused with the command that allows it, and
/// the user sees that command.
#[test]
fn a_repository_of_another_user_is_refused_with_gits_remedy() {
    let dir = config_dir();
    git2::Repository::init(dir.path()).unwrap();
    let env = [
        ("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    let (code, human) = generate(dir.path(), &env, false);
    assert_eq!(code, Some(0), "{human}");
    let shown = human.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        shown.contains("fatal: detected dubious ownership in repository"),
        "{human}"
    );
    assert!(
        shown.contains("git config --global --add safe.directory"),
        "{human}"
    );
}

/// Git translates the message that says there is no repository, so git is asked
/// in the C locale whatever the user's is. With no repository, one question is
/// all git is asked about its files.
#[test]
fn no_repository_is_recognized_in_a_translated_locale() {
    use std::os::unix::fs::PermissionsExt;
    let dir = config_dir();
    let bin = tempfile::tempdir().unwrap();
    let git = bin.path().join("git");
    std::fs::write(
        &git,
        "#!/bin/sh\necho \"$*\" >> \"$0.log\"\nif [ \"$LC_ALL\" = C ]; then\n  echo 'fatal: not a git repository (or any of the parent directories): .git' >&2\nelse\n  echo 'fatal: Kein Git-Repository (oder irgendein Elternverzeichnis): .git' >&2\nfi\nexit 128\n",
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = search_path::holding(&[bin.path()]).into_string().unwrap();
    let env = [("PATH", path.as_str()), ("LC_ALL", "de_DE.UTF-8")];
    let (code, stdout) = generate(dir.path(), &env, true);
    assert_eq!(code, Some(0), "{stdout}");
    let written: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(written["modules"], serde_json::json!(["a"]));
    assert_eq!(written["untrackedLinks"], serde_json::json!([]), "{stdout}");
    let asked = std::fs::read_to_string(bin.path().join("git.log")).unwrap();
    let listings = asked.lines().filter(|args| args.contains("ls-files"));
    assert_eq!(listings.count(), 1, "{asked}");
}
