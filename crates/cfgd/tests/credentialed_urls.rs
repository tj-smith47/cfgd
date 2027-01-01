//! A git URL may carry credentials in its authority. cfgd stores and clones
//! from the URL as it was declared, and prints none of it: no command's rows,
//! `-o json` payload, error or log line holds the userinfo.

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const USERINFO: &str = "deploy:ghp_s3cr3t";
/// The origin every fixture URL names; the test's git config rewrites it to a
/// directory, so a fetch succeeds with no server.
const HOST: &str = "git.example.test";

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let repos = root.path().join("repos");
        let home = root.path().join("home");
        std::fs::create_dir_all(&repos).expect("repos dir");
        std::fs::create_dir_all(&home).expect("home dir");
        common::make_bare_source_repo(&repos, "team", None);
        common::make_bare_source_repo(&repos, "newco", None);
        common::make_bare_module_repo(&repos, "tool", "v1.0.0");
        std::fs::write(
            home.join(".gitconfig"),
            format!(
                "[url \"{}/\"]\n\tinsteadOf = https://{USERINFO}@{HOST}/\n",
                cfgd_core::test_helpers::file_url(&repos)
            ),
        )
        .expect("git config");
        let config = root.path().join("config");
        std::fs::create_dir_all(config.join("profiles")).expect("config dir");
        std::fs::write(
            config.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
        )
        .expect("config");
        std::fs::write(
            config.join("profiles/base.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - fromgit\n",
        )
        .expect("profile");
        let module = config.join("modules/fromgit");
        std::fs::create_dir_all(&module).expect("module dir");
        std::fs::write(
            module.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: fromgit\nspec:\n  files:\n    - source: {}\n      target: ~/.config/fromgit\n",
                url("tool-upstream")
            ),
        )
        .expect("module");
        Self { root }
    }

    /// Run `args`, assert the outcome, and assert that nothing printed names
    /// the credential. Returns what was printed.
    fn run(&self, format: &str, args: &[&str], succeeds: bool) -> String {
        let (success, printed) = self.any(format, args);
        assert_eq!(success, succeeds, "{args:?}: {printed}");
        printed
    }

    /// [`Self::run`], whatever the outcome.
    fn any(&self, format: &str, args: &[&str]) -> (bool, String) {
        let out = cfgd_bin()
            .expect("cfgd binary")
            .env("HOME", self.root.path().join("home"))
            .env("USERPROFILE", self.root.path().join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                self.root.path().join("state"),
            )
            .arg("--config")
            .arg(self.root.path().join("config/cfgd.yaml"))
            .arg("--cache-dir")
            .arg(self.root.path().join("cache"))
            .args(["-vv", "--yes", "-o", format])
            .args(args)
            .output()
            .expect("run cfgd");
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !printed.contains("s3cr3t") && !printed.contains("deploy:"),
            "`cfgd {}` (-o {format}) printed the credential:\n{printed}",
            args.join(" ")
        );
        (out.status.success(), printed)
    }
}

fn url(repo: &str) -> String {
    format!("https://{USERINFO}@{HOST}/{repo}.git")
}

#[test]
fn no_command_prints_the_credentials_a_url_carries() {
    for format in ["table", "json"] {
        let machine = Machine::new();
        let ok = |args: &[&str]| machine.run(format, args, true);
        let refused = |args: &[&str]| machine.run(format, args, false);
        let team = url("team-source");
        let newco = url("newco-source");
        let tool = format!("{}@v1.0.0", url("tool-upstream"));
        // Nothing listens there, so the fetch itself fails.
        let dead = format!("https://{USERINFO}@127.0.0.1:1/x.git");
        let shown = format!("https://{HOST}/");

        // Sources.
        assert!(
            ok(&["source", "add", &team, "--name", "team"]).contains(&shown) || format == "table"
        );
        refused(&["source", "add", &team, "--name", "team"]);
        refused(&["source", "add", &dead, "--name", "dead"]);
        refused(&[
            "source",
            "add",
            &team,
            "--name",
            "other",
            "--source-profile",
            "nope",
        ]);
        assert!(ok(&["source", "list"]).contains(&shown));
        assert!(ok(&["source", "show", "team"]).contains(&shown));
        ok(&["source", "update"]);
        ok(&["sync"]);
        ok(&["plan"]);
        ok(&["plan", "--module", "fromgit"]);
        ok(&["apply", "--module", "fromgit"]);
        ok(&["status"]);
        ok(&["status", "--module", "fromgit"]);
        assert!(ok(&["module", "show", "fromgit"]).contains(&shown));
        ok(&["module", "show", "fromgit", "--resolved"]);
        ok(&["doctor"]);
        refused(&["source", "replace", "team", &dead]);
        assert!(ok(&["source", "replace", "team", &newco]).contains(&shown));

        // Registries and remote modules.
        assert!(ok(&["module", "registry", "add", &team, "--name", "reg"]).contains(&shown));
        ok(&["module", "registry", "add", &team, "--name", "reg"]);
        assert!(ok(&["module", "registry", "list"]).contains(&shown));
        ok(&["profile", "update", "base", "--module", &tool]);
        refused(&[
            "profile",
            "update",
            "base",
            "--module",
            &format!("{dead}@v1"),
        ]);
        assert!(ok(&["module", "show", "tool"]).contains(&shown) || format == "json");
        ok(&["module", "list"]);
        ok(&["module", "search", "tool"]);
        refused(&["module", "upgrade", "tool", "--ref", "v9.9.9"]);

        // The config document itself.
        assert!(ok(&["config", "show"]).contains(&shown));
        ok(&["config", "show", "--resolved"]);
        assert!(ok(&["config", "get", "sources"]).contains(&shown));
        ok(&["config", "set", "daemon.notify.webhookUrl", &dead]);
        ok(&["config", "unset", "daemon.notify.webhookUrl"]);
        ok(&["source", "remove", "team", "--keep-all"]);

        // A clone the run makes itself.
        let target = machine.root.path().join("cloned");
        let target = target.to_str().expect("utf-8 temp path");
        ok(&["init", target, "--from", &team]);
        ok(&["init", target, "--from", &team]);
        let other = machine.root.path().join("other");
        refused(&[
            "init",
            other.to_str().expect("utf-8 temp path"),
            "--from",
            &dead,
        ]);
    }
}

/// git refuses a URL holding a blank, and repeats it up to there or whole.
#[test]
fn no_command_prints_a_password_holding_a_blank_or_a_slash() {
    for format in ["table", "json"] {
        for password in ["my ghp_s3cr3t", "5/ghp_s3cr3t", "my /s3cr3t 9"] {
            let machine = Machine::new();
            let ok = |args: &[&str]| machine.run(format, args, true);
            let refused = |args: &[&str]| machine.run(format, args, false);
            let dead = format!("https://bot:{password}@127.0.0.1:1/x.git");
            let shown = "https://127.0.0.1:1/x.git";
            let config = machine.root.path().join("config/cfgd.yaml");
            let held = std::fs::read_to_string(&config).expect("config");

            assert!(refused(&["source", "add", &dead, "--name", "dead"]).contains(shown));
            let module = format!("{dead}@v1");
            refused(&["profile", "update", "base", "--module", &module]);
            let other = machine.root.path().join("other");
            let other = other.to_str().expect("utf-8 temp path");
            assert!(refused(&["init", other, "--from", &dead]).contains(shown));
            ok(&["config", "set", "daemon.notify.webhookUrl", &dead]);
            assert!(ok(&["config", "get", "daemon"]).contains(shown));
            assert!(ok(&["config", "get", "daemon.notify.webhookUrl"]).contains(shown));
            let quoted = format!("\"{dead}\"");
            let set = ["config", "set", "daemon.notify.webhookUrl", &quoted];
            assert!(ok(&set).contains(shown));

            let declared = format!(
                "{held}  sources:\n    - name: dead\n      origin:\n        type: Git\n        url: \"{dead}\"\n"
            );
            std::fs::write(&config, declared).expect("config");
            assert!(ok(&["source", "list"]).contains(shown));
            assert!(ok(&["config", "show"]).contains(shown));
            assert!(ok(&["config", "get", "sources"]).contains(shown));
            refused(&["source", "update"]);
            machine.any(format, &["plan"]);
            machine.any(format, &["status"]);
        }
    }
}

/// A system setting may hold a URL with credentials in its value or, as git's
/// `url.<base>.insteadOf` does, in its name.
#[test]
fn no_command_prints_the_credentials_a_system_setting_carries() {
    for format in ["table", "json"] {
        let machine = Machine::new();
        let config = machine.root.path().join("config");
        let append = |path: std::path::PathBuf, text: String| {
            let held = std::fs::read_to_string(&path).expect("fixture file");
            std::fs::write(&path, held + &text).expect("fixture file");
        };
        append(
            config.join("profiles/base.yaml"),
            format!(
                "  system:\n    git:\n      remote.origin.url: {}\n      http.proxy: http://{USERINFO}@proxy.example.test:3128\n      url.https://{USERINFO}@mirror.example.test/.insteadOf: https://mirror.example.test/\n      url.https://other:s3cr3t@mirror.example.test/.insteadOf: https://twin.example.test/\n      https.proxy: http://deploy:my s3cr3t@blank.example.test:3128\n",
                url("base")
            ),
        );
        append(
            config.join("modules/fromgit/module.yaml"),
            format!(
                "  system:\n    git:\n      remote.backup.url: {}\n",
                url("bymodule")
            ),
        );
        append(
            machine.root.path().join("home/.gitconfig"),
            "[http]\n\tproxy = http://deploy:old-s3cr3t@proxy.example.test:3128\n".into(),
        );
        let base = format!("https://{HOST}/base.git");
        let by_module = format!("https://{HOST}/bymodule.git");
        let key = "url.https://mirror.example.test/.insteadOf";
        let twin = "url.https://mirror.example.test/.insteadOf (2)";
        let proxy = "http://proxy.example.test:3128 (different credentials)";
        let blank = "http://blank.example.test:3128";

        // `status` comes again after the scan has recorded what it found.
        for args in [
            &["plan"][..],
            &["diff"],
            &["verify"],
            &["compliance"],
            &["status", "--scan"],
            &["status"],
        ] {
            let printed = machine.run(format, args, true);
            // A status row states the current value alone.
            let terse = args[0] == "status" && format == "table";
            let wanted = [key, twin, proxy, blank, base.as_str(), &by_module];
            for want in &wanted[..if terse { 3 } else { 6 }] {
                assert!(printed.contains(want), "{args:?} {want}: {printed}");
            }
        }
        for args in [
            &["profile", "show", "base"][..],
            &["profile", "show", "base", "--resolved"],
        ] {
            let printed = machine.run(format, args, true);
            for want in [
                base.as_str(),
                key,
                twin,
                "https://twin.example.test/",
                blank,
            ] {
                assert!(printed.contains(want), "{args:?} {want}: {printed}");
            }
        }
        machine.run(format, &["plan", "--module", "fromgit"], true);
        machine.run(format, &["diff", "--module", "fromgit"], true);
        let shown = machine.run(format, &["module", "show", "fromgit"], true);
        assert!(
            shown.contains(&by_module) || format == "table",
            "the payload carries the module's system block: {shown}"
        );

        let setting = format!("http.proxy=http://{USERINFO}@other.example.test");
        machine.run(
            format,
            &["profile", "update", "base", "--system", &setting],
            true,
        );
        machine.run(
            format,
            &[
                "profile",
                "update",
                "base",
                "--system",
                &format!("-url.https://{USERINFO}@gone.example.test/.insteadOf"),
            ],
            true,
        );
        let team = url("team-source");
        machine.run(format, &["source", "add", &team, "--name", "team"], true);
        let proxy = format!("http://{USERINFO}@override.example.test");
        let set = [
            "source",
            "override",
            "team",
            "set",
            "system.git.http",
            &proxy,
        ];
        let printed = machine.run(format, &set, true);
        assert!(
            printed.contains("http://override.example.test"),
            "{printed}"
        );
        let stored =
            std::fs::read_to_string(config.join("profiles/base.yaml")).expect("stored profile");
        assert!(
            stored.contains(&url("base")) && stored.contains("other.example.test"),
            "the stored setting stays whole: {stored}"
        );
    }
}

/// What cfgd stores is what it clones from, so the stored URL stays whole.
#[test]
fn the_stored_url_keeps_its_credentials() {
    let machine = Machine::new();
    let team = url("team-source");
    machine.run("table", &["source", "add", &team, "--name", "team"], true);
    for file in ["cfgd.yaml", "sources.lock"] {
        let text = std::fs::read_to_string(machine.root.path().join("config").join(file))
            .expect("stored file");
        assert!(text.contains(&team), "{file}: {text}");
    }
}

#[test]
fn enroll_prints_the_gateway_without_its_credentials_and_stores_it_whole() {
    let mut gateway = mockito::Server::new();
    let shown = gateway.url();
    let enroll = gateway
        .mock("POST", "/api/v1/enroll")
        .with_status(201)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"status":"enrolled","deviceId":"dev-1","apiKey":"key-1","username":"alice","team":null}"#,
        )
        .expect(2)
        .create();
    let url = shown.replacen("://", &format!("://{USERINFO}@"), 1);
    for format in ["table", "json"] {
        let machine = Machine::new();
        let printed = machine.run(
            format,
            &["enroll", "--server-url", &url, "--token", "boot"],
            true,
        );
        assert!(printed.contains(&shown), "{printed}");
        let stored = std::fs::read_to_string(
            machine
                .root
                .path()
                .join("state")
                .join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME),
        )
        .expect("stored credential");
        assert!(stored.contains(&url), "{stored}");
    }
    enroll.assert();
}
