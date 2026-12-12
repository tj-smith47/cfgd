//! `spec.hostProfiles` through the real binary: which runs bind the machine,
//! which leave the state store untouched, and which profile each run selects.
//!
//! `cfgd_bin()` fixes the hostname seam at `cfgd-test-host` and the machine ID
//! seam at `cfgd-test-machine-id`, so the entry below matches every spawn.

use std::path::PathBuf;
use std::process::Output;

use cfgd_core::state::{HostBindingLookup, STATE_DB_FILENAME, read_host_binding};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A config whose `spec.profile` is `base` and whose `hostProfiles` maps this
/// test host to `work`. Each profile deploys one file of its own, so the file
/// an apply writes names the profile it ran. `work_target` overrides where
/// `work` deploys (a `~` target for the homeless refusal).
struct Fixture {
    config_dir: tempfile::TempDir,
    state_dir: tempfile::TempDir,
    base_target: PathBuf,
    work_target: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_work_target(None)
    }

    fn with_work_target(work_target: Option<&str>) -> Self {
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let files = config_dir.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("hello.txt"), "hello").unwrap();
        let profiles = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();

        let base_target = config_dir.path().join("out").join("base.txt");
        let work_target_path = config_dir.path().join("out").join("work.txt");
        let work_spelling = work_target
            .map(str::to_string)
            .unwrap_or_else(|| cfgd_core::to_posix_string(&work_target_path));
        for (name, target) in [
            ("base", cfgd_core::to_posix_string(&base_target)),
            ("work", work_spelling),
        ] {
            std::fs::write(
                profiles.join(format!("{name}.yaml")),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\n\
                     spec:\n  files:\n    managed:\n      - source: files/hello.txt\n        \
                     target: {target}\n        strategy: Copy\n"
                ),
            )
            .unwrap();
        }
        std::fs::write(
            config_dir.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  \
             profile: base\n  hostProfiles:\n    cfgd-test-host: work\n",
        )
        .unwrap();
        Self {
            config_dir,
            state_dir,
            base_target,
            work_target: work_target_path,
        }
    }

    fn config(&self) -> PathBuf {
        self.config_dir.path().join("cfgd.yaml")
    }

    fn state_db(&self) -> PathBuf {
        self.state_dir.path().join(STATE_DB_FILENAME)
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = cfgd_bin().unwrap();
        cmd.arg("--config")
            .arg(self.config())
            .arg("--state-dir")
            .arg(self.state_dir.path())
            .args(args);
        cmd.output().unwrap()
    }

    fn binding(&self) -> HostBindingLookup {
        read_host_binding(&self.state_db(), &self.config())
    }
}

/// Whether a line of `all` reads `words` once its column padding is folded.
fn has_row(all: &str, words: &[&str]) -> bool {
    all.lines()
        .any(|l| l.split_whitespace().eq(words.iter().copied()))
}

fn text(out: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn bound_entry(lookup: &HostBindingLookup) -> Option<&str> {
    match lookup {
        HostBindingLookup::Bound(binding) => binding.name.as_deref(),
        _ => None,
    }
}

#[test]
fn an_apply_runs_the_matching_entry_and_binds_the_machine_to_it() {
    let fx = Fixture::new();
    let out = fx.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        fx.work_target.exists(),
        "the entry's profile ran: {}",
        text(&out)
    );
    assert!(
        !fx.base_target.exists(),
        "spec.profile did not run: {}",
        text(&out)
    );
    assert_eq!(
        bound_entry(&fx.binding()),
        Some("cfgd-test-host"),
        "the first writing run records the entry: {}",
        text(&out)
    );
}

#[test]
fn a_dry_run_selects_the_entry_and_binds_nothing() {
    let fx = Fixture::new();
    let out = fx.run(&["apply", "--dry-run"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        matches!(fx.binding(), HostBindingLookup::NoRow),
        "a preview records no binding: {}",
        text(&out)
    );
    assert!(!fx.work_target.exists(), "{}", text(&out));
}

#[test]
fn a_bound_machine_keeps_its_entry_when_the_hostname_changes() {
    let fx = Fixture::new();
    let out = fx.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    std::fs::remove_file(&fx.work_target).unwrap();

    let mut cmd = cfgd_bin().unwrap();
    let out = cmd
        .env(cfgd_core::CFGD_HOSTNAME_ENV, "renamed-host")
        .arg("--config")
        .arg(fx.config())
        .arg("--state-dir")
        .arg(fx.state_dir.path())
        .args(["apply", "--yes"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        fx.work_target.exists(),
        "the binding still selects work: {}",
        text(&out)
    );
    assert!(!fx.base_target.exists(), "{}", text(&out));
}

#[test]
fn the_profile_flag_outranks_the_entry_and_the_hostname_match_still_binds() {
    let fx = Fixture::new();
    let out = fx.run(&["--profile", "base", "apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        fx.base_target.exists(),
        "the flag's profile ran: {}",
        text(&out)
    );
    assert!(!fx.work_target.exists(), "{}", text(&out));
    assert_eq!(
        bound_entry(&fx.binding()),
        Some("cfgd-test-host"),
        "{}",
        text(&out)
    );
}

#[test]
fn a_module_scoped_apply_binds_nothing() {
    let fx = Fixture::new();
    let modules = fx.config_dir.path().join("modules").join("m");
    std::fs::create_dir_all(&modules).unwrap();
    std::fs::write(
        modules.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {}\n",
    )
    .unwrap();
    let out = fx.run(&["apply", "--yes", "--module", "m"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        matches!(fx.binding(), HostBindingLookup::NoRow),
        "an isolated module run records no binding: {}",
        text(&out)
    );
}

/// `plan` opens the store for the saved plan's serial whatever the config
/// declares, so each verb is held to what it does over the same config without
/// `hostProfiles`: reading the binding adds no `state.db`. The three verbs that
/// open no store at all are also held to creating none.
#[test]
fn reading_the_selection_creates_no_state_db() {
    for args in [
        &["plan"][..],
        &["config", "show", "--resolved"],
        &["profile", "list"],
        &["doctor"],
    ] {
        let without = Fixture::new();
        std::fs::write(
            without.config(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  \
             profile: base\n",
        )
        .unwrap();
        without.run(args);
        let fx = Fixture::new();
        let out = fx.run(args);
        assert_eq!(
            fx.state_db().exists(),
            without.state_db().exists(),
            "`cfgd {}` with hostProfiles differs from the same run without: {}",
            args.join(" "),
            text(&out)
        );
        if args[0] != "plan" {
            assert!(
                !fx.state_db().exists(),
                "`cfgd {}`: {}",
                args.join(" "),
                text(&out)
            );
        }
    }
}

/// Plain `config show` renders what the document declares, so a bound store
/// beside it changes none of its bytes and no selection row appears.
#[test]
fn plain_config_show_prints_the_declared_entries_and_no_selection() {
    let fx = Fixture::new();
    let before = fx.run(&["config", "show"]);
    let all = text(&before);
    assert!(has_row(&all, &["Profile", "base"]), "{all}");
    assert!(has_row(&all, &["Host", "Profiles"]), "{all}");
    assert!(has_row(&all, &["cfgd-test-host", "work"]), "{all}");
    assert!(!all.contains("Selected"), "{all}");
    let out = fx.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(fx.state_db().exists());
    // The migration advisory is answered by the apply, so only the document's
    // own lines are compared.
    let document = |out: &str| out[out.find("Configuration").unwrap_or(0)..].to_string();
    let after = fx.run(&["config", "show"]);
    assert_eq!(
        document(&text(&after)),
        document(&all),
        "a bound store changed plain `config show`"
    );
}

#[test]
fn config_show_resolved_states_the_unbound_selection_beside_the_documents_value() {
    let fx = Fixture::new();
    let out = fx.run(&["config", "show", "--resolved"]);
    let all = text(&out);
    assert!(has_row(&all, &["Profile", "base"]), "{all}");
    assert!(
        has_row(
            &all,
            &[
                "Selected",
                "Profile",
                "work",
                "(hostProfiles:",
                "cfgd-test-host,",
                "matched",
                "by",
                "hostname)"
            ]
        ),
        "{all}"
    );
}

#[test]
fn a_bound_selection_reads_as_bound() {
    let fx = Fixture::new();
    let out = fx.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = fx.run(&["config", "show", "--resolved"]);
    let all = text(&out);
    assert!(
        has_row(
            &all,
            &[
                "Selected",
                "Profile",
                "work",
                "(hostProfiles:",
                "cfgd-test-host)"
            ]
        ),
        "{all}"
    );
    assert!(!all.contains("matched by hostname"), "{all}");
}

#[test]
fn a_run_refused_for_no_home_leaves_no_state_db_and_no_binding() {
    let fx = Fixture::with_work_target(Some("~/work.txt"));
    let mut cmd = cfgd_bin().unwrap();
    let out = cmd
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .arg("--config")
        .arg(fx.config())
        .arg("--state-dir")
        .arg(fx.state_dir.path())
        .args(["apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "a `~` target with no home is refused: {}",
        text(&out)
    );
    assert!(
        !fx.state_db().exists(),
        "the refused run created {}: {}",
        fx.state_db().display(),
        text(&out)
    );
    assert!(matches!(fx.binding(), HostBindingLookup::NoRow));
}

#[test]
fn doctor_reports_an_entry_naming_a_missing_profile() {
    let fx = Fixture::new();
    std::fs::write(
        fx.config(),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  \
         profile: base\n  hostProfiles:\n    cfgd-test-host: work\n    other-host: ghost\n",
    )
    .unwrap();
    let out = fx.run(&["doctor"]);
    let all = text(&out);
    assert!(
        all.contains("hostProfiles.other-host") && all.contains("ghost"),
        "doctor names the entry and the profile it cannot find: {all}"
    );
}
