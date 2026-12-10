//! `cfgd host` through the real binary: what each verb renders and writes,
//! and which of them leave the state store uncreated.
//!
//! `cfgd_bin()` fixes the hostname seam at `cfgd-test-host` and the machine ID
//! seam at `cfgd-test-machine-id`, so the `cfgd-test-host` entry below matches
//! every spawn.

use std::path::PathBuf;
use std::process::Output;

use cfgd_core::state::{HostBindingLookup, STATE_DB_FILENAME, read_host_binding};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

struct Fixture {
    config_dir: tempfile::TempDir,
    state_dir: tempfile::TempDir,
}

const WITH_ENTRIES: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\n\
     spec:\n  profile: base\n  hostProfiles:\n    cfgd-test-host: work\n    other-box: home\n";
const WITHOUT_ENTRIES: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n";

impl Fixture {
    fn new(config: &str) -> Self {
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let profiles = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        for name in ["base", "work", "home"] {
            std::fs::write(
                profiles.join(format!("{name}.yaml")),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec: {{}}\n"
                ),
            )
            .unwrap();
        }
        std::fs::write(config_dir.path().join("cfgd.yaml"), config).unwrap();
        Self {
            config_dir,
            state_dir,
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

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut argv = vec!["-o", "json"];
        argv.extend_from_slice(args);
        let out = self.run(&argv);
        assert!(out.status.success(), "{}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out)))
    }

    fn binding(&self) -> HostBindingLookup {
        read_host_binding(&self.state_db(), &self.config())
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.config()).unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn has_row(all: &str, words: &[&str]) -> bool {
    all.lines()
        .any(|l| l.split_whitespace().eq(words.iter().copied()))
}

fn bound_entry(lookup: &HostBindingLookup) -> Option<Option<&str>> {
    match lookup {
        HostBindingLookup::Bound(binding) => Some(binding.name.as_deref()),
        _ => None,
    }
}

#[test]
fn host_list_and_show_read_the_entries_and_create_no_state_store() {
    let fx = Fixture::new(WITH_ENTRIES);
    let list = fx.json(&["host", "list"]);
    assert_eq!(
        list,
        serde_json::json!([
            {"name": "cfgd-test-host", "profile": "work", "bound": false, "boundAt": null},
            {"name": "other-box", "profile": "home", "bound": false, "boundAt": null},
        ])
    );
    let show = fx.json(&["host", "show"]);
    assert_eq!(
        show,
        serde_json::json!({"entry": "cfgd-test-host", "profile": "work"})
    );
    let resolved = fx.json(&["host", "show", "--resolved"]);
    assert_eq!(
        resolved,
        serde_json::json!({
            "entry": "cfgd-test-host",
            "profile": "work",
            "selectedProfile": "work",
            "profileReason": "hostProfiles:cfgd-test-host (unbound)",
            "hostname": "cfgd-test-host",
            "machineId": "unbound",
        })
    );
    let human = fx.run(&["host", "ls"]);
    let all = text(&human);
    assert!(
        has_row(&all, &["cfgd-test-host", "work"]),
        "{}",
        text(&human)
    );
    assert!(!fx.state_db().exists(), "a read verb created state.db");
}

#[test]
fn host_bind_records_the_entry_and_list_and_show_follow_it() {
    let fx = Fixture::new(WITH_ENTRIES);
    let out = fx.run(&["host", "bind", "OTHER-BOX"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(bound_entry(&fx.binding()), Some(Some("other-box")));

    let list = fx.json(&["host", "list"]);
    assert_eq!(list[1]["name"], "other-box");
    assert_eq!(list[1]["bound"], true);
    assert!(list[1]["boundAt"].is_string(), "{list}");
    assert_eq!(list[0]["bound"], false);

    let show = fx.json(&["host", "show", "--resolved"]);
    assert_eq!(show["entry"], "other-box");
    assert_eq!(show["profileReason"], "hostProfiles:other-box");
    assert_eq!(show["machineId"], "match");
}

#[test]
fn host_bind_refuses_an_unknown_entry_naming_the_ones_there_are() {
    let fx = Fixture::new(WITH_ENTRIES);
    let out = fx.run(&["-o", "json", "host", "bind", "nope"]);
    assert_eq!(out.status.code(), Some(6), "{}", text(&out));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"], "not_found", "{}", text(&out));
    assert_eq!(
        err["available"],
        serde_json::json!(["cfgd-test-host", "other-box"])
    );
    assert!(!fx.state_db().exists(), "a refused bind created state.db");
}

#[test]
fn host_unbind_records_the_explicit_unbound_row_and_show_falls_to_spec_profile() {
    let fx = Fixture::new(WITH_ENTRIES);
    assert!(fx.run(&["host", "bind", "cfgd-test-host"]).status.success());
    let out = fx.run(&["host", "unbind"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(bound_entry(&fx.binding()), Some(None));
    let show = fx.json(&["host", "show", "--resolved"]);
    assert_eq!(show["entry"], serde_json::Value::Null);
    assert_eq!(show["selectedProfile"], "base");
    assert_eq!(show["profileReason"], "spec.profile");
    assert_eq!(
        show["machineId"], "unbound",
        "an unbind leaves no entry bound"
    );
}

#[test]
fn host_delete_refuses_the_bound_entry_until_it_is_unbound() {
    let fx = Fixture::new(WITH_ENTRIES);
    assert!(fx.run(&["host", "bind", "other-box"]).status.success());
    let out = fx.run(&["host", "rm", "other-box"]);
    assert!(!out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("cfgd host unbind"), "{all}");
    assert!(
        fx.config_text().contains("other-box"),
        "nothing was removed"
    );

    assert!(fx.run(&["host", "unbind"]).status.success());
    let out = fx.run(&["host", "delete", "other-box"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        !fx.config_text().contains("other-box"),
        "{}",
        fx.config_text()
    );
}

#[test]
fn host_set_writes_the_entry_and_refuses_a_missing_profile_or_a_bad_name() {
    let fx = Fixture::new(WITHOUT_ENTRIES);
    let out = fx.run(&["host", "set", "laptop", "work"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        fx.config_text().contains("hostProfiles:\n    laptop: work"),
        "{}",
        fx.config_text()
    );

    let out = fx.run(&["-o", "json", "host", "set", "laptop", "missing"]);
    assert_eq!(out.status.code(), Some(6), "{}", text(&out));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"], "not_found");
    assert!(
        fx.config_text().contains("laptop: work"),
        "{}",
        fx.config_text()
    );

    let out = fx.run(&["-o", "json", "host", "set", "a.b", "work"]);
    assert!(!out.status.success(), "{}", text(&out));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"], "invalid_value", "{}", text(&out));
    assert!(!fx.config_text().contains("a.b"), "{}", fx.config_text());
}

#[test]
fn without_host_profiles_list_is_empty_show_says_so_and_unbind_refuses() {
    let fx = Fixture::new(WITHOUT_ENTRIES);
    assert_eq!(fx.json(&["host", "list"]), serde_json::json!([]));
    let show = fx.run(&["host", "show"]);
    assert!(show.status.success(), "{}", text(&show));
    assert!(
        text(&show).contains("No hostProfiles; the profile comes from spec.profile"),
        "{}",
        text(&show)
    );
    let resolved = fx.json(&["host", "show", "--resolved"]);
    assert_eq!(resolved["selectedProfile"], "base", "{resolved}");
    assert_eq!(resolved["profileReason"], "spec.profile", "{resolved}");
    assert_eq!(resolved["machineId"], "unbound", "{resolved}");
    let out = fx.run(&["-o", "json", "host", "unbind"]);
    assert!(!out.status.success(), "{}", text(&out));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["error"], "no_host_profiles", "{}", text(&out));
    assert!(!fx.state_db().exists(), "a refused unbind created state.db");
}

/// The `host` verbs that take an entry name, read off clap: each must reach
/// the stored entry through a differently-cased spelling, as `bind` and the
/// selection always have. A name-taking verb added later fails until it is
/// driven here too.
#[test]
fn every_name_taking_host_verb_reaches_the_stored_entry_through_any_letter_case() {
    use clap::CommandFactory;
    let cli = cfgd::cli::Cli::command();
    let host = cli.find_subcommand("host").expect("cfgd host");
    let mut taking: Vec<String> = host
        .get_subcommands()
        .filter(|c| c.get_arguments().any(|a| a.get_id() == "name"))
        .map(|c| c.get_name().to_string())
        .collect();
    taking.sort();
    assert_eq!(
        taking,
        ["bind", "delete", "set"],
        "drive each name-taking verb below"
    );

    let fx = Fixture::new(WITH_ENTRIES);
    let out = fx.run(&["host", "set", "OTHER-BOX", "base"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        fx.config_text().contains("other-box: base"),
        "{}",
        fx.config_text()
    );
    assert!(
        !fx.config_text().contains("OTHER-BOX"),
        "{}",
        fx.config_text()
    );

    let out = fx.run(&["host", "bind", "Other-Box"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(bound_entry(&fx.binding()), Some(Some("other-box")));

    let out = fx.run(&["host", "delete", "OTHER-box"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "the bound entry is refused: {}",
        text(&out)
    );
    assert!(fx.run(&["host", "unbind"]).status.success());
    let out = fx.run(&["host", "delete", "OTHER-box"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        !fx.config_text().to_lowercase().contains("other-box"),
        "{}",
        fx.config_text()
    );
}

#[test]
fn host_set_on_the_bound_entry_moves_the_next_selection() {
    let fx = Fixture::new(WITH_ENTRIES);
    assert!(fx.run(&["host", "bind", "cfgd-test-host"]).status.success());
    assert!(
        fx.run(&["host", "set", "cfgd-test-host", "home"])
            .status
            .success()
    );
    let show = fx.json(&["host", "show", "--resolved"]);
    assert_eq!(show["selectedProfile"], "home", "{show}");
    assert_eq!(
        show["profileReason"], "hostProfiles:cfgd-test-host",
        "{show}"
    );
}

/// A row made on another machine (copied with its state store) does not
/// apply here, so neither writer reports it as what this machine was bound to.
#[test]
fn host_bind_and_unbind_report_no_previous_entry_for_a_row_made_elsewhere() {
    let fx = Fixture::new(WITH_ENTRIES);
    for verb in [&["host", "bind", "other-box"][..], &["host", "unbind"][..]] {
        let store = cfgd_core::state::StateStore::open(&fx.state_db()).unwrap();
        store
            .set_host_binding(
                &fx.config(),
                Some("cfgd-test-host"),
                Some("another-machine"),
            )
            .unwrap();
        drop(store);
        let out = fx.json(verb);
        assert_eq!(out["previous"], serde_json::Value::Null, "{verb:?}: {out}");
    }
}

/// A selection note is said once per run, on every verb that reads the
/// machine's binding, however many readers in the run ask for the selection.
#[test]
fn every_host_reader_alerts_a_selection_note_once() {
    let fx = Fixture::new(WITH_ENTRIES);
    let out = fx.run(&["host", "bind", "other-box"]);
    assert!(out.status.success(), "{}", text(&out));
    std::fs::write(
        fx.config(),
        WITH_ENTRIES.replace("    other-box: home\n", ""),
    )
    .unwrap();
    let note = "bound to hostProfiles entry `other-box`, which the config no longer lists";
    for args in [
        &["host", "show", "--resolved"][..],
        &["--profile", "base", "host", "show", "--resolved"],
        &["host", "show"],
        &["host", "list"],
        &["profile", "switch", "work", "--yes"],
        &["host", "delete", "cfgd-test-host"],
    ] {
        let out = fx.run(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr.matches(note).count(),
            1,
            "`cfgd {}` says the note once:\n{}",
            args.join(" "),
            text(&out)
        );
    }
}
