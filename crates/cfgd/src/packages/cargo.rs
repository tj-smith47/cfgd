//! Cargo-based package manager (`cargo install`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

use cfgd_core::errors::{PackageError, Result};
use cfgd_core::providers::{BootstrapPlan, PackageContext, PackageManager};

#[cfg(windows)]
use super::shared::detect_windows_method;
use super::shared::{
    MediatedArms, bootstrap_via_shell_script, bootstrap_via_system_manager, command_failure_reason,
    home_relative_dir, pkg_run, planned_step_failed, resolve_tool_with_fallbacks, run_pkg_cmd,
    run_pkg_cmd_live, run_pkg_query, tool_cmd_at,
};

pub struct CargoManager;

/// cargo's own bootstrap arm: rustup's installer, fetched and run by a POSIX
/// shell. The ONE spelling, so the plan's method and the route that answers to
/// it cannot drift apart.
const RUSTUP_METHOD: &str = "rustup";

/// What a mediator installs to deliver cargo.
///
/// Every arm delivers RUSTUP rather than cargo: upstream ships no repository
/// package of the toolchain, and a distro copy would be a second installation
/// the rustup cfgd then manages cannot see. The POSIX route is rustup's own
/// installer, which is why the Unix arms are declined here.
const CARGO_MEDIATED: MediatedArms = MediatedArms {
    brew: None,
    arms: &[
        // no-driven-route-ok: rustup's own installer is upstream's route on
        // every POSIX host, and it is what then installs a toolchain.
        ("apt", &[]),
        ("dnf", &[]),
        ("yum", &[]),
        ("zypper", &[]),
        ("pacman", &[]),
        ("apk", &[]),
        ("pkg", &[]),
        ("winget", &["Rustlang.Rustup"]),
        ("chocolatey", &["rustup.install"]),
        ("scoop", &["rustup"]),
    ],
};

/// Cargo fallback locations when `cargo` is not on `$PATH`.
fn cargo_fallbacks() -> Vec<PathBuf> {
    cfgd_core::home_dir()
        .map(|h| vec![h.join(".cargo/bin/cargo")])
        .unwrap_or_default()
}

pub(super) fn find_cargo() -> Option<PathBuf> {
    resolve_tool_with_fallbacks("cargo", &cargo_fallbacks())
}

pub(super) fn cargo_available() -> bool {
    find_cargo().is_some()
}

pub(super) fn cargo_cmd() -> Command {
    tool_cmd_at("cargo", find_cargo())
}

/// Fallback locations for the rustup a mediated arm installs, for a run whose
/// command resolution was memoized before the install put it there.
///
/// `~/.cargo/bin` is where rustup's own installer lands it; a Windows mediator
/// lands it in its own shim tree instead, so those two directories are read off
/// the managers that own them rather than re-derived here. Both answer `None`
/// off Windows, where neither manager is a route.
fn rustup_fallbacks() -> Vec<PathBuf> {
    let exe = if cfg!(windows) {
        "rustup.exe"
    } else {
        "rustup"
    };
    [
        home_relative_dir("~/.cargo/bin"),
        super::scoop::scoop_shims_dir(),
        super::choco::choco_bin_dir(),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join(exe))
    .collect()
}

fn rustup_cmd() -> Command {
    tool_cmd_at(
        "rustup",
        resolve_tool_with_fallbacks("rustup", &rustup_fallbacks()),
    )
}

/// Install the default toolchain behind a rustup a mediated arm just placed.
///
/// Only chocolatey's `rustup.install` runs `rustup-init -y` for you; winget's
/// `Rustlang.Rustup` and scoop's `rustup` place the binary and leave the
/// toolchain unset, so `cargo.exe` does not exist yet. `rustup default stable`
/// is idempotent, so the arm that already has a toolchain pays a no-op rather
/// than a second download.
fn install_default_toolchain(cx: &PackageContext<'_>, planned: Option<&str>) -> Result<()> {
    let result = pkg_run(
        cx,
        rustup_cmd().args(["default", "stable"]),
        "Installing the stable Rust toolchain",
    )
    .map_err(|e| PackageError::BootstrapFailed {
        manager: "cargo".into(),
        message: format!("rustup default stable failed: {e}"),
    })?;
    if result.status.success() {
        return Ok(());
    }
    Err(match planned {
        // The mediator installed the rustup it packages; the toolchain step is
        // what then failed, so the refusal names rustup rather than sending the
        // reader to check a manager that worked.
        Some(method) => {
            planned_step_failed("cargo", method, "rustup", &command_failure_reason(&result))
        }
        None => PackageError::BootstrapFailed {
            manager: "cargo".into(),
            message: "rustup default stable failed".into(),
        },
    }
    .into())
}

// Single source for the rustup-installed bin dir, so `bootstrap_plan`'s
// declaration and `path_dirs`'s recording can never drift apart.
fn cargo_bin_dir() -> Option<PathBuf> {
    home_relative_dir("~/.cargo/bin")
}

impl PackageManager for CargoManager {
    fn name(&self) -> &str {
        "cargo"
    }

    fn upgrade_verb(&self) -> Option<&'static str> {
        // `cargo install <crate>` replaces an already-held package with the
        // requested version — install itself is the raise, as for `go`.
        Some("install")
    }

    fn tool_version(&self) -> Option<String> {
        super::shared::tool_version_from(cargo_cmd().arg("--version"))
    }

    fn own_raise(&self) -> Option<std::borrow::Cow<'static, str>> {
        // The binary on PATH is rustup's shim, so the toolchain behind it is
        // what a raise has to move; `cargo install cargo` would put a second
        // copy beside the one in use.
        Some("rustup update".into())
    }

    fn home_env_vars(&self) -> &'static [&'static str] {
        // `~/.cargo/bin/cargo` is rustup's shim: it resolves the toolchain
        // through these two and exits non-zero without them, so a process that
        // inherited neither reads no version at all.
        &["CARGO_HOME", "RUSTUP_HOME"]
    }

    fn is_available(&self) -> bool {
        cargo_available()
    }

    fn bootstrap_plan_given(&self, delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan> {
        // Windows has no `sh` for rustup's installer pipeline, so the route
        // there is a mediator that packages rustup itself. A host carrying none
        // of the three is offered nothing: a method is binding at execution.
        #[cfg(windows)]
        {
            detect_windows_method(&CARGO_MEDIATED, delivered)
                .map(|method| BootstrapPlan::new(method).creating(cargo_bin_dir()))
        }
        #[cfg(not(windows))]
        {
            let _ = delivered;
            Some(
                BootstrapPlan::new(RUSTUP_METHOD)
                    .requiring(["curl"])
                    .creating(cargo_bin_dir()),
            )
        }
    }

    // Reads `cargo_bin_dir()` directly rather than the recorded state row: the
    // rustup cascade always lands cargo in the same `~`-relative place, so
    // there is nothing a live probe would learn that the plan's own
    // declaration does not already know.
    fn path_dirs(&self, _cx: &PackageContext<'_>) -> Vec<String> {
        cargo_bin_dir()
            .into_iter()
            .map(cfgd_core::to_posix_string)
            .collect()
    }

    fn bootstrap(&self, cx: &PackageContext<'_>) -> Result<()> {
        // Which route runs is decided by the method the plan named rather than
        // by this host: a mediated arm delivers rustup alone, so the toolchain
        // is a second step behind it, while rustup's own installer does both.
        let planned = cx.planned_method();
        if planned.is_some_and(|method| method != RUSTUP_METHOD) || cfg!(windows) {
            bootstrap_via_system_manager(cx, &CARGO_MEDIATED, "cargo")?;
            // The arm just put rustup on the machine, and the step below
            // resolves it through the memoized `command_path`, which still
            // holds the miss the plan's own probe recorded.
            cfgd_core::invalidate_command_resolution();
            return install_default_toolchain(cx, planned);
        }
        bootstrap_via_shell_script(
            cx,
            "cargo",
            "Installing Rust via rustup",
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y",
        )
    }

    fn mediated_packages(&self, via: &str) -> Option<Vec<String>> {
        CARGO_MEDIATED.packages_for(via)
    }

    fn installed_packages(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> Result<HashSet<String>> {
        let output = run_pkg_cmd("cargo", cargo_cmd().args(["install", "--list"]), "list")?;
        Ok(parse_cargo_install_list_packages(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }

    fn install(
        &self,
        packages: &[String],
        cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> Result<()> {
        for pkg in packages {
            let label = format!("cargo install {}", pkg);
            run_pkg_cmd_live(
                cx,
                "cargo",
                cargo_cmd().args(["install", pkg]),
                &label,
                "install",
            )?;
        }
        Ok(())
    }

    fn uninstall(
        &self,
        packages: &[String],
        cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> Result<()> {
        for pkg in packages {
            let label = format!("cargo uninstall {}", pkg);
            run_pkg_cmd_live(
                cx,
                "cargo",
                cargo_cmd().args(["uninstall", pkg]),
                &label,
                "uninstall",
            )?;
        }
        Ok(())
    }

    fn available_version(&self, package: &str) -> Result<Option<String>> {
        // cargo search <pkg> --limit 1 → "package_name = \"version\""
        let output = run_pkg_query(
            "cargo",
            cargo_cmd().args(["search", package, "--limit", "1"]),
        )?;
        if !output.status.success() {
            return Ok(None);
        }
        Ok(parse_cargo_search_version(
            &String::from_utf8_lossy(&output.stdout),
            package,
        ))
    }

    fn installed_packages_with_versions(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> Result<Vec<cfgd_core::providers::PackageInfo>> {
        let output = run_pkg_cmd("cargo", cargo_cmd().args(["install", "--list"]), "list")?;
        Ok(parse_cargo_install_list(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

/// Parse `cargo install --list` stdout into a name-only `HashSet`.
/// Non-indented lines are `package_name v1.2.3:`; indented lines are binary
/// names (skipped). Empty lines are also skipped.
pub(super) fn parse_cargo_install_list_packages(stdout: &str) -> HashSet<String> {
    stdout
        .lines()
        .filter(|l| !l.starts_with(' ') && !l.is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .map(|s| s.to_string())
        .collect()
}

/// Parse `cargo search <pkg> --limit 1` stdout for the matching package.
/// Each line looks like `name = "1.2.3"    # description`. Returns the
/// quoted version only when the line's leading token matches `expected`
/// exactly — partial / prefix matches do not count, since `cargo search`
/// can return adjacent crates that share a prefix with the query.
pub(super) fn parse_cargo_search_version(stdout: &str, expected: &str) -> Option<String> {
    for line in stdout.lines() {
        let parts: Vec<&str> = line.splitn(3, '"').collect();
        if parts.len() >= 2 {
            let name = line.split_whitespace().next().unwrap_or("");
            if name == expected {
                return Some(parts[1].to_string());
            }
        }
    }
    None
}

/// Parse `cargo install --list` output into PackageInfo.
/// Format: non-indented lines are `package_name v1.2.3:`, indented lines are binaries.
pub(super) fn parse_cargo_install_list(stdout: &str) -> Vec<cfgd_core::providers::PackageInfo> {
    stdout
        .lines()
        .filter(|l| !l.starts_with(' ') && !l.is_empty())
        .filter_map(|line| {
            // Format: "package_name v1.2.3:"
            let mut parts = line.splitn(2, ' ');
            let name = parts.next()?.trim();
            let version_raw = parts.next().unwrap_or("").trim().trim_end_matches(':');
            let version = version_raw.strip_prefix('v').unwrap_or(version_raw);
            if name.is_empty() {
                return None;
            }
            Some(cfgd_core::providers::PackageInfo {
                name: name.to_string(),
                version: if version.is_empty() {
                    cfgd_core::providers::UNKNOWN_PACKAGE_VERSION.to_string()
                } else {
                    version.to_string()
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use cfgd_core::providers::PackageManager;
    use cfgd_core::providers::PackageManagerExt;

    use super::*;

    #[test]
    fn test_parse_cargo_install_list_basic() {
        let output = "bat v0.24.0:\n    bat\nripgrep v14.1.0:\n    rg\nfd-find v9.0.0:\n    fd\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 3);
        assert!(
            pkgs.iter()
                .any(|p| p.name == "bat" && p.version == "0.24.0")
        );
        assert!(
            pkgs.iter()
                .any(|p| p.name == "ripgrep" && p.version == "14.1.0")
        );
        assert!(
            pkgs.iter()
                .any(|p| p.name == "fd-find" && p.version == "9.0.0")
        );
    }

    #[test]
    fn test_parse_cargo_install_list_strips_v_prefix() {
        let output = "cargo-edit v0.12.2:\n    cargo-add\n    cargo-rm\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "cargo-edit");
        assert_eq!(pkgs[0].version, "0.12.2");
    }

    #[test]
    fn test_parse_cargo_install_list_empty() {
        let pkgs = parse_cargo_install_list("");
        assert!(pkgs.is_empty());
    }

    #[test]
    fn parse_cargo_install_list_no_version() {
        // A package line without version info
        let output = "some-tool:\n    some-tool\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "some-tool:");
        // This is the actual behavior: "some-tool:" is the first whitespace token
    }

    #[test]
    fn parse_cargo_install_list_skips_indented_lines() {
        // Indented lines are binary names, not packages
        let output = "    binary-name\n";
        let pkgs = parse_cargo_install_list(output);
        assert!(pkgs.is_empty());
    }

    #[test]
    fn cargo_manager_name_and_traits() {
        let mgr = CargoManager;
        assert_eq!(mgr.name(), "cargo");
    }

    #[test]
    fn parse_cargo_install_list_multiple_binaries() {
        let output = "cargo-edit v0.12.2:\n    cargo-add\n    cargo-rm\n    cargo-upgrade\n    cargo-set-version\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "cargo-edit");
        assert_eq!(pkgs[0].version, "0.12.2");
    }

    #[test]
    fn parse_cargo_install_list_consecutive_packages() {
        let output = "bat v0.24.0:\n    bat\nfd-find v9.0.0:\n    fd\ntokei v12.1.2:\n    tokei\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 3);
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"bat"));
        assert!(names.contains(&"fd-find"));
        assert!(names.contains(&"tokei"));
    }

    #[test]
    fn parse_cargo_install_list_real_world_output() {
        // Simulate a real cargo install --list output
        let output = "\
cargo-edit v0.12.2:
    cargo-add
    cargo-rm
    cargo-set-version
    cargo-upgrade
cargo-watch v8.5.2:
    cargo-watch
ripgrep v14.1.0:
    rg
tokei v12.1.2:
    tokei
";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 4);
        assert!(
            pkgs.iter()
                .any(|p| p.name == "cargo-edit" && p.version == "0.12.2")
        );
        assert!(
            pkgs.iter()
                .any(|p| p.name == "cargo-watch" && p.version == "8.5.2")
        );
        assert!(
            pkgs.iter()
                .any(|p| p.name == "ripgrep" && p.version == "14.1.0")
        );
        assert!(
            pkgs.iter()
                .any(|p| p.name == "tokei" && p.version == "12.1.2")
        );
    }

    #[test]
    fn parse_cargo_install_list_path_installed() {
        // Path-based installs show (path) instead of version
        let output = "my-tool v0.1.0 (/home/user/projects/my-tool):\n    my-tool\nripgrep v14.1.0:\n    rg\n";
        let pkgs = parse_cargo_install_list(output);
        assert_eq!(pkgs.len(), 2);
        // The first entry keeps the full "v0.1.0" after stripping 'v'
        let my_tool = pkgs.iter().find(|p| p.name == "my-tool").unwrap();
        assert_eq!(my_tool.version, "0.1.0 (/home/user/projects/my-tool)");
    }

    /// Every mediator arm's seam pointed at nothing, so a mediator this machine
    /// really carries cannot answer ahead of the one a delivery names.
    ///
    /// The cascade takes the FIRST arm the run can use, asking the delivery and
    /// then the host on each arm in turn, so an available winget answers a
    /// chocolatey delivery on a host that has both.
    fn no_host_mediator_answers() -> Vec<cfgd_core::test_helpers::EnvVarGuard> {
        super::super::shared::host_arms()
            .iter()
            .map(|(_, tool)| {
                cfgd_core::test_helpers::EnvVarGuard::set(
                    &super::super::shared::tool_seam_var(tool),
                    "/nonexistent/cfgd-no-mediator",
                )
            })
            .collect()
    }

    #[test]
    #[serial_test::serial]
    fn cargo_bootstrap_plan_names_rustup_curl_and_the_cargo_bin_dir() {
        // Both sides read `PATH`; without the guard a concurrent test's
        // `PATH` mutation can land between them and they disagree.
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        let home = tempfile::tempdir().unwrap();
        if cfg!(windows) {
            // Windows has no `sh` for rustup's installer, so the route there is
            // a mediator that packages rustup itself. Each arm is driven by a
            // delivery against silenced seams, so which of the three this
            // machine carries cannot decide what the plan declares.
            let _silenced = no_host_mediator_answers();
            for method in ["winget", "chocolatey", "scoop"] {
                let plan = cfgd_core::with_test_home(home.path(), || {
                    CargoManager.bootstrap_plan_given(&|m| m == method)
                })
                .unwrap_or_else(|| panic!("{method} packages the rustup that delivers cargo"));
                assert_eq!(plan.method, method);
                assert!(
                    plan.requires.is_empty(),
                    "the mediator fetches what it installs, so the arm names no tool: {:?}",
                    plan.requires
                );
                assert_eq!(
                    plan.creates_path_dirs,
                    [cfgd_core::to_posix_string(home.path().join(".cargo/bin"))],
                    "the toolchain behind the arm lands cargo where rustup always does"
                );
            }
            return;
        }
        let planned = cfgd_core::with_test_home(home.path(), || CargoManager.bootstrap_plan());
        // Off Windows the plan describes what the cascade needs whatever this
        // host carries, and whether the host can carry it out is
        // `feasible_bootstrap_plan`'s question, so the planner can name `curl`
        // as the cause when it cannot.
        let plan = planned.expect("every host with a shell plans rustup");
        // What `bootstrap` runs: rustup's install script, fetched with curl,
        // landing cargo (and everything `cargo install` builds) in ~/.cargo/bin.
        assert_eq!(plan.method, "rustup");
        assert_eq!(plan.requires, ["curl"]);
        assert_eq!(
            plan.creates_path_dirs,
            [cfgd_core::to_posix_string(home.path().join(".cargo/bin"))]
        );
    }

    #[test]
    #[serial_test::serial]
    fn cargo_path_dirs_matches_the_bootstrap_plans_declaration() {
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        let _silenced = no_host_mediator_answers();
        let home = tempfile::tempdir().unwrap();
        cfgd_core::with_test_home(home.path(), || {
            // The Windows arms are driven by a delivery against silenced seams,
            // for the same reason the sibling above drives them: a host carrying
            // no mediator plans nothing, and the declaration is what this
            // compares.
            let plan = if cfg!(windows) {
                CargoManager
                    .bootstrap_plan_given(&|m| m == "winget")
                    .expect("winget packages the rustup that delivers cargo")
            } else {
                CargoManager
                    .bootstrap_plan()
                    .expect("every host with a shell plans rustup")
            };
            let printer = cfgd_core::test_helpers::test_printer();
            let state = cfgd_core::test_helpers::test_state();
            let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
            let mgr: Box<dyn PackageManager> = Box::new(CargoManager);
            assert_eq!(mgr.path_dirs(&cx), plan.creates_path_dirs);
        });
    }

    #[test]
    fn cargo_manager_is_available_checks_cargo() {
        let mgr = CargoManager;
        let available = mgr.is_available();
        assert_eq!(available, cargo_available());
    }

    // --- parse_cargo_install_list_packages ---

    #[test]
    fn parse_cargo_install_list_packages_extracts_top_level_names() {
        let stdout = "bat v0.24.0:\n    bat\nripgrep v14.1.0:\n    rg\nfd-find v9.0.0:\n    fd\n";
        let pkgs = parse_cargo_install_list_packages(stdout);
        assert_eq!(pkgs.len(), 3);
        assert!(pkgs.contains("bat"));
        assert!(pkgs.contains("ripgrep"));
        assert!(pkgs.contains("fd-find"));
    }

    #[test]
    fn parse_cargo_install_list_packages_skips_indented_binary_names() {
        // Indented lines are binary names installed by the package — they
        // should never end up in the package set.
        let stdout = "ripgrep v14.1.0:\n    rg\n    rg-extra\n";
        let pkgs = parse_cargo_install_list_packages(stdout);
        assert_eq!(pkgs.len(), 1);
        assert!(pkgs.contains("ripgrep"));
        assert!(!pkgs.contains("rg"));
    }

    #[test]
    fn parse_cargo_install_list_packages_drops_empty_lines() {
        let stdout = "\nbat v0.24.0:\n    bat\n\nripgrep v14.1.0:\n    rg\n\n";
        let pkgs = parse_cargo_install_list_packages(stdout);
        assert_eq!(pkgs.len(), 2);
    }

    #[test]
    fn parse_cargo_install_list_packages_empty_input_yields_empty_set() {
        assert!(parse_cargo_install_list_packages("").is_empty());
    }

    // --- parse_cargo_search_version ---

    #[test]
    fn parse_cargo_search_version_extracts_quoted_version() {
        let stdout = "ripgrep = \"14.1.0\"    # ripgrep recursively searches\n";
        let v = parse_cargo_search_version(stdout, "ripgrep");
        assert_eq!(v.as_deref(), Some("14.1.0"));
    }

    #[test]
    fn parse_cargo_search_version_returns_none_when_name_does_not_match() {
        // cargo search returns adjacent crates; do not return their version.
        let stdout = "ripgrep-all = \"0.10.5\"    # different crate\n";
        let v = parse_cargo_search_version(stdout, "ripgrep");
        assert!(
            v.is_none(),
            "name match must be exact — prefix matches must not pass"
        );
    }

    #[test]
    fn parse_cargo_search_version_returns_none_on_empty_input() {
        assert!(parse_cargo_search_version("", "anything").is_none());
    }

    #[test]
    fn parse_cargo_search_version_returns_none_when_no_quote_pair() {
        // No '"' in the line — splitn(3,'"') returns a single element vec.
        let stdout = "ripgrep some text without quotes\n";
        let v = parse_cargo_search_version(stdout, "ripgrep");
        assert!(v.is_none());
    }

    #[test]
    fn parse_cargo_search_version_picks_first_exact_match() {
        // Multi-line stdout where the second line is the exact match.
        let stdout = "rg = \"0.0.1\"\nripgrep = \"14.1.0\"\n";
        let v = parse_cargo_search_version(stdout, "ripgrep");
        assert_eq!(v.as_deref(), Some("14.1.0"));
    }

    // ---------------------------------------------------------------------
    // PackageManager-impl tests via CFGD_CARGO_BIN ToolShim.
    // ---------------------------------------------------------------------

    #[cfg(unix)]
    mod cargo_shim {
        use super::*;
        use cfgd_core::providers::PackageManager;
        use cfgd_core::test_helpers::{ToolShim, test_package_context, test_printer, test_state};
        use serial_test::serial;

        static SHIM_ENV: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| crate::seams::tool_seam_var("cargo"));

        #[test]
        #[serial]
        fn cargo_install_runs_install_subcommand_per_package() {
            let s = ToolShim::install(&SHIM_ENV, 0, "", "");
            let p = test_printer();
            let st = test_state();
            let cx = test_package_context(&p, &st);
            CargoManager
                .install(&["ripgrep".into(), "fd-find".into()], &cx)
                .expect("Ok");
            assert_eq!(s.invocation_count(), 2);
            let argv = s.argv_log();
            assert!(argv.contains("install ripgrep"));
            assert!(argv.contains("install fd-find"));
        }

        #[test]
        #[serial]
        fn cargo_uninstall_runs_uninstall_subcommand_per_package() {
            let s = ToolShim::install(&SHIM_ENV, 0, "", "");
            let p = test_printer();
            let st = test_state();
            let cx = test_package_context(&p, &st);
            CargoManager
                .uninstall(&["ripgrep".into()], &cx)
                .expect("Ok");
            assert!(s.argv_log().contains("uninstall ripgrep"));
        }

        #[test]
        #[serial]
        fn refreshing_the_index_declares_none_and_spawns_nothing() {
            let s = ToolShim::install(&SHIM_ENV, 0, "", "");
            let p = test_printer();
            let st = test_state();
            let cx = test_package_context(&p, &st);
            assert!(
                !CargoManager.has_index(),
                "every install resolves against the remote, so there is no index to refresh"
            );
            CargoManager.refresh_index(&cx).expect("Ok");
            assert_eq!(
                s.invocation_count(),
                0,
                "a manager with no index must spawn nothing under a refresh"
            );
        }

        #[test]
        #[serial]
        fn cargo_installed_packages_parses_install_list_output() {
            let stdout = "ripgrep v14.1.0:\n    rg\nfd-find v9.0.0:\n    fd\n";
            let _s = ToolShim::install(&SHIM_ENV, 0, stdout, "");
            let p = test_printer();
            let st = test_state();
            let cx = test_package_context(&p, &st);
            let pkgs = CargoManager.installed_packages(&cx).expect("Ok");
            assert_eq!(pkgs.len(), 2);
            assert!(pkgs.contains("ripgrep"));
            assert!(pkgs.contains("fd-find"));
        }

        #[test]
        #[serial]
        fn cargo_available_version_extracts_from_search_first_line() {
            let _s = ToolShim::install(&SHIM_ENV, 0, "ripgrep = \"14.1.0\"\n", "");
            let v = CargoManager.available_version("ripgrep").expect("Ok");
            assert_eq!(v.as_deref(), Some("14.1.0"));
        }

        #[test]
        #[serial]
        fn cargo_available_version_passes_search_with_limit_flag() {
            let s = ToolShim::install(&SHIM_ENV, 0, "x = \"0.1\"\n", "");
            CargoManager.available_version("ripgrep").expect("Ok");
            assert!(
                s.argv_log().contains("search ripgrep --limit 1"),
                "argv: {}",
                s.argv_log()
            );
        }

        #[test]
        #[serial]
        fn cargo_available_version_returns_none_on_nonzero_exit() {
            let _s = ToolShim::install(&SHIM_ENV, 1, "", "registry unreachable");
            let v = CargoManager
                .available_version("anything")
                .expect("non-zero → Ok(None)");
            assert_eq!(v, None);
        }

        #[test]
        #[serial]
        fn cargo_installed_packages_with_versions_parses_install_list() {
            let stdout = "ripgrep v14.1.0:\n    rg\nfd-find v9.0.0:\n    fd\n";
            let _s = ToolShim::install(&SHIM_ENV, 0, stdout, "");
            let p = test_printer();
            let st = test_state();
            let cx = test_package_context(&p, &st);
            let pkgs = CargoManager
                .installed_packages_with_versions(&cx)
                .expect("Ok");
            let rg = pkgs
                .iter()
                .find(|p| p.name == "ripgrep")
                .expect("ripgrep present");
            assert_eq!(rg.version, "14.1.0");
            let fd = pkgs
                .iter()
                .find(|p| p.name == "fd-find")
                .expect("fd-find present");
            assert_eq!(fd.version, "9.0.0");
        }

        use cfgd_core::test_helpers::EnvVarGuard;

        /// Point the seam env-var at a file nothing can execute, so the spawn
        /// itself fails and exercises the `CommandFailed` map_err arm in
        /// `available_version` (which prices through `run_pkg_query`).
        ///
        /// The file has to exist: the resolution behind the factory declines a
        /// seam naming nothing, and this host's own cargo would answer instead.
        #[test]
        #[serial]
        fn cargo_available_version_spawn_failure_maps_to_command_failed() {
            let dir = tempfile::tempdir().expect("tempdir");
            let unspawnable = dir.path().join("cargo");
            std::fs::write(&unspawnable, "").expect("write the unspawnable file");
            let _g = EnvVarGuard::set(&SHIM_ENV, unspawnable.to_string_lossy().as_ref());
            let err = CargoManager.available_version("ripgrep").expect_err(
                "a file nothing can execute must surface as CommandFailed, not a panic",
            );
            assert!(
                matches!(err, cfgd_core::errors::CfgdError::Package(
                    cfgd_core::errors::PackageError::CommandFailed { ref manager, .. }) if manager == "cargo"),
                "spawn failure must be PackageError::CommandFailed{{manager:\"cargo\"}}, got: {err:?}"
            );
        }

        use cfgd_core::test_helpers::install_named_path_shim;

        #[test]
        #[serial]
        fn cargo_bootstrap_runs_sh_rustup_pipeline_ok() {
            let (_bin, _path) = install_named_path_shim("sh", 0, "", "");
            let p = test_printer();
            CargoManager
                .bootstrap(&cfgd_core::test_helpers::test_bootstrap_context(&p))
                .expect("bootstrap Ok via shim");
        }

        #[test]
        #[serial]
        fn cargo_bootstrap_propagates_nonzero_exit_as_bootstrap_failed() {
            let (_bin, _path) = install_named_path_shim("sh", 1, "", "rustup unreachable");
            let p = test_printer();
            let err = CargoManager
                .bootstrap(&cfgd_core::test_helpers::test_bootstrap_context(&p))
                .expect_err("non-zero sh must error");
            let msg = err.to_string();
            assert!(
                msg.contains("rustup") || msg.contains("bootstrap"),
                "error must surface bootstrap context: {msg}"
            );
        }
    }

    /// A cargo whose version cannot be read is most often a rustup shim whose
    /// home variables are missing, so the clause a reader gets names them
    /// beside the PATH.
    #[test]
    fn an_unreadable_cargo_floor_names_the_homes_its_shim_reads() {
        let held = cfgd_core::modules::HeldManager {
            aliases: Vec::new(),
            package: "cargo".into(),
            module: "rust".into(),
            floor: "1.85".into(),
            judgment: cfgd_core::modules::FloorJudgment::Unproven {
                cause: "it reports no version".into(),
            },
        };
        assert_eq!(
            held.clause(Some(&CargoManager)),
            "cannot judge cargo against the declared minVersion 1.85: it reports no version; \
             check that cargo is on this process's PATH and that CARGO_HOME and RUSTUP_HOME \
             are set for it"
        );
    }
}
