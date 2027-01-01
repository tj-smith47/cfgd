use cfgd_core::providers::PackageManager;
use cfgd_core::providers::PackageManagerExt;

use super::*;

#[test]
fn simple_manager_display_cmd_shows_packages() {
    let mgr = apt_manager();
    let label = mgr.display_cmd(
        &["sudo", "apt-get", "install", "-y"],
        &["curl".to_string(), "wget".to_string()],
    );
    // display_cmd concatenates the strip_sudo_for_exec-effective cmd + packages
    assert!(label.contains("apt-get"));
    assert!(label.contains("install"));
    assert!(label.contains("curl"));
    assert!(label.contains("wget"));
}

#[test]
fn simple_manager_display_cmd_empty_packages() {
    let mgr = apt_manager();
    let label = mgr.display_cmd(&["sudo", "apt-get", "update"], &[]);
    assert!(label.contains("apt-get"));
    assert!(label.contains("update"));
}

#[test]
fn apt_manager_has_correct_fields() {
    let mgr = apt_manager();
    assert_eq!(mgr.name(), "apt");
    assert!(mgr.bootstrap_plan().is_none());
    // list_cmd should use dpkg-query
    assert_eq!(mgr.list_cmd[0], "dpkg-query");
    // install_cmd should include sudo and -y
    assert!(mgr.install_cmd.contains(&"sudo"));
    assert!(mgr.install_cmd.contains(&"-y"));
    // uninstall_cmd should include sudo and -y
    assert!(mgr.uninstall_cmd.contains(&"sudo"));
    assert!(mgr.uninstall_cmd.contains(&"-y"));
    // should have update_cmd
    assert!(mgr.update_cmd.is_some());
    // should not ignore update exit
    assert!(!mgr.update_exits_100);
    // should have list_with_versions
    assert!(mgr.list_with_versions.is_some());
    // should have aliases
    assert!(mgr.aliases_fn.is_some());
}

#[test]
fn dnf_manager_has_correct_fields() {
    let mgr = dnf_manager();
    assert_eq!(mgr.name(), "dnf");
    assert!(mgr.bootstrap_plan().is_none());
    assert!(mgr.install_cmd.contains(&"sudo"));
    assert!(mgr.install_cmd.contains(&"-y"));
    // dnf ignores update exit (check-update returns 100 for available updates)
    assert!(mgr.update_exits_100);
    assert!(mgr.list_with_versions.is_some());
    assert!(mgr.aliases_fn.is_some());
}

#[test]
fn yum_manager_has_correct_fields() {
    let mgr = yum_manager();
    assert_eq!(mgr.name(), "yum");
    assert!(mgr.bootstrap_plan().is_none());
    assert!(mgr.install_cmd.contains(&"sudo"));
    // yum also ignores update exit
    assert!(mgr.update_exits_100);
    // yum has a custom is_available_fn
    assert!(mgr.is_available_fn.is_some());
}

#[test]
fn apk_manager_has_correct_fields() {
    let mgr = apk_manager();
    assert_eq!(mgr.name(), "apk");
    // An Alpine container runs as root, where strip_sudo_for_exec drops the
    // declared sudo; a non-root Alpine host needs it declared.
    assert!(mgr.install_cmd.starts_with(&["sudo"]));
    assert!(!mgr.update_exits_100);
    // apk has no list_with_versions override
    assert!(mgr.list_with_versions.is_none());
    // apk has no aliases
    assert!(mgr.aliases_fn.is_none());
}

#[test]
fn pacman_manager_has_correct_fields() {
    let mgr = pacman_manager();
    assert_eq!(mgr.name(), "pacman");
    assert!(mgr.install_cmd.contains(&"sudo"));
    assert!(mgr.install_cmd.contains(&"--noconfirm"));
    assert!(!mgr.update_exits_100);
    assert!(mgr.aliases_fn.is_none());
}

#[test]
fn zypper_manager_has_correct_fields() {
    let mgr = zypper_manager();
    assert_eq!(mgr.name(), "zypper");
    assert!(mgr.install_cmd.contains(&"sudo"));
    assert!(mgr.install_cmd.contains(&"-y"));
    assert!(!mgr.update_exits_100);
}

#[test]
fn pkg_manager_has_correct_fields() {
    let mgr = pkg_manager();
    assert_eq!(mgr.name(), "pkg");
    assert!(mgr.install_cmd.starts_with(&["sudo"]));
    assert!(mgr.install_cmd.contains(&"-y"));
    assert!(!mgr.update_exits_100);
}

#[test]
fn pkg_package_identity_strips_version_suffix() {
    let mgr = pkg_manager();
    // `pkg info -q` lists `name-version`; a user declaring the versioned form
    // must converge against the bare installed identity, not re-plan forever.
    assert_eq!(mgr.package_identity("brotli-1.2.0,1"), "brotli");
    assert_eq!(mgr.package_identity("wget-1.21.4_2"), "wget");
    // A bare name is unchanged, and an embedded version-like token that is not a
    // trailing `-<digit>` suffix (py311-pip, python39) must NOT be mangled.
    assert_eq!(mgr.package_identity("curl"), "curl");
    assert_eq!(mgr.package_identity("python39"), "python39");
    assert_eq!(mgr.package_identity("py311-pip"), "py311-pip");
}

#[test]
fn non_pkg_manager_identity_is_unchanged() {
    // The version-suffix normalization is pkg-only; apt names pass through as-is.
    assert_eq!(
        apt_manager().package_identity("libfoo-1.2.0"),
        "libfoo-1.2.0"
    );
}

#[test]
fn simple_manager_none_plans_a_bootstrap() {
    for (family, build) in SIMPLE_FAMILIES {
        assert!(
            build().bootstrap_plan().is_none(),
            "{family} ships with its distribution, so it plans no bootstrap"
        );
    }
}

#[test]
fn all_simple_managers_have_list_cmd() {
    let managers: Vec<SimpleManager> = SIMPLE_FAMILIES.iter().map(|(_, build)| build()).collect();
    for mgr in &managers {
        assert!(
            !mgr.list_cmd.is_empty(),
            "{} should have list_cmd",
            mgr.name()
        );
        assert!(
            !mgr.install_cmd.is_empty(),
            "{} should have install_cmd",
            mgr.name()
        );
        assert!(
            !mgr.uninstall_cmd.is_empty(),
            "{} should have uninstall_cmd",
            mgr.name()
        );
    }
}

#[test]
fn all_simple_managers_have_update_cmd() {
    let managers: Vec<SimpleManager> = SIMPLE_FAMILIES.iter().map(|(_, build)| build()).collect();
    for mgr in &managers {
        assert!(
            mgr.update_cmd.is_some(),
            "{} should have update_cmd",
            mgr.name()
        );
    }
}

#[test]
fn simple_managers_without_aliases_return_empty() {
    let managers = [
        apk_manager(),
        pacman_manager(),
        zypper_manager(),
        pkg_manager(),
    ];
    for mgr in &managers {
        let aliases = mgr.package_aliases("fd").unwrap();
        assert!(aliases.is_empty(), "{} should have no aliases", mgr.name());
    }
}

#[test]
fn apt_manager_install_cmd_is_apt_get() {
    let mgr = apt_manager();
    assert_eq!(mgr.install_cmd[0], "sudo");
    assert_eq!(mgr.install_cmd[1], "apt-get");
    assert_eq!(mgr.install_cmd[2], "install");
    assert_eq!(mgr.install_cmd[3], "-y");
}

#[test]
fn dnf_manager_list_cmd_uses_quiet() {
    let mgr = dnf_manager();
    assert!(mgr.list_cmd.contains(&"--quiet"));
}

#[test]
fn dnf_manager_list_cmd_uses_installed_flag_not_positional() {
    // dnf5 (Fedora 41+) reinterprets a positional `installed` as a package
    // spec, so `dnf list installed` matches nothing and exits 1 even on a
    // populated system. The `--installed` flag is accepted by both dnf4 and
    // dnf5, so it is the only cross-version-safe form.
    let mgr = dnf_manager();
    assert!(
        mgr.list_cmd.contains(&"--installed"),
        "dnf list must use the --installed flag (dnf4+dnf5 safe): {:?}",
        mgr.list_cmd
    );
    assert!(
        !mgr.list_cmd.contains(&"installed"),
        "dnf list must not pass a positional `installed` (dnf5 reads it as a package spec): {:?}",
        mgr.list_cmd
    );
}

#[test]
fn apk_manager_install_cmd_is_add() {
    let mgr = apk_manager();
    assert_eq!(mgr.install_cmd, &["sudo", "apk", "add"]);
}

#[test]
fn pacman_manager_install_uses_noconfirm() {
    let mgr = pacman_manager();
    assert!(mgr.install_cmd.contains(&"--noconfirm"));
    assert!(mgr.uninstall_cmd.contains(&"--noconfirm"));
}

#[test]
fn zypper_manager_list_cmd_searches_installed() {
    let mgr = zypper_manager();
    assert!(mgr.list_cmd.contains(&"--installed-only"));
    assert!(mgr.list_cmd.contains(&"--type"));
    assert!(mgr.list_cmd.contains(&"package"));
}

#[test]
fn pkg_manager_install_uses_dash_y() {
    let mgr = pkg_manager();
    assert_eq!(mgr.install_cmd, &["sudo", "pkg", "install", "-y"]);
    assert_eq!(mgr.uninstall_cmd, &["sudo", "pkg", "remove", "-y"]);
}

/// Every family's `raise_verb` must be a token of the very command it claims
/// to name — a verb the family's own `upgrade_cmd`/`install_cmd` no longer
/// carries would render junk the moment a surface displays it.
#[test]
fn every_simple_family_names_its_raise_verb_from_its_own_command() {
    for mgr in SIMPLE_FAMILIES.iter().map(|(_, build)| build()) {
        let cmd = mgr.upgrade_cmd.unwrap_or(mgr.install_cmd);
        let verb = mgr
            .upgrade_verb()
            .expect("every SimpleManager family raises a held package");
        assert!(
            cmd.contains(&verb),
            "{}: raise_verb {verb:?} is not a token of its own command {cmd:?}",
            mgr.name()
        );
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn yum_manager_yields_to_dnf_wherever_both_resolve() {
    // yum's custom is_available_fn is `!dnf && yum`. Asserted against a probe
    // PATH rather than the host's: on a host carrying neither binary — every
    // CI runner cfgd builds on — a test that reads the host proves only that
    // false is false, and the yields-to-dnf rule it exists for never runs.
    let _dnf_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::DNF_BIN_ENV);
    let _yum_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::YUM_BIN_ENV);
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let yum = yum_manager();

    {
        let _probe = cfgd_core::test_helpers::ProbePath::containing(&["yum"]);
        assert!(yum.is_available(), "yum alone on PATH is yum's host");
    }
    {
        let _probe = cfgd_core::test_helpers::ProbePath::containing(&["yum", "dnf"]);
        assert!(
            !yum.is_available(),
            "dnf supersedes yum — a host with both is dnf's"
        );
    }
    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    assert!(!yum.is_available(), "no yum binary, no yum manager");
}

/// A family with no custom availability check answers from the program its
/// install runs, found through its seam or on `PATH`: present with that
/// program alone, absent with nothing. apt's own name is no program cfgd runs,
/// so a host holding only an `apt` is no apt host.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn every_family_without_a_custom_check_answers_from_its_install_program() {
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    let mut checked = 0;
    let mut renamed = 0;
    for (name, build) in SIMPLE_FAMILIES {
        let mgr = build();
        if mgr.is_available_fn.is_some() {
            continue;
        }
        checked += 1;
        let program = mgr.install_program();
        let _seam = cfgd_core::test_helpers::EnvVarGuard::unset(
            &super::super::shared::tool_seam_var(program),
        );
        {
            let _probe = cfgd_core::test_helpers::ProbePath::containing(&[program]);
            assert!(
                mgr.is_available(),
                "{name} with {program} on PATH is available"
            );
        }
        {
            let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
            assert!(!mgr.is_available(), "{name} with nothing on PATH is absent");
        }
        if mgr.mgr_name != program {
            renamed += 1;
            let _probe = cfgd_core::test_helpers::ProbePath::containing(&[mgr.mgr_name]);
            assert!(
                !mgr.is_available(),
                "{name} runs {program}, so a PATH holding only `{name}` is no {name} host"
            );
        }
    }
    // Every family but yum, whose check yields to dnf; apt alone runs a program
    // named apart from itself.
    assert!(
        checked >= 6 && renamed >= 1,
        "walked {checked} families and {renamed} renamed programs"
    );
}

/// A family's `tool_version` reads the banner of the program its install runs,
/// through that program's seam. Each banner is the real first line of that
/// program's `--version`: apt-get from ubuntu:24.04, dnf5 from fedora:44, yum
/// from centos:7, apk from alpine:3, pacman (its whole banner) from archlinux,
/// zypper from opensuse/tumbleweed, pkg from FreeBSD 14.5.
#[test]
#[serial_test::serial]
fn every_family_reads_its_tool_version_from_its_install_program() {
    const PACMAN: &str = " .--.                  Pacman v7.1.0 - libalpm v16.0.1
/ _.-' .-.  .-.  .-.   Copyright (C) 2006-2025 Pacman Development Team
\\  '-. '-'  '-'  '-'   Copyright (C) 2002-2006 Judd Vinet
 '--'
                       This program may be freely redistributed under
                       the terms of the GNU General Public License.";
    let banner = |name: &str| -> (&str, &str) {
        match name {
            "apt" => ("apt 2.8.3 (amd64)", "2.8.3"),
            "dnf" => ("dnf5 version 5.4.3.0", "5.4.3.0"),
            "yum" => ("3.4.3", "3.4.3"),
            "apk" => ("apk-tools 3.0.8-r0, compiled for x86_64.", "3.0.8-r0"),
            "pacman" => (PACMAN, "7.1.0"),
            "zypper" => ("zypper 1.14.101", "1.14.101"),
            "pkg" => ("2.7.5", "2.7.5"),
            other => panic!("{other} has no row in the banner table"),
        }
    };
    let mut walked = 0;
    for (name, build) in SIMPLE_FAMILIES {
        let mgr = build();
        let (stdout, version) = banner(name);
        let seam = super::super::shared::tool_seam_var(mgr.install_program());
        let shim = cfgd_core::test_helpers::ToolShim::install(&seam, 0, stdout, "");
        assert_eq!(
            mgr.tool_version().as_deref(),
            Some(version),
            "{name}'s version is its install program's banner"
        );
        assert!(
            shim.argv_log().contains("--version"),
            "{name} asked the program at {seam} for its version"
        );
        walked += 1;
    }
    assert!(walked >= 7, "walked {walked} families");
}

#[test]
fn simple_manager_bootstrap_is_noop() {
    let apt = apt_manager();
    let printer = cfgd_core::test_helpers::test_printer();
    apt.bootstrap(&cfgd_core::test_helpers::test_bootstrap_context(&printer))
        .unwrap();
}

#[test]
fn only_dnf_and_yum_accept_exit_100() {
    let managers = [
        ("apt", apt_manager()),
        ("dnf", dnf_manager()),
        ("yum", yum_manager()),
        ("apk", apk_manager()),
        ("pacman", pacman_manager()),
        ("zypper", zypper_manager()),
        ("pkg", pkg_manager()),
    ];
    for (name, mgr) in &managers {
        let expected = *name == "dnf" || *name == "yum";
        assert_eq!(
            mgr.update_exits_100, expected,
            "{} update_exits_100 mismatch",
            name
        );
    }
}

#[test]
fn simple_manager_parse_list_fns_are_set() {
    // Verify each manager uses the correct parse function
    let apt = apt_manager();
    let apt_result = (apt.parse_list)("curl\nwget\n");
    assert!(apt_result.contains("curl"));

    let dnf = dnf_manager();
    let dnf_result = (dnf.parse_list)("bash.x86_64 5.2 @base\n");
    assert!(dnf_result.contains("bash"));

    let yum = yum_manager();
    let yum_result = (yum.parse_list)("Loaded plugins\nvim.x86_64 8.2 @base\n");
    assert!(yum_result.contains("vim"));

    let apk = apk_manager();
    let apk_result = (apk.parse_list)("curl-7.88.1-r1\n");
    assert!(apk_result.contains("curl"));

    let pacman = pacman_manager();
    let pacman_result = (pacman.parse_list)("vim\ngit\n");
    assert!(pacman_result.contains("vim"));

    let zypper = zypper_manager();
    let zypper_result = (zypper.parse_list)("i | vim | 9.0\n");
    assert!(zypper_result.contains("vim"));

    let pkg = pkg_manager();
    let pkg_result = (pkg.parse_list)("curl-7.88.1\n");
    assert!(pkg_result.contains("curl"));
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn simple_manager_query_version_fns_name_their_own_manager_when_the_tool_is_missing() {
    // With nothing on PATH every query_version fn hits the same spawn failure,
    // so the manager each one NAMES in the error is what distinguishes them —
    // that is the dispatch this test exists to pin. Run against the host's own
    // PATH the outcome is whatever the host installed, which is why the
    // original discarded the result and asserted nothing.
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _seams: Vec<_> = [
        crate::seams::APT_CACHE_BIN_ENV,
        crate::seams::DNF_BIN_ENV,
        crate::seams::YUM_BIN_ENV,
        crate::seams::APK_BIN_ENV,
        crate::seams::PACMAN_BIN_ENV,
        crate::seams::ZYPPER_BIN_ENV,
        crate::seams::PKG_BIN_ENV,
    ]
    .iter()
    .map(|v| cfgd_core::test_helpers::EnvVarGuard::unset(v))
    .collect();
    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");

    let managers: Vec<SimpleManager> = SIMPLE_FAMILIES.iter().map(|(_, build)| build()).collect();
    for mgr in &managers {
        let err = mgr
            .available_version("nonexistent-package-12345")
            .expect_err("no binary resolves, so the query cannot succeed");
        assert!(
            err.to_string().contains(mgr.name()),
            "{}'s error must name {}, got: {err}",
            mgr.name(),
            mgr.name()
        );
    }
}

#[test]
#[serial_test::serial]
fn simple_manager_display_cmd_concatenates_correctly() {
    // A sibling holding a stand-in on the dnf seam drops the prefix for every
    // reader in the process, whatever the uid; with it unset the uid decides.
    let _dnf_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::DNF_BIN_ENV);
    let mgr = dnf_manager();
    let label = mgr.display_cmd(
        &["sudo", "dnf", "install", "-y"],
        &["vim".to_string(), "git".to_string()],
    );
    // Exercises strip_sudo_for_exec within display_cmd: root drops the `sudo`
    // prefix, everyone else keeps it. Both arms assert — under the one-armed
    // shape the non-root case (which is every CI runner) checked nothing about
    // the very prefix the test is named for.
    if cfgd_core::is_root() {
        assert!(!label.starts_with("sudo"), "root needs no sudo: {label}");
    } else {
        assert!(
            label.starts_with("sudo"),
            "a non-root install keeps its sudo: {label}"
        );
    }
    assert!(label.contains("dnf"));
    assert!(label.contains("vim"));
    assert!(label.contains("git"));
}

#[cfg(unix)]
mod seam_tests {
    use serial_test::serial;

    use cfgd_core::errors::PackageError;
    use cfgd_core::providers::PackageManager;
    use cfgd_core::test_helpers::{ToolShim, test_package_context, test_printer, test_state};

    use super::super::{
        APK_BIN_ENV, APT_GET_BIN_ENV, DNF_BIN_ENV, DPKG_QUERY_BIN_ENV, PACMAN_BIN_ENV, PKG_BIN_ENV,
        ZYPPER_BIN_ENV, apk_manager, apt_manager, dnf_manager, pacman_manager, pkg_manager,
        zypper_manager,
    };

    #[test]
    #[serial]
    fn apt_manager_installed_packages_honors_dpkg_query_seam() {
        let _shim = ToolShim::install(DPKG_QUERY_BIN_ENV, 0, "curl\nwget\nbash\n", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        let pkgs = apt_manager()
            .installed_packages(&cx)
            .expect("installed_packages should succeed with shim");
        assert!(pkgs.contains("curl"));
        assert!(pkgs.contains("wget"));
        assert!(pkgs.contains("bash"));
    }

    #[test]
    #[serial]
    fn install_empty_package_list_is_noop_and_does_not_invoke_shim() {
        // The empty-list early-return must NOT invoke the underlying package
        // manager — a stray invocation would mean cfgd shipped `apt-get install`
        // with no packages, which apt-get treats as success but is wasteful.
        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apt_manager().install(&[], &cx).unwrap();
        assert_eq!(shim.invocation_count(), 0, "shim must not be invoked");
    }

    #[test]
    #[serial]
    fn uninstall_empty_package_list_is_noop_and_does_not_invoke_shim() {
        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apt_manager().uninstall(&[], &cx).unwrap();
        assert_eq!(shim.invocation_count(), 0, "shim must not be invoked");
    }

    /// install / uninstall / update tests below depend on `strip_sudo_for_exec`
    /// removing the leading `sudo` so the shimmed binary (apt-get, dnf, etc.) is
    /// the actual program invoked — the `sudo` fallback would bypass the seam.
    /// The strip fires whenever the wrapped tool's seam env is set, so these
    /// run identically as root and as an unprivileged CI runner.
    #[test]
    #[serial]
    fn apt_install_invokes_apt_get_shim_with_package_args() {
        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apt_manager()
            .install(&["curl".into(), "wget".into()], &cx)
            .unwrap();
        let log = shim.argv_log();
        assert_eq!(shim.invocation_count(), 1, "single install invocation");
        assert!(log.contains("install"), "must invoke install subcmd: {log}");
        assert!(log.contains("-y"), "must pass -y flag: {log}");
        assert!(log.contains("curl"), "must include curl in argv: {log}");
        assert!(log.contains("wget"), "must include wget in argv: {log}");
    }

    #[test]
    #[serial]
    fn apt_uninstall_invokes_apt_get_shim_with_remove_subcommand() {
        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apt_manager().uninstall(&["nginx".into()], &cx).unwrap();
        let log = shim.argv_log();
        assert_eq!(shim.invocation_count(), 1);
        assert!(log.contains("remove"), "must invoke remove subcmd: {log}");
        assert!(log.contains("-y"));
        assert!(log.contains("nginx"));
    }

    #[test]
    #[serial]
    fn apt_install_failure_propagates_command_failed_error() {
        let _shim = ToolShim::install(APT_GET_BIN_ENV, 7, "", "E: Could not get lock\n");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        let err = apt_manager().install(&["curl".into()], &cx).unwrap_err();
        // Failed exit must surface as PackageError::InstallFailed (via
        // run_pkg_cmd_live's tag arg "install"), not silent success.
        let msg = err.to_string();
        assert!(
            msg.contains("install") || msg.contains("apt") || msg.contains("7"),
            "install error should surface manager/op/exit-code: {msg}"
        );
    }

    #[test]
    #[serial]
    fn apt_update_invokes_apt_get_update() {
        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apt_manager().refresh_index(&cx).unwrap();
        let log = shim.argv_log();
        assert_eq!(shim.invocation_count(), 1);
        assert!(
            log.trim().ends_with("update"),
            "update should be the final argv token: {log}"
        );
    }

    #[test]
    #[serial]
    fn dnf_update_tolerates_exit_100() {
        // dnf check-update returns 100 when updates are available.
        let shim = ToolShim::install(DNF_BIN_ENV, 100, "Updates available\n", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        dnf_manager()
            .refresh_index(&cx)
            .expect("dnf update must tolerate exit 100");
        assert_eq!(shim.invocation_count(), 1);
    }

    #[test]
    #[serial]
    fn a_dnf_refresh_that_failed_or_was_denied_is_an_error() {
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        let refresh = |stderr: &str| {
            let _shim = ToolShim::install(DNF_BIN_ENV, 1, "", stderr);
            match dnf_manager().refresh_index(&cx) {
                Err(cfgd_core::errors::CfgdError::Package(e)) => e,
                other => panic!("exit 1 is a failed refresh, got: {other:?}"),
            }
        };
        assert!(matches!(
            refresh("Error: Cannot download repomd.xml\n"),
            PackageError::InstallFailed { .. }
        ));
        assert!(matches!(
            refresh("u is not in the sudoers file.\n"),
            PackageError::RefreshDenied { .. }
        ));
    }

    /// A refusal is recognised by its English wording, which every tool here
    /// translates.
    #[cfg(unix)]
    #[test]
    #[serial]
    fn an_index_refresh_asks_for_untranslated_messages() {
        let _german = cfgd_core::test_helpers::EnvVarGuard::set("LC_ALL", "de_DE.UTF-8");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        for (seam, manager) in [
            (APT_GET_BIN_ENV, apt_manager()),
            (DNF_BIN_ENV, dnf_manager()),
        ] {
            let shim = ToolShim::install(seam, 0, "", "");
            manager.refresh_index(&cx).unwrap();
            assert_eq!(shim.env_seen("LC_ALL").as_deref(), Some("C"), "{seam}");
        }
    }

    #[test]
    #[serial]
    fn an_apt_refresh_sudo_refuses_is_denied() {
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        for stderr in [
            "sudo: I'm sorry u. I'm afraid I can't do that\n",
            "Sorry, user u may not run sudo on box.\n",
            "sudo: a password is required\n",
            "E: Unable to lock directory /var/lib/apt/lists/, are you root?\n",
            "E: Could not open lock file /var/lib/apt/lists/lock - open (13: Permission denied)\n",
            "ERROR: Unable to lock database: Permission denied\nERROR: Failed to open apk database: Permission denied\n",
            "ERROR: Unable to open log: Permission denied\n",
        ] {
            let _shim = ToolShim::install(APT_GET_BIN_ENV, 1, "", stderr);
            match apt_manager().refresh_index(&cx) {
                Err(cfgd_core::errors::CfgdError::Package(PackageError::RefreshDenied {
                    manager,
                    message,
                })) => {
                    assert_eq!(manager, "apt");
                    assert!(message.contains(stderr.trim()), "{message}");
                }
                other => panic!("{stderr:?} is a denial, got: {other:?}"),
            }
        }
        for stderr in [
            "sudo: unable to resolve host box\nE: Failed to fetch file:/srv/repo (13: Permission denied)\n",
            "ERROR: Unable to open log: No space left on device\n",
        ] {
            let _shim = ToolShim::install(APT_GET_BIN_ENV, 100, "", stderr);
            assert!(
                matches!(
                    apt_manager().refresh_index(&cx),
                    Err(cfgd_core::errors::CfgdError::Package(
                        PackageError::InstallFailed { .. }
                    ))
                ),
                "{stderr:?} is no denial"
            );
        }
    }

    #[test]
    #[serial]
    fn apk_install_invokes_apk_add() {
        // The seam is set, so `strip_sudo_for_exec` drops the declared
        // `sudo` and the shim sees `add` as argv[0].
        let shim = ToolShim::install(APK_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apk_manager().install(&["curl".into()], &cx).unwrap();
        let log = shim.argv_log();
        assert!(log.contains("add"), "apk install uses 'add': {log}");
        assert!(log.contains("curl"), "package must appear: {log}");
    }

    #[test]
    #[serial]
    fn apk_install_raises_a_held_package_via_apk_upgrade_not_add() {
        // The listing already carries `curl`, so `install` partitions it
        // into `held` and raises it through `apk upgrade curl` instead of
        // re-running `apk add curl`, which would no-op; `wget` is unheld
        // and still installs via `apk add`.
        let shim = ToolShim::install(APK_BIN_ENV, 0, "curl-7.88.1-r1\n", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        apk_manager()
            .install(&["curl".into(), "wget".into()], &cx)
            .unwrap();
        let log = shim.argv_log();
        assert!(
            log.contains("upgrade curl"),
            "held package must be raised via `apk upgrade`: {log}"
        );
        assert!(
            log.contains("add wget"),
            "unheld package must still install via `apk add`: {log}"
        );
        assert!(
            !log.contains("add curl"),
            "held package must not be re-run through `apk add`: {log}"
        );
    }

    #[test]
    #[serial]
    fn pacman_install_passes_noconfirm_through_shim() {
        let shim = ToolShim::install(PACMAN_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        pacman_manager().install(&["vim".into()], &cx).unwrap();
        let log = shim.argv_log();
        assert!(
            log.contains("--noconfirm"),
            "pacman install must include --noconfirm: {log}"
        );
        assert!(log.contains("vim"));
    }

    #[test]
    #[serial]
    fn pkg_install_invokes_pkg_install() {
        let shim = ToolShim::install(PKG_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        pkg_manager().install(&["bash".into()], &cx).unwrap();
        let log = shim.argv_log();
        assert!(log.contains("install"));
        assert!(log.contains("bash"));
        assert!(log.contains("-y"));
    }

    /// The bare shape of every apt spawn — root, or this seam — hands debconf's
    /// and needrestart's switches to apt-get through the environment, read
    /// back from what the shim itself was spawned with. Each spawn path is
    /// driven: install, uninstall, the index refresh, and the mediated
    /// bootstrap's install. pkg's bootstrap switch is read the same way.
    #[test]
    #[serial]
    fn apt_and_pkg_spawns_hand_their_env_to_the_tool_on_the_bare_shape() {
        let _clear: Vec<_> = ["DEBIAN_FRONTEND", "NEEDRESTART_MODE", "ASSUME_ALWAYS_YES"]
            .into_iter()
            .map(cfgd_core::test_helpers::EnvVarGuard::unset)
            .collect();
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);

        let shim = ToolShim::install(APT_GET_BIN_ENV, 0, "", "");
        let apt = apt_manager();
        let spawns: [(&str, &dyn Fn()); 4] = [
            ("install", &|| apt.install(&["curl".into()], &cx).unwrap()),
            ("uninstall", &|| {
                apt.uninstall(&["curl".into()], &cx).unwrap()
            }),
            ("refresh_index", &|| apt.refresh_index(&cx).unwrap()),
            ("family_install_command", &|| {
                let status = super::super::family_install_command("apt", &["curl"])
                    .expect("apt composes an install")
                    .status()
                    .expect("the shim spawns");
                assert!(status.success());
            }),
        ];
        for (n, (path, spawn)) in spawns.into_iter().enumerate() {
            spawn();
            assert_eq!(
                shim.invocation_count(),
                n + 1,
                "{path} spawned apt-get once"
            );
            assert_eq!(
                shim.env_seen("DEBIAN_FRONTEND").as_deref(),
                Some("noninteractive"),
                "{path}"
            );
            assert_eq!(
                shim.env_seen("NEEDRESTART_MODE").as_deref(),
                Some("a"),
                "{path}"
            );
        }
        drop(shim);

        let shim = ToolShim::install(PKG_BIN_ENV, 0, "", "");
        pkg_manager().refresh_index(&cx).unwrap();
        assert_eq!(shim.invocation_count(), 1);
        assert_eq!(shim.env_seen("ASSUME_ALWAYS_YES").as_deref(), Some("yes"));
    }

    #[test]
    #[serial]
    fn zypper_uninstall_invokes_zypper_remove() {
        let shim = ToolShim::install(ZYPPER_BIN_ENV, 0, "", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        zypper_manager().uninstall(&["vim".into()], &cx).unwrap();
        let log = shim.argv_log();
        assert!(log.contains("remove"), "zypper uninstall: {log}");
        assert!(log.contains("vim"));
    }

    #[test]
    #[serial]
    fn apt_installed_packages_with_versions_uses_list_with_versions_override() {
        // apt_manager has `list_with_versions: Some(list_apt_with_versions)`;
        // verify the override branch fires and returns parsed pkg/version
        // pairs rather than the fallback "unknown" version.
        let _shim = ToolShim::install(
            DPKG_QUERY_BIN_ENV,
            0,
            "curl\t7.88.1-1\nwget\t1.21.3-1ubuntu1\n",
            "",
        );
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        let pkgs = apt_manager().installed_packages_with_versions(&cx).unwrap();
        assert_eq!(pkgs.len(), 2);
        let curl = pkgs.iter().find(|p| p.name == "curl").unwrap();
        assert_eq!(curl.version, "7.88.1-1");
        let wget = pkgs.iter().find(|p| p.name == "wget").unwrap();
        assert_eq!(wget.version, "1.21.3-1ubuntu1");
    }

    #[test]
    #[serial]
    fn apk_installed_packages_with_versions_fallback_returns_unknown_versions() {
        // apk_manager has `list_with_versions: None`; the default trait path
        // wraps `installed_packages` with `version: "unknown"`.
        let _shim = ToolShim::install(APK_BIN_ENV, 0, "curl-7.88.1-r1\nwget-1.21.3-r2\n", "");
        let printer = test_printer();
        let state = test_state();
        let cx = test_package_context(&printer, &state);
        let pkgs = apk_manager().installed_packages_with_versions(&cx).unwrap();
        assert!(!pkgs.is_empty(), "shim output should produce packages");
        for p in &pkgs {
            assert_eq!(
                p.version, "unknown",
                "fallback path must report 'unknown' versions, got: {p:?}"
            );
        }
    }

    #[test]
    fn apt_package_aliases_routes_through_aliases_fn_branch() {
        // apt_manager has `aliases_fn: Some(apt_aliases)`. The aliases fn
        // returns Debian package alternatives for canonical names like
        // `fd` → `["fd-find"]` (Debian renamed for namespace conflicts).
        let aliases = apt_manager().package_aliases("fd").unwrap();
        assert!(
            aliases.contains(&"fd-find".to_string()),
            "apt alias for fd should include fd-find, got: {aliases:?}"
        );
    }

    #[test]
    fn dnf_package_aliases_routes_through_aliases_fn_branch() {
        // dnf_aliases maps `fd` → `fd-find` (same upstream-vs-distro split as apt).
        let aliases = dnf_manager().package_aliases("fd").unwrap();
        assert_eq!(aliases, vec!["fd-find".to_string()]);
    }

    /// The `pkg` comparator memo caches only `Ok`: a transient spawn
    /// failure must not poison the pair for the manager instance's
    /// lifetime — the next ask for the same `(available, floor)` pair must
    /// actually spawn `pkg` again, not replay a stale `Err`.
    #[test]
    #[serial]
    fn pkg_version_meets_minimum_checked_does_not_memoize_a_spawn_failure() {
        let mgr = pkg_manager();
        {
            // No shim installed: the env var names a binary that cannot be
            // found, so the spawn itself fails.
            let _guard = cfgd_core::test_helpers::EnvVarGuard::set(
                PKG_BIN_ENV,
                "/nonexistent/cfgd-test-pkg-bin-does-not-exist",
            );
            let first = mgr.version_meets_minimum_checked("1.0", "1.0");
            assert!(
                first.is_err(),
                "a nonexistent pkg binary must fail to spawn: {first:?}"
            );
        }

        let shim = ToolShim::install(PKG_BIN_ENV, 0, ">\n", "");
        let second = mgr.version_meets_minimum_checked("1.0", "1.0");
        assert_eq!(
            second,
            Ok(true),
            "a memoized spawn failure would still answer Err here: {second:?}"
        );
        assert!(
            !shim.argv_log().is_empty(),
            "the second ask must actually spawn pkg again, not read a cached failure"
        );
    }
}

/// Every Unix family installs as a privileged user, and the declaration is the
/// only place that can say so: [`strip_sudo_for_exec`] drops the `sudo` when the
/// process is already root or a test has set the family's seam, so a family that
/// never declared one spawns `pkg install -y` as an ordinary user and FreeBSD
/// refuses it. That is how the `pkg` and `apk` families came to be unable to
/// install anything on a non-root host, for their own packages and for a
/// mediated bootstrap alike.
///
/// Judged on the declaration, so the claim holds at either uid, and then on the
/// composed argv with no seam set, whose two arms are the two uids.
#[test]
#[serial_test::serial]
fn every_unix_family_declares_the_privilege_its_install_needs() {
    let families: Vec<(&str, String)> = SIMPLE_FAMILIES
        .iter()
        .map(|(name, build)| {
            (
                *name,
                super::super::shared::tool_seam_var(build().install_program()),
            )
        })
        .collect();
    for (name, _) in &families {
        let mgr = simple_manager(name).unwrap_or_else(|| panic!("{name} is a family"));
        for (slot, cmd) in [
            ("install_cmd", Some(mgr.install_cmd)),
            ("uninstall_cmd", Some(mgr.uninstall_cmd)),
            ("update_cmd", mgr.update_cmd),
            ("upgrade_cmd", mgr.upgrade_cmd),
        ] {
            let Some(cmd) = cmd else { continue };
            assert_eq!(
                cmd.first(),
                Some(&"sudo"),
                "{name}'s {slot} must lead with sudo so a non-root host can run it: {cmd:?}"
            );
        }
    }

    // No seam, so the composition answers from the uid alone.
    let _seams: Vec<_> = families
        .iter()
        .map(|(_, seam)| cfgd_core::test_helpers::EnvVarGuard::unset(seam))
        .collect();
    let root = cfgd_core::is_root();
    for (name, _) in &families {
        let cmd = family_install_command(name, &["ripgrep"])
            .unwrap_or_else(|| panic!("{name} composes an install"));
        let program = cmd.get_program().to_string_lossy().into_owned();
        if root {
            assert_ne!(
                program, "sudo",
                "{name} must not re-elevate a run that is already root"
            );
        } else {
            assert_eq!(
                program, "sudo",
                "{name} must elevate an install an ordinary user cannot perform"
            );
        }
    }
}

/// The sudo shape of an apt command, judged on the argv left after the `sudo`
/// strip so it holds at either uid: sudo resets the environment, so the
/// switches ride the argv through `env(1)`. Once `sudo` is gone the argv is the
/// declaration itself, and the Command carries the switches instead.
#[test]
fn apt_spells_its_noninteractive_env_through_sudo_env() {
    let mgr = apt_manager();
    assert_eq!(
        join_cmd(
            &mgr.argv_after_strip(&["sudo", "apt-get", "install", "-y"]),
            &["curl".to_string(), "wget".to_string()],
        ),
        "sudo env DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a apt-get install -y curl wget"
    );
    assert_eq!(
        mgr.argv_after_strip(&["apt-get", "install", "-y"]),
        ["apt-get", "install", "-y"]
    );
}

/// Every verb slot of every family in [`SIMPLE_FAMILIES`] spawns with the
/// family's environment and prints exactly the argv it spawns, and every apt
/// slot that runs dpkg answers dpkg's conffile question up front while the
/// index refresh, which runs no dpkg, carries neither option.
///
/// The families come from the table `simple_manager` resolves from, and each
/// needs a row in the environment table below, so a new family fails here until its
/// environment is named. `SimpleManager` is destructured with no `..`, so a new
/// field fails to compile here until it is sorted into a walked verb slot or
/// bound to `_` with the reason it takes no part.
#[test]
#[serial_test::serial]
fn every_family_verb_spawns_with_the_family_env() {
    const CONFFILE: [&str; 4] = [
        "-o",
        "Dpkg::Options::=--force-confdef",
        "-o",
        "Dpkg::Options::=--force-confold",
    ];
    let apt: &[(&str, &str)] = &[
        ("DEBIAN_FRONTEND", "noninteractive"),
        ("NEEDRESTART_MODE", "a"),
    ];
    let pkg: &[(&str, &str)] = &[("ASSUME_ALWAYS_YES", "yes")];
    let expected_env = |name: &str| -> &[(&str, &str)] {
        match name {
            "apt" => apt,
            "pkg" => pkg,
            "dnf" | "yum" | "apk" | "pacman" | "zypper" => &[],
            other => panic!("{other} has no row in the environment table"),
        }
    };

    let managers: Vec<SimpleManager> = SIMPLE_FAMILIES
        .iter()
        .map(|(family, build)| {
            let mgr = build();
            assert_eq!(mgr.mgr_name, *family, "a table row names its own manager");
            let resolved = simple_manager(family).unwrap_or_else(|| panic!("{family} resolves"));
            assert_eq!(resolved.mgr_name, *family);
            mgr
        })
        .collect();
    let _seams: Vec<_> = managers
        .iter()
        .map(|mgr| {
            cfgd_core::test_helpers::EnvVarGuard::unset(&super::super::shared::tool_seam_var(
                mgr.install_program(),
            ))
        })
        .collect();

    let mut apt_dpkg_slots = 0;
    for mgr in &managers {
        let SimpleManager {
            mgr_name: name,
            // Read-only listing: a query asks no question, so it runs without the family
            // environment.
            list_cmd: _,
            install_cmd,
            uninstall_cmd,
            update_cmd,
            upgrade_cmd,
            raise_verb: _,
            update_exits_100: _,
            env,
            parse_list: _,
            query_version: _,
            is_available_fn: _,
            list_with_versions: _,
            aliases_fn: _,
            pkg_version_memo: _,
        } = mgr;
        let expected = expected_env(name);
        assert_eq!(*env, expected, "{name}'s declared environment");
        assert_eq!(
            super::super::shared::arm_tool(name),
            Some(mgr.install_program()),
            "{name}'s bootstrap arm spawns the program its own install runs"
        );
        // (slot, argv, whether the verb runs dpkg on an apt host)
        for (slot, parts, runs_dpkg) in [
            ("install_cmd", Some(*install_cmd), true),
            ("uninstall_cmd", Some(*uninstall_cmd), true),
            ("update_cmd", *update_cmd, false),
            ("upgrade_cmd", *upgrade_cmd, true),
        ] {
            let Some(parts) = parts else { continue };

            let under_sudo = mgr.argv_after_strip(parts);
            let mut want: Vec<String> = Vec::new();
            if !expected.is_empty() {
                want.push("sudo".into());
                want.push("env".into());
                want.extend(expected.iter().map(|(k, v)| format!("{k}={v}")));
                want.extend(parts[1..].iter().map(|s| s.to_string()));
            } else {
                want.extend(parts.iter().map(|s| s.to_string()));
            }
            assert_eq!(under_sudo, want, "{name}'s {slot} under sudo");

            let cmd = mgr.spawn_command(parts);
            let envs: Vec<_> = cmd.get_envs().collect();
            for (k, v) in expected {
                assert!(
                    envs.contains(&(std::ffi::OsStr::new(k), Some(std::ffi::OsStr::new(v)))),
                    "{name}'s {slot} spawns without {k}={v}: {envs:?}"
                );
            }
            let spawned: Vec<String> = std::iter::once(cmd.get_program())
                .chain(cmd.get_args())
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                mgr.display_cmd(parts, &[]),
                spawned.join(" "),
                "{name}'s {slot} label must print the argv it spawns"
            );

            if *name == "apt" {
                let holds = parts.windows(CONFFILE.len()).any(|w| w == CONFFILE);
                if runs_dpkg {
                    apt_dpkg_slots += 1;
                    assert!(
                        holds,
                        "apt's {slot} runs dpkg without the conffile answer: {parts:?}"
                    );
                } else {
                    assert!(
                        !parts.iter().any(|t| t.starts_with("Dpkg::Options")),
                        "apt's {slot} runs no dpkg: {parts:?}"
                    );
                }
            }
        }
    }
    assert!(
        apt_dpkg_slots >= 2,
        "the apt dpkg walk reached {apt_dpkg_slots} slots"
    );
}

/// `zypper refresh` takes no `-y`, so the global `--non-interactive` is the
/// only thing between a new repository key and a trust prompt waiting on
/// stdin. Install and remove carry `-y`, zypper's alias for the same switch.
#[test]
fn zypper_refresh_runs_non_interactive() {
    let mgr = zypper_manager();
    assert_eq!(
        mgr.update_cmd,
        Some(&["sudo", "zypper", "--non-interactive", "refresh"][..])
    );
    assert!(mgr.install_cmd.contains(&"-y") && mgr.uninstall_cmd.contains(&"-y"));
}

/// Every program a family spawns has a [`PROGRAM_SEAMS`] row, and each row's
/// seam is the name `strip_sudo_for_exec` derives for the same program, so the
/// availability probe, the spawn and the sudo strip read one variable. A family
/// whose install program had no row would answer unavailable on every host.
/// Every row names a program a family command or a version query spawns, so a
/// row nothing reads fails too.
#[test]
fn every_family_program_spawns_through_its_derived_seam() {
    for (program, env) in PROGRAM_SEAMS {
        assert_eq!(
            *env,
            super::super::shared::tool_seam_var(program),
            "{program}'s seam row names the variable its sudo strip reads"
        );
    }
    let mut spawned: std::collections::BTreeSet<&str> = Default::default();
    for (name, build) in SIMPLE_FAMILIES {
        for program in build().spawned_programs() {
            assert!(
                program_seam(program).is_some(),
                "{name} spawns {program}, which has no row in PROGRAM_SEAMS"
            );
            spawned.insert(program);
        }
    }
    // The version queries spawn by name through `cmd_with_seam`, read off the
    // module's code with comments dropped.
    let versions =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/packages/versions/mod.rs");
    let production = cfgd_core::test_helpers::blank_comments(
        &cfgd_core::test_helpers::production_slice_of(&versions),
    );
    let mut queried = 0;
    for (at, _) in production.match_indices("cmd_with_seam(\"") {
        let rest = &production[at + "cmd_with_seam(\"".len()..];
        if let Some(program) = rest.split('"').next() {
            queried += 1;
            spawned.insert(program);
        }
    }
    // apt-cache, apk, pkg twice, dpkg-query and rpm.
    assert!(queried >= 6, "read {queried} version-query spawns");
    for (program, _) in PROGRAM_SEAMS {
        assert!(
            spawned.contains(program),
            "the PROGRAM_SEAMS row for {program} names a program nothing spawns"
        );
    }
}
