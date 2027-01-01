use cfgd_core::output::CommandOutput;
use cfgd_core::output::Printer;
use cfgd_core::providers::{NoteSink, PackageContext};
use cfgd_core::test_helpers::NullPackageState;
use cfgd_core::test_helpers::{code_line as code_of, declared_fn_name, reaches_fn};

use super::*;

/// The context `run_pkg_cmd_live` takes, over the printer and sink these
/// fixtures already build. `caller_owns_status` stays false unless a case sets
/// it: with nothing above emitting a line, the window is the action and must
/// settle its own.
fn cx_for<'a>(printer: &'a Printer, notes: &'a NoteSink) -> PackageContext<'a> {
    PackageContext::with_notes(printer, &NullPackageState, notes)
}

fn test_cmd_output(stdout: &str, stderr: &str) -> CommandOutput {
    CommandOutput {
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        status: std::process::ExitStatus::default(),
        duration: std::time::Duration::from_secs(0),
        urls: Vec::new(),
    }
}

#[test]
fn strip_version_suffix_removes_version() {
    assert_eq!(strip_version_suffix("curl-7.88.1"), "curl");
}

#[test]
fn strip_version_suffix_no_version() {
    assert_eq!(strip_version_suffix("curl"), "curl");
}

#[test]
fn strip_version_suffix_hyphen_no_digit() {
    assert_eq!(strip_version_suffix("lib-utils"), "lib-utils");
}

#[test]
fn strip_arch_suffix_removes_arch() {
    assert_eq!(strip_arch_suffix("vim.x86_64"), "vim");
}

#[test]
fn strip_arch_suffix_noarch() {
    assert_eq!(strip_arch_suffix("vim.noarch"), "vim");
}

#[test]
fn strip_arch_suffix_no_dot() {
    assert_eq!(strip_arch_suffix("vim"), "vim");
}

#[test]
fn stderr_lossy_converts() {
    use std::process::Output;
    let output = Output {
        status: std::process::ExitStatus::default(),
        stdout: vec![],
        stderr: b"error message".to_vec(),
    };
    assert_eq!(cfgd_core::stderr_lossy_trimmed(&output), "error message");
}

#[test]
fn extract_caveats_brew_section() {
    let output = test_cmd_output(
        "==> Installing ripgrep\n==> Caveats\nAdd to PATH: /opt/homebrew/bin\nRestart terminal.\n==> Summary\nDone.",
        "",
    );
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("Add to PATH"));
    assert!(notes[0].message.contains("Restart terminal."));
}

/// A brew caveat's role is read off its body: `⚠` means "act on this", and a
/// "here is where it went" report is `◉` whatever section it was scraped
/// from. Every other manager's caveat is a line the tool itself labelled a
/// warning, and keeps that severity.
#[test]
fn a_brew_caveat_is_a_warning_only_when_it_asks_the_reader_to_act() {
    let report = test_cmd_output(
        "==> Caveats\nBash completion has been installed to:\n  /home/linuxbrew/.linuxbrew/etc/bash_completion.d\n",
        "",
    );
    let notes = extract_caveats("brew", &report);
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].role,
        Role::Info,
        "a side-effect report wears the info glyph: {:?}",
        notes[0].message
    );

    for body in [
        "To start postgresql now and restart at login:\n  brew services start postgresql",
        "If you need to have openssl first in your PATH, run:\n  echo 'export PATH=...' >> ~/.zshrc",
        "The formula built, but is not symlinked into /usr/local\nYou can try again using:\n  brew link foo",
        "Add to PATH: /opt/homebrew/bin\nRestart terminal.",
    ] {
        let output = test_cmd_output(&format!("==> Caveats\n{body}\n"), "");
        let notes = extract_caveats("brew", &output);
        assert_eq!(notes.len(), 1, "{body:?}");
        assert_eq!(notes[0].role, Role::Warn, "an instruction warns: {body:?}");
    }

    let npm = test_cmd_output("", "npm warn deprecated foo@1.0\n");
    assert_eq!(extract_caveats("npm", &npm)[0].role, Role::Warn);
    let pip = test_cmd_output("WARNING: pip is out of date\n", "");
    assert_eq!(extract_caveats("pip", &pip)[0].role, Role::Warn);
}

#[test]
fn extract_caveats_brew_no_caveats() {
    let output = test_cmd_output("==> Installing ripgrep\n==> Summary\nDone.", "");
    let notes = extract_caveats("brew", &output);
    assert!(notes.is_empty());
}

#[test]
fn extract_caveats_npm_warnings() {
    let output = test_cmd_output(
        "",
        "npm warn deprecated foo@1.0\nnpm WARN peer dep missing\n",
    );
    let notes = extract_caveats("npm", &output);
    assert_eq!(notes.len(), 2);
}

#[test]
fn extract_caveats_pip_warnings() {
    let output = test_cmd_output("WARNING: pip is out of date\nInstalled black\n", "");
    let notes = extract_caveats("pip", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("pip is out of date"));
}

#[test]
fn extract_caveats_generic_manager() {
    let output = test_cmd_output(
        "",
        "warning: package foo replaced bar\nnote: restart required\n",
    );
    let notes = extract_caveats("pacman", &output);
    assert_eq!(notes.len(), 2);
}

#[test]
fn extract_caveats_empty_output() {
    let output = test_cmd_output("", "");
    let notes = extract_caveats("brew", &output);
    assert!(notes.is_empty());
}

#[test]
fn strip_sudo_for_exec_returns_slice_unchanged_when_no_sudo() {
    let cmd: &[&str] = &["apt-get", "install", "-y"];
    let result = strip_sudo_for_exec(cmd);
    assert_eq!(result, &["apt-get", "install", "-y"]);
}

#[test]
fn strip_sudo_for_exec_empty_slice() {
    let cmd: &[&str] = &[];
    let result = strip_sudo_for_exec(cmd);
    assert!(result.is_empty());
}

#[test]
fn extract_caveats_brew_multiple_caveat_sections() {
    let output = test_cmd_output(
        "==> Caveats\nFirst caveat\n==> Installing dep\n==> Caveats\nSecond caveat\n",
        "",
    );
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 2);
    assert!(notes[0].message.contains("First caveat"));
    assert!(notes[1].message.contains("Second caveat"));
}

#[test]
fn extract_caveats_brew_cask_works_same_as_brew() {
    let output = test_cmd_output("==> Caveats\nRestart to complete install.\n==> Done\n", "");
    let notes = extract_caveats("brew-cask", &output);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].tag.as_deref(), Some("brew-cask"));
    assert!(notes[0].message.contains("Restart to complete install"));
}

#[test]
fn extract_caveats_brew_caveats_at_end_of_output() {
    // Caveats section at the very end with no following "==> " section
    let output = test_cmd_output(
        "==> Installing ripgrep\n==> Caveats\nAdd brew to PATH.\n",
        "",
    );
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("Add brew to PATH"));
}

#[test]
fn extract_caveats_npm_no_warnings() {
    let output = test_cmd_output("added 5 packages\n", "");
    let notes = extract_caveats("npm", &output);
    assert!(notes.is_empty());
}

#[test]
fn extract_caveats_pnpm_warnings() {
    let output = test_cmd_output("", "npm warn deprecated some-pkg@1.0\n");
    let notes = extract_caveats("pnpm", &output);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].tag.as_deref(), Some("pnpm"));
}

#[test]
fn extract_caveats_pipx_warnings() {
    let output = test_cmd_output(
        "WARNING: virtual environment exists\nInstalled httpie\n",
        "",
    );
    let notes = extract_caveats("pipx", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("virtual environment"));
}

#[test]
fn extract_caveats_generic_no_warnings() {
    let output = test_cmd_output("success", "all good\n");
    let notes = extract_caveats("unknown-mgr", &output);
    assert!(notes.is_empty());
}

#[test]
fn extract_caveats_generic_note_in_stderr() {
    let output = test_cmd_output("", "note: some important info\n");
    let notes = extract_caveats("zypper", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("some important info"));
}

#[test]
fn extract_caveats_generic_caveat_in_stderr() {
    let output = test_cmd_output("", "caveat: restart required\n");
    let notes = extract_caveats("apk", &output);
    assert_eq!(notes.len(), 1);
}

#[test]
fn strip_version_suffix_multiple_version_like_hyphens() {
    // "lib-xml2-2.10.3" → should strip from last hyphen before digit
    assert_eq!(strip_version_suffix("lib-xml2-2.10.3"), "lib-xml2");
}

#[test]
fn strip_version_suffix_only_digit_after_hyphen() {
    assert_eq!(strip_version_suffix("pkg-1"), "pkg");
}

#[test]
fn strip_version_suffix_empty_string() {
    assert_eq!(strip_version_suffix(""), "");
}

#[test]
fn strip_version_suffix_trailing_hyphen_no_digit() {
    assert_eq!(strip_version_suffix("pkg-"), "pkg-");
}

#[test]
fn strip_arch_suffix_multiple_dots() {
    // rsplit_once splits on the last dot
    assert_eq!(strip_arch_suffix("some.package.x86_64"), "some.package");
}

#[test]
fn strip_arch_suffix_empty_string() {
    assert_eq!(strip_arch_suffix(""), "");
}

#[test]
fn action_note_fields() {
    let note = ActionNote::warn("brew", "test message");
    assert_eq!(note.tag.as_deref(), Some("brew"));
    assert_eq!(note.message, "test message");
    assert_eq!(note.role, cfgd_core::output::Role::Warn);
    assert_eq!(
        ActionNote::info("go", "removed x").role,
        cfgd_core::output::Role::Info
    );
}

#[test]
fn extract_caveats_brew_empty_caveat_section() {
    // Caveats section immediately followed by another section with no content
    let output = test_cmd_output("==> Caveats\n==> Summary\nDone.", "");
    let notes = extract_caveats("brew", &output);
    assert!(notes.is_empty());
}

#[test]
fn extract_caveats_brew_caveat_in_stderr() {
    // Brew caveats appear in stdout, but test that stderr is also scanned
    let output = test_cmd_output("", "==> Caveats\nSet up PATH.\n");
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("Set up PATH"));
}

#[test]
fn extract_caveats_generic_warning_case_insensitive() {
    let output = test_cmd_output("", "WARNING: important\nWarning: also important\n");
    let notes = extract_caveats("zypper", &output);
    assert_eq!(notes.len(), 2);
}

#[test]
fn extract_caveats_generic_only_checks_stderr() {
    // Generic manager only scans stderr, not stdout
    let output = test_cmd_output("warning: this is in stdout\n", "");
    let notes = extract_caveats("unknown-mgr", &output);
    assert!(notes.is_empty());
}

#[test]
fn extract_caveats_npm_in_stdout() {
    // npm warnings can appear in stdout too (combined is checked)
    let output = test_cmd_output("npm warn old package\n", "");
    let notes = extract_caveats("npm", &output);
    assert_eq!(notes.len(), 1);
}

#[test]
fn extract_caveats_pip_in_stderr() {
    let output = test_cmd_output("", "WARNING: pip upgrade available\n");
    let notes = extract_caveats("pip", &output);
    assert_eq!(notes.len(), 1);
}

#[test]
fn strip_sudo_for_exec_single_element_sudo() {
    let cmd: &[&str] = &["sudo"];
    let result = strip_sudo_for_exec(cmd);
    // When running as non-root in tests, sudo stays
    if cfgd_core::is_root() {
        assert!(result.is_empty());
    } else {
        assert_eq!(result, &["sudo"]);
    }
}

#[test]
fn strip_sudo_for_exec_non_sudo_first() {
    let cmd: &[&str] = &["apt-get", "install", "sudo"];
    let result = strip_sudo_for_exec(cmd);
    // "sudo" is not the first element, so unchanged
    assert_eq!(result, &["apt-get", "install", "sudo"]);
}

#[test]
fn extract_caveats_brew_caveats_in_both_stdout_and_stderr() {
    let output = test_cmd_output(
        "==> Caveats\nStdout caveat here\n==> Done\n",
        "==> Caveats\nStderr caveat here\n",
    );
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().any(|n| n.message.contains("Stdout caveat")));
    assert!(notes.iter().any(|n| n.message.contains("Stderr caveat")));
}

#[test]
fn extract_caveats_pip_in_both_streams() {
    let output = test_cmd_output("WARNING: outdated pip\n", "WARNING: venv path conflict\n");
    let notes = extract_caveats("pip", &output);
    assert_eq!(notes.len(), 2);
}

/// No registered manager may emit a caveat with nothing in it: a blank body
/// paints a lone warning glyph beside the manager tag and tells the reader
/// nothing. Walked over every manager name so a new extractor arm is covered
/// by being registered, and driven with the shapes that produced one — a
/// header with only spacer lines under it, and a self-tag with no text.
#[test]
fn no_manager_can_emit_an_empty_caveat() {
    let blank_shapes = [
        "==> Caveats\n\n\n==> Summary\n",
        "npm warn \nnpm warn install-scripts\nnpm warn install-scripts\n",
        "WARNING:\n",
        "warning:   \n",
        "Caveat:\n",
        "note:\n",
        "\n\n",
    ];
    for manager in cfgd_core::config::ALL_MANAGER_NAMES {
        for shape in blank_shapes {
            for output in [test_cmd_output(shape, ""), test_cmd_output("", shape)] {
                for note in extract_caveats(manager, &output) {
                    assert!(
                        !note.message.trim().is_empty(),
                        "{manager} emitted an empty caveat from {shape:?}"
                    );
                }
            }
        }
    }
}

/// A caveat already labelled by the tool that printed it is double-tagged by
/// the time it renders: the owner group names the manager and the note carries
/// its `[manager]` tag, so `⚠ [npm] npm warn deprecated …` says npm three
/// times. Every extractor strips the tool's own label.
#[test]
fn no_manager_repeats_its_own_label_inside_a_caveat() {
    let cases = [
        ("npm", "npm warn deprecated glob@7: no longer supported\n"),
        ("pipx", "WARNING: pipx is not on PATH\n"),
        ("pip", "WARNING: pip is out of date\n"),
        ("cargo", "warning: cargo-audit is unmaintained\n"),
        ("winget", "Note: restart required\n"),
    ];
    for (manager, line) in cases {
        let notes = extract_caveats(manager, &test_cmd_output(line, line));
        assert!(!notes.is_empty(), "{manager} dropped its caveat: {line:?}");
        for note in &notes {
            let lowered = note.message.to_lowercase();
            for tag in ["npm warn", "warning:", "note:", "warn:", "caveat:"] {
                assert!(
                    !lowered.starts_with(tag),
                    "{manager} kept its own {tag:?} label: {:?}",
                    note.message
                );
            }
        }
    }
}

/// One npm advisory is one caveat however many physical lines npm wrapped it
/// over, and the code it repeats on every line is said once.
#[test]
fn npm_wraps_one_advisory_into_one_caveat() {
    let output = test_cmd_output(
        "npm warn deprecated inflight@1.0.6: This module is not supported\n\
         npm warn deprecated \n\
         npm warn deprecated Use lru-cache instead\n",
        "",
    );
    let notes = extract_caveats("npm", &output);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0]
            .message
            .starts_with("deprecated: inflight@1.0.6: This module is not supported"),
        "{:?}",
        notes[0].message
    );
    assert!(
        notes[0].message.contains("\n  Use lru-cache instead"),
        "the wrapped line reads as a continuation: {:?}",
        notes[0].message
    );
    assert_eq!(
        notes[0].message.matches("deprecated").count(),
        1,
        "the repeated code is said once: {:?}",
        notes[0].message
    );
}

#[test]
fn extract_caveats_npm_warn_uppercase_and_lowercase() {
    let output = test_cmd_output("npm warn old-dep\nnpm WARN peer issue\n", "");
    let notes = extract_caveats("npm", &output);
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|n| n.tag.as_deref() == Some("npm")));
}

#[test]
fn extract_caveats_brew_multiline_caveat_content() {
    let output = test_cmd_output(
        "==> Caveats\nLine 1 of caveat\nLine 2 of caveat\nLine 3 of caveat\n==> Summary\n",
        "",
    );
    let notes = extract_caveats("brew", &output);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("Line 1"));
    assert!(notes[0].message.contains("Line 2"));
    assert!(notes[0].message.contains("Line 3"));
}

#[test]
fn parse_version_field_ignores_version_substring_in_other_keys() {
    // "AppVersion:" should not be confused with "Version:"
    let output = "AppVersion: 2.0.0\nVersion: 3.0.0\n";
    assert_eq!(
        parse_version_field(output),
        Some("3.0.0".to_string()),
        "should match exact 'Version:' prefix, not substrings"
    );
}

#[test]
fn parse_version_field_trims_surrounding_whitespace() {
    let output = "  Version:   3.2.1  \n";
    assert_eq!(parse_version_field(output), Some("3.2.1".to_string()));
}

#[test]
fn parse_version_field_skips_non_version_lines() {
    let output = "Name: something\nDescription: a package\n";
    assert_eq!(parse_version_field(output), None);
}

#[test]
fn parse_version_field_first_match_wins() {
    let output = "Version: 1.0.0\nVersion: 2.0.0\n";
    assert_eq!(parse_version_field(output), Some("1.0.0".to_string()));
}

#[test]
fn parse_version_field_empty_string() {
    assert_eq!(parse_version_field(""), None);
}

#[test]
fn parse_version_field_version_at_start() {
    let output = "Version: 5.0\nOther: data\n";
    assert_eq!(parse_version_field(output), Some("5.0".to_string()));
}

#[test]
fn parse_version_field_with_extra_spaces_in_value() {
    let output = "Version:    1.2.3.4    \n";
    assert_eq!(parse_version_field(output), Some("1.2.3.4".to_string()));
}

#[test]
fn extract_caveats_generic_mixed_case_warning() {
    let output = test_cmd_output("", "Warning: something deprecated\n");
    let notes = extract_caveats("apk", &output);
    assert_eq!(notes.len(), 1);
}

#[test]
fn extract_caveats_generic_caveat_keyword_in_context() {
    let output = test_cmd_output("", "There is a caveat you should know about\n");
    let notes = extract_caveats("pacman", &output);
    assert_eq!(notes.len(), 1);
}

#[test]
fn extract_caveats_generic_ignores_normal_lines() {
    let output = test_cmd_output("", "Downloading packages...\nInstalling...\nComplete!\n");
    let notes = extract_caveats("dnf", &output);
    assert!(notes.is_empty());
}

#[test]
fn strip_version_suffix_nix_env_format() {
    // nix-env -q output format: "nixpkgs.ripgrep-14.1.0"
    assert_eq!(
        strip_version_suffix("nixpkgs.ripgrep-14.1.0"),
        "nixpkgs.ripgrep"
    );
}

#[test]
fn strip_version_suffix_single_digit_version() {
    assert_eq!(strip_version_suffix("tool-3"), "tool");
}

#[test]
fn strip_version_suffix_letter_after_hyphen() {
    // Letter after hyphen — not a version
    assert_eq!(strip_version_suffix("my-tool"), "my-tool");
}

#[test]
fn strip_arch_suffix_i686() {
    assert_eq!(strip_arch_suffix("glibc.i686"), "glibc");
}

#[test]
fn strip_arch_suffix_aarch64() {
    assert_eq!(strip_arch_suffix("kernel.aarch64"), "kernel");
}

#[test]
fn strip_arch_suffix_with_dots_in_name() {
    // Chocolatey-style package: "git.install" — only last dot is stripped
    assert_eq!(strip_arch_suffix("git.install"), "git");
}

#[test]
fn extract_caveats_brew_caveats_only_blank_lines() {
    let output = test_cmd_output("==> Caveats\n\n\n==> Summary\n", "");
    let notes = extract_caveats("brew", &output);
    // A caveat block holding nothing but blank lines says nothing. Emitted, it
    // paints a lone warning glyph beside the manager tag.
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn sudo_cmd_builds_correct_command_structure() {
    // sudo_cmd should prepend sudo when not root, or run directly when root
    let cmd = sudo_cmd("snap");
    let prog = format!("{:?}", cmd.get_program());
    if cfgd_core::is_root() {
        assert!(
            prog.contains("snap"),
            "as root, program should be snap, got: {}",
            prog
        );
    } else {
        assert!(
            prog.contains("sudo"),
            "as non-root, program should be sudo, got: {}",
            prog
        );
    }
}

#[test]
fn sudo_cmd_hands_the_program_to_sudo_off_root_and_runs_it_bare_under_root() {
    let cmd = sudo_cmd("dnf");
    let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
    if cfgd_core::is_root() {
        // Root runs the program itself, so nothing is left for an argument slot
        // to carry; an arg here would be a sudo-shaped argv aimed at dnf.
        assert_eq!(cmd.get_program(), "dnf");
        assert!(
            args.is_empty(),
            "as root, sudo_cmd must add no args, got: {args:?}"
        );
    } else {
        assert_eq!(cmd.get_program(), "sudo");
        assert_eq!(args, ["dnf"], "off root, the program is sudo's first arg");
    }
}

#[test]
#[serial_test::serial]
fn strip_sudo_for_exec_with_sudo_prefix() {
    // Pin the wrapped tool's seam unset so only the privilege branch decides.
    let _g = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::APT_GET_BIN_ENV);
    let cmd: &[&str] = &["sudo", "apt-get", "install", "-y"];
    let result = strip_sudo_for_exec(cmd);
    if cfgd_core::is_root() {
        // As root, sudo is stripped
        assert_eq!(result, &["apt-get", "install", "-y"]);
    } else {
        // As non-root with no seam, unchanged
        assert_eq!(result, &["sudo", "apt-get", "install", "-y"]);
    }
}

#[test]
#[serial_test::serial]
fn strip_sudo_for_exec_strips_when_wrapped_tool_seam_is_set() {
    // Seam set for the wrapped tool ⇒ sudo prefix dropped regardless of
    // privilege — the shim runs as the test user (see sudo_cmd_with_seam).
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(crate::seams::APT_GET_BIN_ENV, "/bin/true");
    let cmd: &[&str] = &["sudo", "apt-get", "install", "-y"];
    assert_eq!(strip_sudo_for_exec(cmd), &["apt-get", "install", "-y"]);
}

#[test]
fn run_pkg_cmd_install_error_maps_to_install_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd(
        "test-mgr",
        Command::new("sh").args(["-c", "echo install-err >&2; exit 1"]),
        "install",
    );
    let err = result.unwrap_err();
    assert!(
        matches!(&err, PackageError::InstallFailed { manager, message }
                if manager == "test-mgr" && message.contains("install-err")),
        "got: {:?}",
        err
    );
}

#[test]
fn run_pkg_cmd_uninstall_error_maps_to_uninstall_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd(
        "test-mgr",
        Command::new("sh").args(["-c", "echo rm-err >&2; exit 1"]),
        "uninstall",
    );
    let err = result.unwrap_err();
    assert!(
        matches!(&err, PackageError::UninstallFailed { manager, message }
                if manager == "test-mgr" && message.contains("rm-err")),
        "got: {:?}",
        err
    );
}

#[test]
fn run_pkg_cmd_list_error_maps_to_list_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd(
        "test-mgr",
        Command::new("sh").args(["-c", "echo list-err >&2; exit 1"]),
        "list",
    );
    let err = result.unwrap_err();
    assert!(
        matches!(&err, PackageError::ListFailed { manager, message }
                if manager == "test-mgr" && message.contains("list-err")),
        "got: {:?}",
        err
    );
}

#[test]
fn run_pkg_cmd_unknown_error_kind_maps_to_install_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    // The default match arm maps unknown error kinds to InstallFailed
    let result = run_pkg_cmd(
        "test-mgr",
        Command::new("sh").args(["-c", "echo unknown-err >&2; exit 1"]),
        "update",
    );
    let err = result.unwrap_err();
    match &err {
        PackageError::InstallFailed { manager, message } => {
            assert_eq!(manager, "test-mgr");
            assert!(message.contains("unknown-err"), "message: {message}");
        }
        other => panic!("expected InstallFailed, got: {other:?}"),
    }
}

#[test]
fn run_pkg_cmd_success_returns_output() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd(
        "test-mgr",
        Command::new("sh").args(["-c", "echo hello"]),
        "list",
    );
    let output = result.unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello"));
}

#[test]
fn run_pkg_cmd_msg_includes_prefix_in_error() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd_msg(
        "test-mgr",
        Command::new("sh").args(["-c", "echo detail >&2; exit 1"]),
        "install",
        "my-package",
    );
    let err = result.unwrap_err();
    assert!(
        matches!(&err, PackageError::InstallFailed { message, .. }
                if message.contains("my-package") && message.contains("detail")),
        "expected prefix and stderr in error, got: {:?}",
        err
    );
}

#[test]
fn run_pkg_cmd_msg_empty_prefix_not_prepended() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd_msg(
        "test-mgr",
        Command::new("sh").args(["-c", "echo only-stderr >&2; exit 1"]),
        "install",
        "",
    );
    let err = result.unwrap_err();
    // Empty prefix should not be prepended (the Some("") + is_empty check)
    assert!(
        matches!(&err, PackageError::InstallFailed { message, .. }
                if !message.starts_with(':') && message.contains("only-stderr")),
        "empty prefix should not prepend, got: {:?}",
        err
    );
}

#[test]
fn run_pkg_cmd_command_not_found_maps_to_command_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let result = run_pkg_cmd(
        "test-mgr",
        &mut Command::new("/nonexistent/binary/path/that/does/not/exist"),
        "install",
    );
    let err = result.unwrap_err();
    assert!(
        matches!(&err, PackageError::CommandFailed { manager, .. }
                if manager == "test-mgr"),
        "expected CommandFailed, got: {:?}",
        err
    );
}

/// The seam answers `brew_available` alone, in both directions.
///
/// A seam naming a file that is not there is how a test says this host has no
/// brew, and it is the only way: brew answers available from its own install
/// prefix as well as from `PATH`, so an emptied `PATH` leaves it reachable and
/// whatever the test meant to prove missing gets installed for real.
#[test]
#[serial_test::serial]
fn brew_available_answers_from_the_seam_in_both_directions() {
    let dir = tempfile::tempdir().expect("tempdir");

    let _missing = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::BREW_BIN_ENV,
        cfgd_core::test_helpers::ABSENT_SEAM_PATH,
    );
    assert!(
        !brew_available(),
        "a seam naming a file that is not there says this host has no brew"
    );

    cfgd_core::test_helpers::write_probe_tool(dir.path(), "brew");
    let planted = cfgd_core::test_helpers::probe_tool_path(dir.path(), "brew");
    let _present = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::BREW_BIN_ENV,
        planted.to_str().expect("probe path is valid UTF-8"),
    );
    assert!(
        brew_available(),
        "and a seam naming a file that IS there says it has one"
    );
}

#[test]
#[serial_test::serial]
fn brew_cmd_returns_valid_command() {
    // Serial-gated for the same CFGD_BREW_BIN race.
    let cmd = brew_cmd();
    let prog = format!("{:?}", cmd.get_program());
    // Should be "brew", the linuxbrew path, or "sudo" (when root + linuxbrew)
    assert!(
        prog.contains("brew") || prog.contains("sudo"),
        "brew_cmd should return brew or sudo command, got: {}",
        prog
    );
}

#[test]
fn brew_path_returns_option() {
    // The cache is process-wide and answers from whatever `PATH` was live at
    // the binary's first call, so the composition it holds is pinned by the
    // two `path_with_brew` cases below; what is provable here is that the
    // second call answers from the `OnceLock` rather than recomposing.
    let first = brew_path();
    let second = brew_path();
    assert_eq!(first, second, "the cached brew PATH must not move");
}

/// A `PATH` already holding one brew directory still gains the one it lacks.
///
/// The composition dedups by ENTRY, so `sbin` is prepended on its own; the
/// substring test this replaced saw `bin` in the string and withheld both.
#[test]
#[serial_test::serial]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_with_brew_adds_only_the_brew_directory_the_path_lacks() {
    // `brew_path_dirs` answers from `CFGD_BREW_BIN` when it is set, and the
    // expectation below is the platform pair, indexed by position.
    let _no_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let dirs = brew_path_dirs();
    // Declared first so it drops last, bracketing the whole PATH window.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env =
        cfgd_core::test_helpers::EnvVarGuard::set("PATH", &format!("{}:/usr/bin", dirs[0]));

    let composed = path_with_brew().expect("the sbin directory is missing and must be prepended");

    let expected = vec![dirs[1].clone(), dirs[0].clone(), "/usr/bin".to_string()];
    assert_eq!(path_entries(&composed), expected);
}

/// An entry that merely SPELLS a brew directory as its prefix is not that
/// directory: both are prepended past a `…/bin.bak`.
#[test]
#[serial_test::serial]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_with_brew_prepends_both_directories_past_a_lookalike_entry() {
    // `brew_path_dirs` answers from `CFGD_BREW_BIN` when it is set, and the
    // expectation below is the platform pair, indexed by position.
    let _no_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let dirs = brew_path_dirs();
    let lookalike = format!("{}.bak", dirs[0]);
    // Declared first so it drops last, bracketing the whole PATH window.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env =
        cfgd_core::test_helpers::EnvVarGuard::set("PATH", &format!("{lookalike}:/usr/bin"));

    let composed = path_with_brew().expect("neither brew directory is on PATH");

    let expected = vec![
        dirs[0].clone(),
        dirs[1].clone(),
        lookalike,
        "/usr/bin".to_string(),
    ];
    assert_eq!(path_entries(&composed), expected);
}

/// A composed `PATH` as the entries a child would search, so a case states
/// order and multiplicity rather than one string spelling of both.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_entries(composed: &str) -> Vec<String> {
    std::env::split_paths(composed)
        .map(|entry| entry.to_string_lossy().into_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Pure-helper coverage for tool_seam_var, resolve_tool_with_fallbacks,
// path_with_brew, brew_path_dirs, sudo_cmd_with_seam.
// ---------------------------------------------------------------------------

#[test]
fn tool_seam_var_uppercases_and_underscores() {
    assert_eq!(tool_seam_var("brew"), crate::seams::BREW_BIN_ENV);
    // env-literal-ok: pins what the derivation composes
    assert_eq!(tool_seam_var("brew-cask"), "CFGD_BREW_CASK_BIN");
    // env-literal-ok: pins what the derivation composes
    assert_eq!(tool_seam_var("npm"), "CFGD_NPM_BIN");
    // env-literal-ok: pins what the derivation composes
    assert_eq!(tool_seam_var("nix-env"), "CFGD_NIX_ENV_BIN");
}

#[test]
fn tool_seam_var_already_uppercase_is_idempotent() {
    // Already-uppercase inputs are passed through unchanged.
    assert_eq!(tool_seam_var("BREW"), crate::seams::BREW_BIN_ENV);
}

#[test]
#[serial_test::serial]
fn resolve_tool_with_fallbacks_uses_seam_when_set_to_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("shim");
    std::fs::write(&shim, b"#!/bin/sh\nexit 0\n").unwrap();

    // Snapshot + restore so this test plays nicely with parallel suites.
    let prev = std::env::var_os("CFGD_NEVER_REAL_TOOL_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::set_var("CFGD_NEVER_REAL_TOOL_BIN", &shim);
    }
    let resolved = resolve_tool_with_fallbacks("never-real-tool", &[]);
    // SAFETY: serial.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("CFGD_NEVER_REAL_TOOL_BIN", v),
            None => std::env::remove_var("CFGD_NEVER_REAL_TOOL_BIN"),
        }
    }
    assert_eq!(resolved.as_deref(), Some(shim.as_path()));
}

#[test]
#[serial_test::serial]
fn resolve_tool_with_fallbacks_walks_fallback_paths_when_seam_and_path_miss() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");
    let real = dir.path().join("real-tool");
    std::fs::write(&real, b"#!/bin/sh\nexit 0\n").unwrap();

    // Use a definitely-missing tool name so command_available returns false.
    let prev = std::env::var_os("CFGD_DEFINITELY_NOT_INSTALLED_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::remove_var("CFGD_DEFINITELY_NOT_INSTALLED_BIN");
    }
    let resolved =
        resolve_tool_with_fallbacks("definitely-not-installed", &[missing, real.clone()]);
    // SAFETY: serial.
    unsafe {
        if let Some(v) = prev {
            std::env::set_var("CFGD_DEFINITELY_NOT_INSTALLED_BIN", v);
        }
    }
    assert_eq!(resolved.as_deref(), Some(real.as_path()));
}

#[test]
#[serial_test::serial]
fn resolve_tool_with_fallbacks_returns_none_when_nothing_resolves() {
    let dir = tempfile::tempdir().unwrap();
    let missing1 = dir.path().join("nope1");
    let missing2 = dir.path().join("nope2");

    let prev = std::env::var_os("CFGD_DEFINITELY_NOT_INSTALLED_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::remove_var("CFGD_DEFINITELY_NOT_INSTALLED_BIN");
    }
    let resolved = resolve_tool_with_fallbacks("definitely-not-installed", &[missing1, missing2]);
    // SAFETY: serial.
    unsafe {
        if let Some(v) = prev {
            std::env::set_var("CFGD_DEFINITELY_NOT_INSTALLED_BIN", v);
        }
    }
    assert!(resolved.is_none());
}

#[test]
#[serial_test::serial]
fn brew_path_dirs_is_non_empty_on_linux_or_macos() {
    // `brew_path_dirs` answers from `CFGD_BREW_BIN` when it is set, so the
    // platform arm this pins is only reachable with the seam clear; a sibling
    // test's brew shim is a process-global that would answer in its place.
    let _no_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let dirs = brew_path_dirs();
    if cfg!(target_os = "linux") || cfg!(target_os = "macos") {
        assert!(!dirs.is_empty(), "expected brew dirs, got: {dirs:?}");
        // Every entry should be an absolute path.
        for d in &dirs {
            assert!(d.starts_with('/'), "non-absolute brew path dir: {d}");
        }
    } else {
        assert!(dirs.is_empty(), "non-linux/non-macos should be empty");
    }
}

/// The macOS prefix must not move across the bootstrap boundary — the plan
/// reads it before brew is installed and the record is written right after —
/// so the probe asks for the brew BINARY. A `bin` directory that exists without
/// one decides nothing: stock macOS ships `/usr/local/bin`, and a directory
/// probe would answer `/usr/local` on a bare Apple Silicon machine and
/// `/opt/homebrew` the moment the installer had run.
#[test]
fn a_bin_directory_with_no_brew_in_it_is_not_a_brew_prefix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("bin")).unwrap();
    assert!(
        !brew_prefix_holds_brew(dir.path()),
        "an empty bin directory is not evidence of brew"
    );

    std::fs::write(dir.path().join("bin/brew"), b"#!/bin/sh\n").unwrap();
    assert!(
        brew_prefix_holds_brew(dir.path()),
        "an installed brew is authoritative about its own prefix"
    );
}

/// With no brew installed the prefix is decided by the architecture the
/// installer targets and by nothing the install itself would change, so the
/// answer is identical before and after the bootstrap.
#[test]
fn the_macos_brew_prefix_with_no_brew_installed_comes_from_the_architecture() {
    assert_eq!(macos_brew_prefix_for_arch("aarch64"), "/opt/homebrew");
    assert_eq!(macos_brew_prefix_for_arch("x86_64"), "/usr/local");
}

/// The composition of the two: an installed brew wins over the architecture's
/// answer, the FIRST candidate holding one wins when several do (which is what
/// keeps an Apple Silicon machine on `/opt/homebrew` rather than on a stray
/// Intel prefix), and a machine with none falls through to the architecture.
#[test]
fn the_macos_brew_prefix_prefers_an_installed_brew_in_candidate_order() {
    let root = tempfile::tempdir().unwrap();
    let install_brew = |name: &str| {
        let prefix = root.path().join(name);
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::write(prefix.join("bin/brew"), b"#!/bin/sh\n").unwrap();
    };
    let bare = root.path().join("bare").to_string_lossy().into_owned();
    let first = root.path().join("first").to_string_lossy().into_owned();
    let second = root.path().join("second").to_string_lossy().into_owned();
    std::fs::create_dir_all(root.path().join("bare/bin")).unwrap();

    assert_eq!(
        macos_brew_prefix_from(&[&bare, &first, &second], "aarch64"),
        "/opt/homebrew",
        "no candidate holds a brew, so the architecture decides"
    );

    install_brew("second");
    assert_eq!(
        macos_brew_prefix_from(&[&bare, &first, &second], "aarch64"),
        second,
        "an installed brew is authoritative even when it is not the first candidate"
    );

    install_brew("first");
    assert_eq!(
        macos_brew_prefix_from(&[&bare, &first, &second], "aarch64"),
        first,
        "with two installed brews the earlier candidate wins"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn brew_path_dirs_linux_uses_linuxbrew_paths() {
    // `brew_path_dirs` answers from `CFGD_BREW_BIN` when it is set, so the
    // platform arm this pins is only reachable with the seam clear; a sibling
    // test's brew shim is a process-global that would answer in its place.
    let _no_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let dirs = brew_path_dirs();
    assert!(dirs.iter().any(|d| d.contains("linuxbrew")));
    assert!(dirs.iter().any(|d| d.ends_with("/bin")));
    assert!(dirs.iter().any(|d| d.ends_with("/sbin")));
}

#[test]
#[serial_test::serial]
fn sudo_cmd_with_seam_uses_seam_path_when_set() {
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("shim");
    std::fs::write(&shim, b"#!/bin/sh\nexit 0\n").unwrap();

    let prev = std::env::var_os("CFGD_FAKE_SUDO_TOOL_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::set_var("CFGD_FAKE_SUDO_TOOL_BIN", &shim);
    }
    let cmd = sudo_cmd_with_seam("fake-sudo-tool");
    // SAFETY: serial.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("CFGD_FAKE_SUDO_TOOL_BIN", v),
            None => std::env::remove_var("CFGD_FAKE_SUDO_TOOL_BIN"),
        }
    }
    let prog = format!("{:?}", cmd.get_program());
    assert!(prog.contains("shim"), "expected seam path, got: {prog}");
    // No "sudo" wrapper when seam is set
    assert!(!prog.starts_with("\"sudo\""), "got: {prog}");
}

#[test]
#[serial_test::serial]
fn sudo_cmd_with_seam_falls_back_to_sudo_cmd_when_unset() {
    let prev = std::env::var_os("CFGD_OTHER_FAKE_TOOL_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::remove_var("CFGD_OTHER_FAKE_TOOL_BIN");
    }
    let cmd = sudo_cmd_with_seam("other-fake-tool");
    // SAFETY: serial.
    unsafe {
        if let Some(v) = prev {
            std::env::set_var("CFGD_OTHER_FAKE_TOOL_BIN", v);
        }
    }
    let prog = format!("{:?}", cmd.get_program());
    // When not root, sudo_cmd prefixes with "sudo"; when root, runs program directly.
    if cfgd_core::is_root() {
        assert!(
            prog.contains("other-fake-tool"),
            "as root expected program directly, got: {prog}"
        );
    } else {
        assert!(prog.contains("sudo"), "expected sudo prefix, got: {prog}");
    }
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_success_returns_command_output() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim =
        cfgd_core::test_helpers::ToolShim::install("CFGD_SH_BIN", 0, "hello from shim\n", "");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_BIN").unwrap());
    cmd.args(["arg1"]);
    let out = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "running test",
        "install",
    )
    .expect("run_pkg_cmd_live should succeed with exit 0");
    assert!(out.status.success(), "exit status should be success");
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_install_failure_maps_to_install_failed() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim =
        cfgd_core::test_helpers::ToolShim::install("CFGD_SH_FAIL_BIN", 1, "", "install broke\n");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_FAIL_BIN").unwrap());
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "running test",
        "install",
    )
    .err()
    .expect("expected Err from exit-1 shim");
    assert!(
        matches!(&err, PackageError::InstallFailed { manager, message }
            if manager == "test-mgr" && message.contains("install broke")),
        "expected InstallFailed with stderr, got: {:?}",
        err
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_sudo_refusal_names_the_sudoers_change() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        "CFGD_SH_SUDO_BIN",
        1,
        "",
        "sudo: sorry, user tj is not allowed to execute '/usr/bin/env DEBIAN_FRONTEND=noninteractive apt-get install -y jq' as root on box.\n",
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_SUDO_BIN").unwrap());
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "apt",
        &mut cmd,
        "sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y jq",
        "install",
    )
    .err()
    .expect("expected Err from the sudo-refusal shim");
    let PackageError::InstallFailed { message, .. } = &err else {
        panic!("expected InstallFailed, got: {err:?}");
    };
    assert!(
        message.contains("is not allowed to execute") && message.contains("SETENV"),
        "the message carries sudo's own line and the sudoers change: {message}"
    );
}

#[test]
fn sudo_refusal_hint_is_none_for_an_ordinary_failure() {
    assert_eq!(sudo_refusal_hint("E: Unable to locate package jq\n"), None);
    assert_eq!(
        sudo_refusal_hint("sudo: unable to resolve host box\nE: broken\n"),
        None
    );
    assert!(sudo_refusal_hint("  sudo: a password is required\n").is_some());
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_uninstall_failure_maps_to_uninstall_failed() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        "CFGD_SH_UNINST_BIN",
        2,
        "",
        "uninstall failed\n",
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_UNINST_BIN").unwrap());
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "removing test",
        "uninstall",
    )
    .err()
    .expect("expected Err from exit-2 shim");
    assert!(
        matches!(&err, PackageError::UninstallFailed { manager, .. }
            if manager == "test-mgr"),
        "expected UninstallFailed, got: {:?}",
        err
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_failure_with_no_stderr_includes_exit_code() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim = cfgd_core::test_helpers::ToolShim::install("CFGD_SH_NOOUT_BIN", 42, "", "");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_NOOUT_BIN").unwrap());
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "test label",
        "install",
    )
    .err()
    .expect("expected Err from exit-42 shim");
    assert!(
        matches!(&err, PackageError::InstallFailed { message, .. }
            if message.contains("42")),
        "expected exit code in error message, got: {:?}",
        err
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_install_success_extracts_brew_caveats() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        "CFGD_SH_CAVEAT_BIN",
        0,
        "==> Caveats\nAdd to PATH.\n==> Summary\n",
        "",
    );
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_CAVEAT_BIN").unwrap());
    run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "brew",
        &mut cmd,
        "installing brew package",
        "install",
    )
    .expect("should succeed");
    let drained = notes.take();
    assert_eq!(drained.len(), 1, "expected one caveat, got: {drained:?}");
    assert_eq!(drained[0].tag.as_deref(), Some("brew"));
    assert!(
        drained[0].message.contains("Add to PATH"),
        "expected caveat message, got: {:?}",
        drained[0].message
    );
    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !captured.contains("Post-install notes"),
        "the note travels back to the reconciler; nothing prints here: {captured}"
    );
}

/// Line ownership at its decision point, driven by a REAL shell-out rather than
/// a mock manager: both arms run the same binary through the same entry point,
/// so the only thing that may differ between the two transcripts is whether the
/// window settled a line the reconciler is about to render itself.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn caller_owned_status_suppresses_the_windows_own_line() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let _shim = cfgd_core::test_helpers::ToolShim::install("CFGD_SH_OWNER_BIN", 0, "ok\n", "");
    let bin = std::env::var("CFGD_SH_OWNER_BIN").expect("shim seam is set");
    let notes = NoteSink::default();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(&bin);
    run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "brew",
        &mut cmd,
        "brew install jq",
        "install",
    )
    .expect("shim exits 0");
    let standalone = cfgd_core::test_helpers::captured_text(&buf);
    assert_eq!(
        cfgd_core::test_helpers::settled_status_lines(&standalone).len(),
        1,
        "standalone, the window IS the action's only line: {standalone}"
    );

    let owned_notes = NoteSink::default();
    let (owned_printer, owned_buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut owned_cmd = std::process::Command::new(&bin);
    run_pkg_cmd_live(
        &cx_for(&owned_printer, &owned_notes).caller_owns_status(),
        "brew",
        &mut owned_cmd,
        "brew install jq",
        "install",
    )
    .expect("shim exits 0");
    let owned = cfgd_core::test_helpers::captured_text(&owned_buf);
    assert_eq!(
        cfgd_core::test_helpers::settled_status_lines(&owned).len(),
        0,
        "the caller renders the action's line; the window must settle silently: {owned}"
    );
}

/// The FAILURE arm of the same ownership contract. A failing command is where
/// a window is most tempted to say something of its own — the stderr replay —
/// and the caller's line has not been written yet, so anything emitted here
/// lands above the status it belongs to. The diagnostic rides back in the
/// error instead.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn caller_owned_status_suppresses_the_windows_own_line_on_failure() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        "CFGD_SH_FAIL_OWNER_BIN",
        1,
        "",
        "Error: no available formula\n",
    );
    let bin = std::env::var("CFGD_SH_FAIL_OWNER_BIN").expect("shim seam is set");

    let notes = NoteSink::default();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(&bin);
    let err = match run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "brew",
        &mut cmd,
        "brew install neovim",
        "install",
    ) {
        Err(e) => e,
        Ok(_) => panic!("shim exits 1"),
    };
    let standalone = cfgd_core::test_helpers::captured_text(&buf);
    assert_eq!(
        cfgd_core::test_helpers::settled_status_lines(&standalone).len(),
        1,
        "standalone, the window settles the one failure line: {standalone}"
    );

    let owned_notes = NoteSink::default();
    let (owned_printer, owned_buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut owned_cmd = std::process::Command::new(&bin);
    let owned_err = match run_pkg_cmd_live(
        &cx_for(&owned_printer, &owned_notes).caller_owns_status(),
        "brew",
        &mut owned_cmd,
        "brew install neovim",
        "install",
    ) {
        Err(e) => e,
        Ok(_) => panic!("shim exits 1"),
    };
    let owned = cfgd_core::test_helpers::captured_text(&owned_buf);
    assert_eq!(
        cfgd_core::test_helpers::settled_status_lines(&owned).len(),
        0,
        "the caller renders the failure; the window must settle silently: {owned}"
    );
    assert!(
        owned_err.to_string().contains("no available formula"),
        "the stderr the window did not print must ride back in the error: {owned_err}"
    );
    assert_eq!(
        err.to_string(),
        owned_err.to_string(),
        "ownership decides where the failure RENDERS, never what it says"
    );
}

/// A caller-owned window prints nothing, so every diagnostic has to travel in
/// the value the caller renders. The batch path used to discard the batch error
/// AND each retry error, leaving the reconciler's one line reading
/// `✗ brew install a, b — failed to install: a, b` with the cause erased.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_failed_caller_owned_batch_install_carries_every_cause() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        "CFGD_BATCH_FAIL_BIN",
        1,
        "",
        "Error: no available formula with the name\n",
    );
    let bin = std::env::var("CFGD_BATCH_FAIL_BIN").expect("shim seam is set");

    let notes = NoteSink::default();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let packages = vec!["nope-one".to_string(), "nope-two".to_string()];
    let err = match install_batch_then_per_package(
        &cx_for(&printer, &notes).caller_owns_status(),
        "brew",
        &packages,
        |_| std::process::Command::new(&bin),
    ) {
        Err(e) => e,
        Ok(()) => panic!("every shim invocation exits 1"),
    };

    let message = err.to_string();
    for pkg in &packages {
        assert!(
            message.contains(pkg.as_str()),
            "the error must name each package that failed: {message}"
        );
    }
    assert!(
        message.contains("no available formula with the name"),
        "the underlying cause must survive into the caller's status line: {message}"
    );
    assert!(
        !message.contains('\n'),
        "a status subject may not carry an embedded newline: {message:?}"
    );

    let transcript = cfgd_core::test_helpers::captured_text(&buf);
    assert_eq!(
        cfgd_core::test_helpers::settled_status_lines(&transcript).len(),
        0,
        "the caller still owns the one status line: {transcript}"
    );
    let retry_note = notes
        .take()
        .into_iter()
        .find(|n| n.message.starts_with("batch install failed"))
        .expect("the retry is announced as a note under the action's line");
    assert!(
        retry_note
            .message
            .contains("no available formula with the name"),
        "the retry note must say why the batch failed: {}",
        retry_note.message
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_system_manager_succeeds_with_apt_get_shim() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("apt-get");
    std::fs::write(
        &shim,
        b"#!/bin/sh\necho 'Reading package lists...'\necho 'Done.'\nexit 0\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).unwrap();

    // The env seam (not a PATH shim) is load-bearing here: as an unprivileged
    // user, bootstrap_via_system_manager wraps the call in real `sudo`, whose
    // secure_path would resolve the REAL apt-get — a PATH shim silently turns
    // this test into a live `sudo apt-get install` on CI runners.
    // sudo_cmd_with_seam short-circuits to the shim under any privilege.
    let _seam = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::APT_GET_BIN_ENV,
        shim.to_str().expect("tempdir path is valid UTF-8"),
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_system_manager(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        &TEST_SYSTEM_MEDIATED,
        "snap",
    );
    assert!(result.is_ok(), "expected Ok when apt-get shim exits 0");
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_system_manager_fails_when_all_managers_absent() {
    // Build a minimal PATH dir that contains `sh` (needed by concurrent non-serial
    // tests that use Command::new("sh")) but none of apt-get / dnf / zypper.
    let dir = tempfile::tempdir().unwrap();
    let sh_link = dir.path().join("sh");
    std::os::unix::fs::symlink("/bin/sh", &sh_link).unwrap();
    // Also expose the C runtime tools Printer::run may need (printf, etc.)
    // by symlinking from /bin into the scratch dir.
    for tool in &["printf", "env"] {
        for prefix in &["/bin", "/usr/bin"] {
            let src = std::path::PathBuf::from(prefix).join(tool);
            if src.exists() {
                let _ = std::os::unix::fs::symlink(&src, dir.path().join(tool));
                break;
            }
        }
    }

    // Exclude concurrent spawns for the whole PATH-replacement window: the
    // shim dir holds only this test's fake binaries, so any other test's
    // `Command` lookup would miss its real tool. Declared first so it drops
    // last.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        dir.path().to_str().expect("tempdir path is valid UTF-8"),
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_system_manager(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        &TEST_SYSTEM_MEDIATED,
        "snap",
    );
    assert!(
        result.is_err(),
        "expected BootstrapFailed when no package manager is available"
    );
    let err_str = result.unwrap_err().to_string();
    for offered in ["apt", "dnf", "zypper"] {
        assert!(
            err_str.contains(offered),
            "the sentence names every mediator this manager offers, {offered} included: {err_str}"
        );
    }
    // snap declares no FreeBSD port, so `pkg` was never tried and naming it
    // would send the reader after a failure that never happened.
    assert!(
        !err_str.contains("pkg"),
        "the sentence names no arm this manager declines: {err_str}"
    );
}

/// A set `CFGD_BREW_BIN` is the whole answer, missing file included: a seam
/// that fell back to the host when its file is absent could never say this host
/// has no brew, and three cascade pins depend on being able to say exactly that.
///
/// The fall-through half is asked of a probe `PATH` carrying a `brew`, so the
/// two answers differ by the seam alone: read off a brew-free host, a seam that
/// wrongly fell through would answer `false` for the host's own reason and the
/// pin would pass on a defect. `ProbePath` plants a Unix executable, so that
/// half asks only where one can be planted; the seam's own answer is the same
/// question on every platform and is asked on all of them.
#[test]
#[serial_test::serial]
fn a_set_brew_seam_answers_alone() {
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _memo = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    #[cfg(unix)]
    let _probe = cfgd_core::test_helpers::ProbePath::containing(&["brew"]);

    let seam = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::BREW_BIN_ENV,
        "/nonexistent/cfgd-no-brew-on-this-host",
    );
    assert!(
        !brew_available(),
        "a seam naming no file says this host has no brew, whatever PATH carries"
    );
    drop(seam);

    #[cfg(unix)]
    {
        let _unset = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
        assert!(
            brew_available(),
            "with no seam the question falls through to the host, which is carrying a brew"
        );
    }
}

/// Every system arm seamed to a path holding nothing, so no arm can run and
/// `bootstrap_via_system_manager` reaches its own failure sentence. The seams
/// answer authoritatively, so the host's own apt/dnf/zypper/pkg are never
/// spawned.
#[cfg(unix)]
fn refusal_with_no_system_tool(arms: &MediatedArms, manager_name: &str) -> String {
    let held: Vec<_> = [
        ("apt-get", crate::seams::APT_GET_BIN_ENV),
        ("dnf", crate::seams::DNF_BIN_ENV),
        ("zypper", crate::seams::ZYPPER_BIN_ENV),
        ("pkg", crate::seams::PKG_BIN_ENV),
    ]
    .iter()
    .map(|(tool, var)| {
        // The guard takes a `&'static str`, so the name is spelled out and
        // checked against the composer rather than derived at the call site.
        assert_eq!(
            &super::tool_seam_var(tool),
            var,
            "the seam this pin sets is the one the arm reads"
        );
        cfgd_core::test_helpers::EnvVarGuard::set(var, "/nonexistent/cfgd-no-system-tool")
    })
    .collect();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let err = bootstrap_via_system_manager(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        arms,
        manager_name,
    )
    .expect_err("no arm could run, so the bootstrap fails");
    drop(held);
    err.to_string()
}

/// The other direction of the same sentence: a manager that DOES declare a
/// FreeBSD port has `pkg` named among its arms, so the omission above is read
/// off the manager rather than written into the wording. Asserted on the
/// rendered error rather than on the composer, the sentence a reader gets being
/// what the pin is for.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn the_failure_sentence_names_the_pkg_arm_of_a_manager_that_declares_a_port() {
    let ported = MediatedArms {
        brew: None,
        arms: &[
            ("apt", &["golang"]),
            ("dnf", &["golang"]),
            ("zypper", &["golang"]),
            ("pkg", &["lang/go"]),
        ],
    };
    let err = refusal_with_no_system_tool(&ported, "go");
    for offered in ["apt", "dnf", "zypper", "pkg"] {
        assert!(
            err.contains(offered),
            "the sentence names every mediator this manager offers, {offered} included: {err}"
        );
    }

    let armless = refusal_with_no_system_tool(
        &MediatedArms {
            brew: None,
            arms: &[],
        },
        "go",
    );
    assert!(
        armless.contains("names no mediator to install it"),
        "a manager offering no arm at all says its own table is empty, not the host's: {armless}"
    );
    assert!(
        !armless.contains(" via "),
        "a manager offering no arm composes no sentence to trail off: {armless}"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_brew_then_system_succeeds_via_brew_shim() {
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        crate::seams::BREW_BIN_ENV,
        0,
        "==> Installing ripgrep\n",
        "",
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    );
    assert!(
        result.expect("should succeed via brew"),
        "expected true when brew install exits 0"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_brew_then_system_falls_back_when_brew_fails_and_no_system_manager() {
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        crate::seams::BREW_BIN_ENV,
        1,
        "",
        "brew install failed\n",
    );

    // Minimal PATH: contains sh (needed by concurrent tests) but not apt-get / dnf.
    let dir = tempfile::tempdir().unwrap();
    let sh_link = dir.path().join("sh");
    std::os::unix::fs::symlink("/bin/sh", &sh_link).unwrap();

    // Exclude concurrent spawns for the whole PATH-replacement window: the
    // shim dir holds only this test's fake binaries, so any other test's
    // `Command` lookup would miss its real tool. Declared first so it drops
    // last.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    // CFGD_BREW_BIN is already set by ToolShim — brew_available() finds the shim
    // via the env var before consulting PATH, so the brew path is intact.
    let _path_env = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        dir.path().to_str().expect("tempdir path is valid UTF-8"),
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    );
    assert!(
        !result.expect("no error when both paths simply unavailable"),
        "expected false when brew fails and no system manager present"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_unknown_error_kind_maps_to_install_failed() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim =
        cfgd_core::test_helpers::ToolShim::install("CFGD_SH_UPDATE_BIN", 1, "", "update broke\n");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_UPDATE_BIN").unwrap());
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "updating",
        "update",
    )
    .err()
    .expect("expected Err from exit-1 shim");
    assert!(
        matches!(&err, PackageError::InstallFailed { manager, .. }
            if manager == "test-mgr"),
        "unknown error_kind should map to InstallFailed, got: {:?}",
        err
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_system_manager_continues_on_nonzero_exit_then_fails() {
    use std::os::unix::fs::PermissionsExt;
    // apt-get shim exits 1 — function should try the next manager, then fail.
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("apt-get");
    std::fs::write(&shim, b"#!/bin/sh\nexit 1\n").unwrap();
    let mut perms = std::fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).unwrap();

    // Exclude concurrent spawns for the whole PATH-replacement window: the
    // shim dir holds only this test's fake binaries, so any other test's
    // `Command` lookup would miss its real tool. Declared first so it drops
    // last.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        dir.path().to_str().expect("tempdir path is valid UTF-8"),
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_system_manager(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        &TEST_SYSTEM_MEDIATED,
        "snap",
    );
    assert!(
        result.is_err(),
        "expected BootstrapFailed when apt-get exits 1 and dnf/zypper absent"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_brew_then_system_uses_apt_get_fallback_when_brew_absent() {
    use std::os::unix::fs::PermissionsExt;
    // No CFGD_BREW_BIN set; brew not on PATH. apt-get shim succeeds.
    // CFGD_APT_GET_BIN routes sudo_cmd_with_seam directly at the shim so the
    // test does not require `sudo` on PATH (the CI runner is non-root).
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("apt-get");
    std::fs::write(&shim, b"#!/bin/sh\necho 'installed via apt-get'\nexit 0\n").unwrap();
    let mut perms = std::fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).unwrap();

    // Also expose sh for Printer::run.
    let sh_link = dir.path().join("sh");
    std::os::unix::fs::symlink("/bin/sh", &sh_link).unwrap();

    // Exclude concurrent spawns for the whole PATH-replacement window: the
    // shim dir holds only this test's fake binaries, so any other test's
    // `Command` lookup would miss its real tool. Declared first so it drops
    // last.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        dir.path().to_str().expect("tempdir path is valid UTF-8"),
    );
    let _brew_env = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let _apt_env = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::APT_GET_BIN_ENV,
        shim.to_str().expect("tempdir path is valid UTF-8"),
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    );
    assert!(
        result.expect("apt-get fallback should succeed"),
        "expected true when apt-get shim exits 0"
    );
}

#[test]
#[serial_test::serial]
fn resolve_tool_with_fallbacks_uses_path_when_command_available() {
    // "sh" is always on PATH; the env seam must not be set so command_available
    // is tried and returns the plain name.
    let prev = std::env::var_os("CFGD_SH_BIN");
    // SAFETY: serial.
    unsafe {
        std::env::remove_var("CFGD_SH_BIN");
    }
    let resolved = resolve_tool_with_fallbacks("sh", &[]);
    // SAFETY: serial.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("CFGD_SH_BIN", v),
            None => std::env::remove_var("CFGD_SH_BIN"),
        }
    }
    // The resolver now returns the FULL resolved path (not the bare name) so a
    // Windows script shim (.cmd/.ps1) can be launched correctly downstream.
    let resolved = resolved.expect("sh resolves when on PATH");
    assert!(
        resolved.is_file(),
        "expected a real resolved path for 'sh', got {resolved:?}"
    );
    // Stem, not file_name: on Windows the resolved binary is `sh.exe`, so its
    // file_name is `sh.exe` while its stem is `sh` on every platform.
    assert_eq!(
        resolved.file_stem().and_then(|f| f.to_str()),
        Some("sh"),
        "resolved path must be the sh binary, got {resolved:?}"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_query_returns_output_even_on_nonzero_exit() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    // A query command (e.g. scoop `list`) may exit non-zero for a benign empty
    // result; run_pkg_query returns the captured output instead of erroring, so the
    // caller can parse stdout. Only spawn/timeout failures become CommandFailed.
    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", "echo listed-output; exit 1"]);
    let out = run_pkg_query("test-mgr", &mut cmd).expect("non-zero exit must NOT error");
    assert!(
        !out.status.success(),
        "the command really did exit non-zero"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "listed-output");
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_query_maps_spawn_error_to_command_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let mut cmd = std::process::Command::new("/nonexistent/binary/cfgd-query-xyz");
    let err = run_pkg_query("test-mgr", &mut cmd).expect_err("spawn error must surface");
    assert!(matches!(&err, PackageError::CommandFailed { manager, .. } if manager == "test-mgr"));
}

// windows_pkg_argv: the pure Windows shim-invocation decision, unit-tested off
// Windows (a `.ps1` shim runs via `powershell -File`, a `.cmd`/`.bat` via `cmd /c`,
// a real `.exe` directly, and an unresolved tool falls back to the bare name).
#[test]
fn windows_pkg_argv_ps1_shim_runs_via_powershell_file() {
    let argv = windows_pkg_argv(
        "scoop",
        Some(std::path::Path::new("C:/Users/x/scoop/shims/scoop.ps1")),
    );
    assert_eq!(
        argv,
        vec![
            "powershell".to_string(),
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            "C:/Users/x/scoop/shims/scoop.ps1".into(),
        ]
    );
}

/// The shim path never sits first after `/c`, where cmd.exe's own quote rule
/// would strip the quotes Rust puts around `C:\Program Files (x86)\scoop.cmd`
/// and run `C:\Program`.
#[test]
fn windows_pkg_argv_cmd_shim_runs_via_cmd_slash_c() {
    let argv = windows_pkg_argv("npm", Some(std::path::Path::new("C:/Program/npm.cmd")));
    assert_eq!(
        argv,
        vec![
            "cmd".to_string(),
            "/c".into(),
            "call".into(),
            "C:/Program/npm.cmd".into()
        ]
    );
    let bat = windows_pkg_argv("tool", Some(std::path::Path::new("C:/bin/tool.bat")));
    assert_eq!(
        bat,
        vec![
            "cmd".to_string(),
            "/c".into(),
            "call".into(),
            "C:/bin/tool.bat".into()
        ]
    );
}

#[test]
fn windows_pkg_argv_exe_runs_directly() {
    let argv = windows_pkg_argv(
        "choco",
        Some(std::path::Path::new("C:/ProgramData/choco.exe")),
    );
    assert_eq!(argv, vec!["C:/ProgramData/choco.exe".to_string()]);
    // Unix binaries (no extension) also run directly by their resolved path.
    let unix = windows_pkg_argv("scoop", Some(std::path::Path::new("/usr/local/bin/scoop")));
    assert_eq!(unix, vec!["/usr/local/bin/scoop".to_string()]);
}

#[test]
fn windows_pkg_argv_unresolved_falls_back_to_bare_name() {
    assert_eq!(
        windows_pkg_argv("scoop", None),
        vec!["scoop".to_string()],
        "an unresolved tool keeps the bare name so the normal not-found error surfaces"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn run_pkg_cmd_live_spawn_error_maps_to_command_failed() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let notes = NoteSink::default();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut cmd = std::process::Command::new("/nonexistent/binary/cfgd-test-path-xyz");
    let err = run_pkg_cmd_live(
        &cx_for(&printer, &notes),
        "test-mgr",
        &mut cmd,
        "spawn test",
        "install",
    )
    .err()
    .expect("expected Err when binary does not exist");
    assert!(
        matches!(&err, PackageError::CommandFailed { manager, .. }
            if manager == "test-mgr"),
        "expected CommandFailed on spawn error, got: {:?}",
        err
    );
}

// bootstrap_via_shell_script: thin wrapper around `sh -c <script>` with
// BootstrapFailed mapping. Exit-0 returns Ok; non-zero surfaces error with
// `<manager> install script failed` so consumers see the right context.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_shell_script_returns_ok_when_exit_zero() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    bootstrap_via_shell_script(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        "Installing test",
        "exit 0",
    )
    .expect("exit 0 → Ok");
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn bootstrap_via_shell_script_returns_err_when_exit_nonzero() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let err = bootstrap_via_shell_script(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        "Installing test",
        "exit 7",
    )
    .expect_err("non-zero exit must surface BootstrapFailed");
    let msg = err.to_string();
    assert!(
        msg.contains("test-mgr"),
        "error must surface manager name: {msg}"
    );
}

/// A stand-in manager's mediated arms for the cascade helpers: a brew formula,
/// the Linux package names, and a FreeBSD port origin.
#[cfg(unix)]
const TEST_MEDIATED: MediatedArms = MediatedArms {
    brew: Some("ripgrep"),
    arms: &[
        ("apt", &["ripgrep"]),
        ("dnf", &["ripgrep"]),
        ("pkg", &["textproc/ripgrep"]),
    ],
};

/// A manager with no brew arm and no FreeBSD port — snap's real shape.
#[cfg(unix)]
const TEST_SYSTEM_MEDIATED: MediatedArms = MediatedArms {
    brew: None,
    arms: &[
        ("apt", &["snapd"]),
        ("dnf", &["snapd"]),
        ("zypper", &["snapd"]),
        ("pkg", &[]),
    ],
};

/// The apt shim reaches the cascade through `sudo_cmd_with_seam`'s
/// `CFGD_APT_GET_BIN` seam rather than through `PATH`, so an unprivileged test
/// never routes a real `sudo apt-get install` at the host.
#[cfg(unix)]
fn apt_get_shim() -> cfgd_core::test_helpers::ToolShim {
    cfgd_core::test_helpers::ToolShim::install(
        crate::seams::APT_GET_BIN_ENV,
        0,
        "apt-get: done\n",
        "",
    )
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_provision_planned_via_apt_never_reaches_brew_even_when_brew_is_available() {
    let brew =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "brew ran\n", "");
    let apt = apt_get_shim();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let installed = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("apt"),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    )
    .expect("the planned apt arm exits 0");

    assert!(installed, "the planned method installed the manager");
    assert_eq!(
        brew.invocation_count(),
        0,
        "the plan said apt; brew must not run even though it is available: {}",
        brew.argv_log()
    );
    assert!(
        apt.argv_log().starts_with("install -y ")
            && apt.argv_log().trim_end().ends_with(" ripgrep"), // tail-check-ok: newline only
        "the apt arm ran the install: {}",
        apt.argv_log()
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_provision_planned_via_a_vanished_mediator_fails_naming_it_instead_of_substituting() {
    let brew =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "brew ran\n", "");
    // No apt-get: neither on PATH nor behind the seam, which is exactly the
    // "the mediator went away between plan and apply" shape.
    let _no_apt = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::APT_GET_BIN_ENV);
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("sh")).unwrap();
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path_env = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        dir.path().to_str().expect("tempdir path is valid UTF-8"),
    );

    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let err = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("apt"),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    )
    .expect_err("a planned method that cannot run fails the provision");

    let msg = err.to_string();
    assert!(
        msg.contains("apt") && msg.contains("test-mgr"),
        "the error names the planned method and the manager: {msg}"
    );
    assert_eq!(
        brew.invocation_count(),
        0,
        "an unavailable planned method is never substituted: {}",
        brew.argv_log()
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_planned_method_that_fails_is_reported_as_that_method_failing() {
    let _no_brew = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let apt = cfgd_core::test_helpers::ToolShim::install(
        crate::seams::APT_GET_BIN_ENV,
        100,
        "",
        "E: Unable to locate package ripgrep\n",
    );
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("apt"),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    )
    .expect_err("a failed planned method ends the provision");

    let msg = err.to_string();
    assert!(
        msg.contains("apt could not install test-mgr"),
        "the error names the planned method: {msg}"
    );
    assert!(
        msg.contains("Unable to locate package"),
        "the abandoned step's diagnostic survives in the error: {msg}"
    );
    assert_eq!(apt.invocation_count(), 1, "exactly one arm ran");
}

/// A method naming no arm of this cascade belongs to the CALLER's own fallback
/// (npm's `nvm`, pipx's `pip`), so the cascade declines without probing —
/// brew must not run ahead of the arm the plan actually named.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_provision_planned_via_a_managers_own_fallback_skips_the_shared_cascade_entirely() {
    let brew =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "brew ran\n", "");
    let apt = apt_get_shim();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let installed = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("nvm"),
        "npm",
        &TEST_MEDIATED,
        "nvm",
    )
    .expect("declining is not an error");

    assert!(!installed, "the cascade defers to the caller's own arm");
    assert_eq!(
        brew.invocation_count(),
        0,
        "brew never probed: {}",
        brew.argv_log()
    );
    assert_eq!(
        apt.invocation_count(),
        0,
        "apt never probed: {}",
        apt.argv_log()
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn an_unplanned_bootstrap_still_cascades_brew_then_system() {
    let brew = cfgd_core::test_helpers::ToolShim::install(
        crate::seams::BREW_BIN_ENV,
        1,
        "",
        "Error: No available formula\n",
    );
    let apt = apt_get_shim();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let installed = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    )
    .expect("the apt fallback exits 0");

    assert!(installed, "the cascade fell through to apt");
    assert_eq!(brew.invocation_count(), 1, "brew was tried first");
    assert_eq!(apt.invocation_count(), 1, "apt finished the job");
}

/// The registry dirs a `Command` would carry, as `(key, value)` pairs — the
/// only way to observe what [`hand_child_bootstrapped_path`] decided without
/// spawning anything.
fn child_path_env(cmd: &Command) -> Option<String> {
    cmd.get_envs().find_map(|(key, value)| {
        (key.eq_ignore_ascii_case("PATH"))
            .then(|| value.unwrap_or_default().to_string_lossy().into_owned())
    })
}

#[test]
#[serial_test::serial]
fn a_package_manager_child_inherits_the_dirs_bootstrapped_this_run() {
    // The assert below reads the process PATH and counts its entries;
    // `serial` excludes only other serial tests, and the non-serial majority
    // is what empties PATH out from under a read like this.
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let _registry = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let dir = tempfile::tempdir().unwrap();
    let registered = cfgd_core::to_posix_string(dir.path());
    cfgd_core::register_bootstrapped_path_dirs(std::slice::from_ref(&registered));

    let mut cmd = Command::new("npm");
    hand_child_bootstrapped_path(&mut cmd);

    let path = child_path_env(&cmd).expect("a registered dir must reach the child");
    assert_eq!(
        std::env::split_paths(&path).next(),
        Some(std::path::PathBuf::from(&registered)),
        "the bootstrapped dir leads, so a freshly installed binary wins: {path}"
    );
    assert!(
        std::env::split_paths(&path).count() > 1,
        "the process PATH is kept behind it, not replaced: {path}"
    );
}

#[test]
#[serial_test::serial]
fn a_path_the_command_builder_already_chose_is_left_alone() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let _registry = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let dir = tempfile::tempdir().unwrap();
    cfgd_core::register_bootstrapped_path_dirs(&[cfgd_core::to_posix_string(dir.path())]);

    // brew_cmd's augmented PATH is the real instance of this: a deliberate
    // override made with more context than pkg_run has.
    let mut cmd = Command::new("brew");
    cmd.env("PATH", "/opt/homebrew/bin");
    hand_child_bootstrapped_path(&mut cmd);

    assert_eq!(
        child_path_env(&cmd).as_deref(),
        Some("/opt/homebrew/bin"),
        "a builder-set PATH must survive pkg_run untouched"
    );
}

#[test]
#[serial_test::serial]
fn a_run_that_bootstrapped_nothing_sets_no_path_at_all() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let _registry = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let mut cmd = Command::new("apt-get");
    hand_child_bootstrapped_path(&mut cmd);
    assert_eq!(
        child_path_env(&cmd),
        None,
        "with nothing registered the child's environment is not touched"
    );
}

/// The cascade declines toward the caller's DECLARED fallback arm and nothing
/// else. A method that is neither an arm here nor that string is a provision
/// nothing can run, so it fails naming itself rather than being answered by
/// whatever the caller happens to try next — the silent substitution this
/// whole binding path exists to remove.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_planned_method_neither_this_cascade_nor_the_caller_can_run_fails_instead_of_deferring() {
    let brew =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "brew ran\n", "");
    let apt = apt_get_shim();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // zypper is a real system manager, and is NOT an arm of the brew cascade.
    let err = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("zypper"),
        "npm",
        &TEST_MEDIATED,
        "nvm",
    )
    .expect_err("a method this cascade cannot run must not be deferred to the nvm arm");

    let msg = err.to_string();
    assert!(
        msg.contains("zypper") && msg.contains("npm"),
        "the error names the planned method and the manager: {msg}"
    );
    assert_eq!(
        brew.invocation_count(),
        0,
        "brew never ran: {}",
        brew.argv_log()
    );
    assert_eq!(
        apt.invocation_count(),
        0,
        "apt never ran: {}",
        apt.argv_log()
    );
}

/// `run_pkg_cmd` and `run_pkg_query` spawn a manager's own queries — npm's
/// `npm config get prefix` runs before every install through `run_pkg_query`.
/// A resolved full-path npm still shells out to `node` via its shebang, so a
/// query left un-augmented fails with exit 127 one call ahead of the install
/// that was fixed, and the caller reads that as "no prefix configured".
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn every_package_manager_spawn_wrapper_hands_the_child_the_bootstrapped_dirs() {
    use std::os::unix::fs::PermissionsExt;
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let _registry = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();

    // A probe that answers with the PATH it was handed, so each wrapper's
    // child reports what it could actually resolve through.
    let dir = tempfile::tempdir().unwrap();
    let probe = dir.path().join("echo-path");
    std::fs::write(&probe, "#!/bin/sh\nprintf '%s' \"$PATH\"\n").unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let registered = cfgd_core::to_posix_string(dir.path());
    cfgd_core::register_bootstrapped_path_dirs(std::slice::from_ref(&registered));

    let leads = |stdout: &[u8], wrapper: &str| {
        let path = String::from_utf8_lossy(stdout).into_owned();
        assert_eq!(
            std::env::split_paths(&path).next(),
            Some(std::path::PathBuf::from(&registered)),
            "{wrapper} must hand its child the bootstrapped dir first: {path}"
        );
    };

    let out =
        run_pkg_cmd("test-mgr", &mut Command::new(&probe), "list").expect("the probe exits 0");
    leads(&out.stdout, "run_pkg_cmd");

    let out = run_pkg_query("test-mgr", &mut Command::new(&probe)).expect("the probe exits 0");
    leads(&out.stdout, "run_pkg_query");

    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let notes = NoteSink::default();
    let out = pkg_run(
        &cx_for(&printer, &notes),
        &mut Command::new(&probe),
        "probing",
    )
    .expect("the probe exits 0");
    leads(out.stdout.as_bytes(), "pkg_run");
}

/// The demo's `cargo install stylua` failure: forty lines of download progress,
/// then the one sentence that says why.
fn cargo_style_stderr() -> String {
    let mut lines = vec!["Updating crates.io index".to_string()];
    lines.extend((0..40).map(|i| format!("Downloaded crate-{i} v1.0.0")));
    lines.push("error: feature `edition2024` is required".to_string());
    lines.join("\n")
}

#[test]
fn a_failed_commands_reason_is_bounded_and_keeps_the_diagnosis() {
    let reason = command_failure_reason(&test_cmd_output("", &cargo_style_stderr()));
    let lines: Vec<&str> = reason.lines().collect();
    assert!(
        lines.len() <= 5,
        "a manager's stderr reaches one action row; it may not be 42 lines of it: {reason:?}"
    );
    assert!(
        reason.ends_with("error: feature `edition2024` is required"),
        "cargo, npm, pip and brew all put the diagnosis last: {reason:?}"
    );
    assert!(
        !reason.contains("Downloaded crate-0 "),
        "the progress the reader does not need must be elided: {reason:?}"
    );
    assert!(
        !reason.contains(" — "),
        "the row's subject/detail separator may not double as the glue between \
         a child's own lines: {reason:?}"
    );
}

#[test]
fn command_failure_reason_is_the_only_place_a_managers_stderr_becomes_a_message() {
    // Every line under `packages/` mentioning a captured stderr, and what it is
    // allowed to be: a `Command` builder, a PARSE that selects specific lines,
    // or the one bounded fold. Anything else is a new unbounded dump in a row.
    let hatched = [
        ("Stdio::null()", "stdio configuration, nothing captured"),
        (
            "output.stdout, output.stderr",
            "extract_caveat_bodies parses the combined capture; each note it \
             selects is one line",
        ),
        (
            "output.shown(&output.stderr).lines()",
            "the generic caveat arm, same parse by line",
        ),
        (
            "captured_output_detail(",
            "the ONE bounded fold from a captured child's output to a rendered slot",
        ),
        (
            "sudo_refusal_hint(",
            "a classifier inside command_failure_reason: matches sudo's refusal lines and renders a fixed hint in place of the text",
        ),
        (
            "refresh_error(manager, &output.stderr, command_failure_reason(output))",
            "a classifier: picks the error variant, the text is the bounded fold's",
        ),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/packages");
    let mut offenders: Vec<String> = Vec::new();
    for path in cfgd_core::test_helpers::rust_sources_under(&root) {
        if cfgd_core::test_helpers::is_test_source(&path) {
            continue;
        }
        let body = cfgd_core::test_helpers::production_slice_of(&path);
        for (n, line) in body.lines().enumerate() {
            if !line.contains(".stderr") {
                continue;
            }
            if hatched.iter().any(|(shape, _)| line.contains(shape)) {
                continue;
            }
            offenders.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "a package manager's captured stderr reaches a rendered slot only through \
         `command_failure_reason`, which bounds it; hatch a parse in this test's \
         table with its reason:\n{}",
        offenders.join("\n")
    );
}

/// Every banner shape a manager in this crate prints yields its dotted
/// version and nothing else: the prefix (`v`, `go`), the trailing punctuation
/// and the words around it are not the fact.
#[test]
fn parse_tool_version_reads_every_managers_banner_shape() {
    for (banner, expected) in [
        ("Homebrew 4.6.3", Some("4.6.3")),
        (
            "Homebrew 4.6.3\nHomebrew/homebrew-core (git revision abc)",
            Some("4.6.3"),
        ),
        ("11.4.2", Some("11.4.2")),
        ("go version go1.24.1 linux/amd64", Some("1.24.1")),
        ("v1.8.1911", Some("1.8.1911")),
        ("apt 2.8.3 (amd64)", Some("2.8.3")),
        ("apk-tools 2.14.4, compiled for x86_64.", Some("2.14.4")),
        ("nix (Nix) 2.24.9", Some("2.24.9")),
        ("cargo 1.89.0 (c24e10642 2025-06-23)", Some("1.89.0")),
        ("pipx 1.7.1", Some("1.7.1")),
        ("snap    2.70\nsnapd   2.70", Some("2.70")),
        ("Flatpak 1.16.0", Some("1.16.0")),
        (
            "Current Scoop version:\nv0.5.2 - Released at 2024-10-30",
            Some("0.5.2"),
        ),
        ("Chocolatey v2.4.3", Some("2.4.3")),
        ("usage: nothing here", None),
        ("", None),
    ] {
        assert_eq!(
            super::parse_tool_version(banner).as_deref(),
            expected,
            "banner: {banner:?}"
        );
    }
}

/// A probe that spawns on its own (`tool_version_from`, and through it every
/// provision's settled version) hands the child the directories this run
/// bootstrapped, exactly as `pkg_run` does: a manager's `--version` shells out
/// to siblings its shim finds through the PATH it inherits, and the one cfgd
/// started with cannot name a prefix that did not exist then.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_version_probe_reaches_a_sibling_the_manager_shim_finds_through_the_bootstrapped_dirs() {
    use std::os::unix::fs::PermissionsExt;
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let _registry = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    write("sibling", "#!/bin/sh\necho 'Sibling 1.2.3'\n");
    let shim = write("mgr", "#!/bin/sh\nexec sibling --version\n");
    cfgd_core::register_bootstrapped_path_dirs(&[cfgd_core::to_posix_string(dir.path())]);

    assert_eq!(
        tool_version_from(&mut Command::new(&shim)).as_deref(),
        Some("1.2.3"),
        "the shim's sibling resolves only through the dirs this run bootstrapped"
    );
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn upgrade_each_spawns_the_built_command_once_per_held_package() {
    let _path = cfgd_core::test_helpers::path_env_mutation_guard();
    let notes = NoteSink::default();
    let _shim = cfgd_core::test_helpers::ToolShim::install("CFGD_SH_UPGRADE_BIN", 0, "", "");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    upgrade_each(
        &cx_for(&printer, &notes),
        "test-mgr",
        &["ripgrep".to_string(), "fd".to_string()],
        "test-mgr upgrade",
        |pkg| {
            let mut cmd = std::process::Command::new(std::env::var("CFGD_SH_UPGRADE_BIN").unwrap());
            cmd.arg(pkg);
            cmd
        },
    )
    .expect("upgrade_each must spawn every held package and succeed");
    let argv = _shim.argv_log();
    assert!(argv.contains("ripgrep"), "argv must name ripgrep: {argv}");
    assert!(argv.contains("fd"), "argv must name fd: {argv}");
}

/// The `pkg` arm installs the PORT ORIGIN, not the Linux package name: a
/// FreeBSD host resolving `ripgrep` and one resolving `textproc/ripgrep` are
/// not asking the ports tree the same question.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_provision_planned_via_pkg_installs_the_port_origin() {
    let brew =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "brew ran\n", "");
    let pkg =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::PKG_BIN_ENV, 0, "pkg: done\n", "");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let installed = bootstrap_via_brew_then_system(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("pkg"),
        "test-mgr",
        &TEST_MEDIATED,
        "test-mgr-own-arm",
    )
    .expect("the planned pkg arm exits 0");

    assert!(installed, "the planned method installed the manager");
    assert!(
        pkg.argv_log().contains("install -y textproc/ripgrep"),
        "the pkg arm installs the port origin: {}",
        pkg.argv_log()
    );
    assert_eq!(
        brew.invocation_count(),
        0,
        "the plan said pkg; brew must not run even though it is available: {}",
        brew.argv_log()
    );
}

/// An empty `pkg` list is how a manager declines the FreeBSD arm. Declining is
/// not "install the Linux names through pkg": those names resolve to different
/// ports or to nothing at all.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_manager_with_no_freebsd_port_never_reaches_the_pkg_arm() {
    let pkg =
        cfgd_core::test_helpers::ToolShim::install(crate::seams::PKG_BIN_ENV, 0, "pkg: done\n", "");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = bootstrap_via_system_manager(
        &cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("pkg"),
        &TEST_SYSTEM_MEDIATED,
        "snap",
    )
    .expect_err("a manager with no port must not be installed through pkg");

    let msg = err.to_string();
    assert!(
        msg.contains("pkg") && msg.contains("snap"),
        "the error names the planned method and the manager: {msg}"
    );
    assert_eq!(
        pkg.invocation_count(),
        0,
        "pkg never ran: {}",
        pkg.argv_log()
    );
}

/// The name a `*_cmd*` function declaration on this CODE line declares, if it
/// declares one.
fn command_factory_name(code: &str) -> Option<String> {
    declared_fn_name(code).filter(|name| name.contains("_cmd"))
}

/// The `*_cmd*` factories in one source whose body reads a `CFGD_<NAME>_BIN`
/// seam with no `// seam-read-ok:` hatch above them, as `(name, 1-based line)`.
///
/// Split out from the walk so the three shapes a tell arrives in (inside a
/// literal, inside a comment, and as real code after a statement) can be fed
/// to it directly.
fn unhatched_seam_reading_factories(src: &str) -> Vec<(String, usize)> {
    const TELLS: [&str; 4] = [
        "tool_override(",
        "std::env::var(",
        "tool_seam_var(",
        "tool_cmd(",
    ];
    let lines: Vec<&str> = src.lines().collect();
    let code: Vec<String> = lines.iter().map(|l| code_of(l)).collect();
    let mut offenders = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(name) = command_factory_name(&code[i]) else {
            continue;
        };
        // The whole comment block above the head, so a reason too long for one
        // line still hatches the factory it was written for.
        let hatched = cfgd_core::test_helpers::carries_hatch(line, "// seam-read-ok:")
            || lines[..i]
                .iter()
                .rev()
                .take_while(|l| l.trim_start().starts_with("//"))
                .any(|l| cfgd_core::test_helpers::carries_hatch(l, "// seam-read-ok:"));
        if hatched {
            continue;
        }
        let mut depth = 0i32;
        let mut opened = false;
        for body_code in &code[i..] {
            depth += body_code.matches('{').count() as i32;
            depth -= body_code.matches('}').count() as i32;
            opened |= depth > 0;
            if TELLS.iter().any(|t| body_code.contains(t)) {
                offenders.push((name.clone(), i + 1));
                break;
            }
            if opened && depth <= 0 {
                break;
            }
        }
    }
    offenders
}

/// The hand-rolled `CFGD_<NAME>_BIN` reads in one source whose seam does NOT
/// answer alone, as `(name, 1-based line)`.
///
/// A resolver that cannot use [`resolve_tool_with_fallbacks`] reads the seam
/// itself, and the shape that read has to take is an unconditional answer: one
/// block, no branch inside it, a `return`. The shape that broke `find_npm` is
/// the opposite one — a `p.is_file()` test inside the block, so a seam naming
/// an absent file fell through to `$PATH` and to whatever `~/.nvm` the host
/// holds, and no test could say "this host has no npm".
///
/// The population is the seam reads that OPEN a block of their own. A read
/// whose answer is the whole expression (`std::env::var(..).is_ok()` inside a
/// larger condition) has nothing to fall through to.
fn seam_reads_that_fall_through(src: &str) -> Vec<(String, usize)> {
    let lines: Vec<&str> = src.lines().collect();
    let code: Vec<String> = lines.iter().map(|l| code_of(l)).collect();
    let mut offenders = Vec::new();
    for (i, line_code) in code.iter().enumerate() {
        let reads_a_seam = reads_a_seam_variable(line_code)
            && (line_code.contains("tool_seam_var(") || line_code.contains("_BIN_ENV"));
        if !reads_a_seam || !line_code.trim_end().ends_with('{') {
            continue;
        }
        let owner = enclosing_fn_name(&code, i).unwrap_or_else(|| "<unknown>".to_string());
        let mut depth = 0i32;
        let mut branched = false;
        let mut returns = false;
        for (j, body) in code.iter().enumerate().skip(i) {
            let opens = body.matches('{').count() as i32;
            let closes = body.matches('}').count() as i32;
            if j > i && depth > 0 && opens > 0 && opens_a_branch(body) {
                branched = true;
            }
            if j > i && depth > 0 && body.contains("return ") {
                returns = true;
            }
            depth += opens - closes;
            if depth <= 0 {
                break;
            }
        }
        if branched || !returns {
            offenders.push((owner, i + 1));
        }
    }
    offenders
}

/// Whether this CODE line reads a variable: through `cfgd_core::tool_override`,
/// the one reader of a `CFGD_<NAME>_BIN` seam, or a raw `std::env::var`.
fn reads_a_seam_variable(code: &str) -> bool {
    code.contains("tool_override(") || code.contains("std::env::var(")
}

/// Whether this CODE line opens a BRANCH rather than some other block.
///
/// A closure body inside a seam's block is not a second way out of it: what
/// makes a seam read fall through is a CONDITION, so the tell is the keyword
/// that opens one rather than the brace itself.
fn opens_a_branch(code: &str) -> bool {
    code.replace(['(', ')', '{', '}', '|', ','], " ")
        .split_whitespace()
        .any(|word| matches!(word, "if" | "else" | "match" | "while" | "for" | "loop"))
}

/// The name of the `fn` whose declaration most recently preceded line `at`.
fn enclosing_fn_name(code: &[String], at: usize) -> Option<String> {
    code[..=at].iter().rev().find_map(|line| {
        let (_, rest) = line.split_once("fn ")?;
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        (!name.is_empty() && rest[name.len()..].starts_with('(')).then_some(name)
    })
}

/// A manager's command factory spawns the path its resolver chose.
///
/// A factory reading `CFGD_<NAME>_BIN` for itself judges the seam under a
/// weaker standard than the resolver already did, so it can spawn a path the
/// resolver declined while the run reports the tool the resolver picked. The
/// two factories that are their own resolver carry the hatch and say why.
#[test]
fn every_manager_command_factory_spawns_the_path_its_resolver_chose() {
    // This crate's own manifest dir: the sources under test are compiled from
    // it, so the walk cannot read one tree while the binary was built from
    // another.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/packages");
    let mut offenders: Vec<String> = Vec::new();
    let mut fallthroughs: Vec<String> = Vec::new();
    let mut literal_seams: Vec<String> = Vec::new();
    let mut hatched: Vec<String> = Vec::new();
    let mut factories = 0usize;
    let mut seam_reads = 0usize;
    for path in cfgd_core::test_helpers::rust_sources_under(&root) {
        // A `tests.rs` is a whole test region declared from its parent, so it
        // carries no `#[cfg(test)]` of its own for the cut to find (held by
        // `cli::tests::no_tests_file_carries_a_cfg_test_attribute_of_its_own`).
        if cfgd_core::test_helpers::is_test_source(&path) {
            continue;
        }
        let src = cfgd_core::test_helpers::production_slice_of(&path);
        let code: Vec<String> = src.lines().map(code_of).collect();
        factories += code
            .iter()
            .filter(|c| command_factory_name(c).is_some())
            .count();
        for line in src.lines() {
            if cfgd_core::test_helpers::carries_hatch(line, "// seam-read-ok:") {
                hatched.push(path.display().to_string());
            }
        }
        for (name, line) in unhatched_seam_reading_factories(&src) {
            offenders.push(format!("{}:{line}: {name}", path.display()));
        }
        // The resolvers are the second half of the population: a factory may
        // not read the seam at all, and a resolver that does must answer from
        // it alone.
        for (name, line) in seam_reads_that_fall_through(&src) {
            fallthroughs.push(format!("{}:{line}: {name}", path.display()));
        }
        for (n, line) in src.lines().enumerate() {
            // Judged on the RAW line: a literal is blanked with every other
            // string, so a seam named as one would read as no seam read at all
            // and the walk above would never reach it.
            if line.contains("std::env::var(\"CFGD_") || line.contains("tool_override(\"CFGD_") {
                literal_seams.push(format!("{}:{}", path.display(), n + 1));
            }
        }
        seam_reads += src
            .lines()
            .filter(|l| {
                let c = code_of(l);
                reads_a_seam_variable(&c)
                    && (c.contains("tool_seam_var(") || c.contains("_BIN_ENV"))
                    && c.trim_end().ends_with('{')
            })
            .count();
    }
    assert!(
        factories >= 12,
        "the walk read {factories} command factories, fewer than this crate holds"
    );
    assert_eq!(
        hatched.len(),
        2,
        "`brew_cmd` and `sudo_cmd_with_seam` are the two factories that are their \
         own resolver; a third needs its reason read here: {hatched:?}"
    );
    assert!(
        offenders.is_empty(),
        "a command factory spawns the path its resolver already judged, so it reads \
         no `CFGD_<NAME>_BIN` seam of its own; hatch a factory that IS the resolver \
         with `// seam-read-ok: <why>`:\n{}",
        offenders.join("\n")
    );
    assert!(
        seam_reads >= 5,
        "the walk read {seam_reads} hand-rolled seam reads, fewer than this crate holds"
    );
    assert!(
        literal_seams.is_empty(),
        "a tool seam is named through `tool_seam_var(<name>)` or its `*_BIN_ENV` const, \
         never as a literal — a literal is blanked with every other string, so the \
         fall-through rule below cannot see the read:\n{}",
        literal_seams.join("\n")
    );
    assert!(
        fallthroughs.is_empty(),
        "a SET `CFGD_<NAME>_BIN` is the whole answer, the file it names being absent \
         included: the seam's block branches on nothing and returns. A read that falls \
         through cannot say this host has no tool, which is what every fixture pinning \
         a manager missing needs it to say:\n{}",
        fallthroughs.join("\n")
    );
}

/// The fall-through rule reads each shape a seam read arrives in.
#[test]
fn the_seam_fall_through_walk_reads_each_shape_a_seam_read_arrives_in() {
    let answers_alone = "fn find_x() -> Option<PathBuf> {\n    if let Ok(c) = std::env::var(tool_seam_var(n)) {\n        let p = PathBuf::from(c);\n        return p.is_file().then_some(p);\n    }\n    None\n}\n";
    let answers_alone_over_several_lines = "fn dirs() -> Vec<String> {\n    if let Ok(s) = std::env::var(BREW_BIN_ENV) {\n        return Path::new(&s)\n            .parent()\n            .map(|d| vec![d])\n            .unwrap_or_default();\n    }\n    Vec::new()\n}\n";
    let a_closure_inside_the_block = "fn dirs() -> Vec<String> {\n    if let Ok(s) = std::env::var(BREW_BIN_ENV) {\n        return Path::new(&s)\n            .parent()\n            .map(|d| {\n                vec![d.to_string()]\n            })\n            .unwrap_or_default();\n    }\n    Vec::new()\n}\n";
    let in_a_literal =
        "fn find_x() -> Option<PathBuf> {\n    let s = \"std::env::var(tool_seam_var(n)) {\";\n}\n";
    let in_a_comment =
        "fn find_x() -> Option<PathBuf> {\n    // std::env::var(BREW_BIN_ENV) {\n}\n";
    let a_probe_that_opens_no_block = "fn strip(c: &[&str]) -> bool {\n    if let Some(t) = c.get(1)\n        && std::env::var(tool_seam_var(t)).is_ok()\n    {\n        return true;\n    }\n    false\n}\n";
    let branches_inside = "fn find_x() -> Option<PathBuf> {\n    if let Ok(c) = std::env::var(tool_seam_var(n)) {\n        let p = PathBuf::from(c);\n        if p.is_file() {\n            return Some(p);\n        }\n    }\n    None\n}\n";
    let returns_nothing = "fn find_x() -> Option<PathBuf> {\n    if let Ok(c) = std::env::var(BREW_BIN_ENV) {\n        seen(c);\n    }\n    None\n}\n";

    for (label, src) in [
        ("a seam that answers alone", answers_alone),
        (
            "an answer spanning several lines",
            answers_alone_over_several_lines,
        ),
        ("a closure inside the block", a_closure_inside_the_block),
        ("a tell inside a literal", in_a_literal),
        ("a tell inside a comment", in_a_comment),
        ("a probe opening no block", a_probe_that_opens_no_block),
    ] {
        assert!(
            seam_reads_that_fall_through(src).is_empty(),
            "{label} does not fall through: {:?}",
            seam_reads_that_fall_through(src)
        );
    }
    for (label, src) in [
        ("a branch inside the seam block", branches_inside),
        ("a seam block that answers nothing", returns_nothing),
    ] {
        assert_eq!(
            seam_reads_that_fall_through(src),
            vec![("find_x".to_string(), 2)],
            "{label} falls through"
        );
    }
}

/// The walk reads a seam tell only where it runs: inside a string literal and
/// inside a comment it is text, after a statement it is a read.
#[test]
fn the_seam_read_walk_reads_a_tell_only_where_it_runs() {
    let in_a_literal = "fn quiet_cmd() -> Command {\n    let s = \"std::env::var(\";\n}\n";
    let in_a_comment =
        "fn quiet_cmd() -> Command {\n    // std::env::var(FOO) is not read here\n}\n";
    let after_a_statement =
        "fn loud_cmd() -> Command {\n    let n = 1;\n    std::env::var(n);\n}\n";
    let hatched = "// seam-read-ok: it is its own resolver\nfn loud_cmd() -> Command {\n    tool_seam_var(n);\n}\n";
    let hatched_over_two_lines = "/// what it does\n// seam-read-ok: it is its own\n// resolver\nfn loud_cmd() -> Command {\n    tool_seam_var(n);\n}\n";
    let past_the_body = "fn quiet_cmd() -> Command {\n    Command::new(\"x\")\n}\n\nfn other() {\n    std::env::var(n);\n}\n";
    // `tool_cmd_at` takes the path its resolver already chose and reads no
    // seam, so the generic factory's name must not be found inside it.
    let resolved_factory = "fn quiet_cmd() -> Command {\n    tool_cmd_at(name, resolved)\n}\n";
    let generic_factory =
        "fn loud_cmd() -> Command {\n    tool_cmd(APT_GET_BIN_ENV, \"apt-get\")\n}\n";

    for (label, src) in [
        ("a literal", in_a_literal),
        ("a comment", in_a_comment),
        ("a hatched factory", hatched),
        ("a hatch spanning two lines", hatched_over_two_lines),
        ("a sibling below the body", past_the_body),
        (
            "a factory taking an already-resolved path",
            resolved_factory,
        ),
    ] {
        assert!(
            unhatched_seam_reading_factories(src).is_empty(),
            "{label} is no seam read: {:?}",
            unhatched_seam_reading_factories(src)
        );
    }
    for (label, src) in [
        ("a statement", after_a_statement),
        ("the generic seam factory", generic_factory),
    ] {
        assert_eq!(
            unhatched_seam_reading_factories(src),
            vec![("loud_cmd".to_string(), 1)],
            "{label} is a seam read"
        );
    }
}

/// Every declaration in this crate holding a `#[test]` attribute, as
/// `(name, attribute lines, body lines)`, the body brace-balanced from its own
/// `fn` line. Both slices are the RAW source, so a walk asking about a literal
/// can still see one.
fn test_declarations(body: &str) -> Vec<(String, Vec<String>, Vec<String>)> {
    let raw: Vec<&str> = body.lines().collect();
    let code: Vec<String> = raw.iter().map(|l| code_of(l)).collect();
    let mut out = Vec::new();
    for (i, line) in code.iter().enumerate() {
        if line.trim() != "#[test]" && !line.trim().starts_with("#[tokio::test") {
            continue;
        }
        let mut start = i;
        while start > 0 && code[start - 1].trim_start().starts_with("#[") {
            start -= 1;
        }
        let Some(open) = (i..code.len()).find(|n| code[*n].trim_start().starts_with("fn ")) else {
            continue;
        };
        let name = enclosing_fn_name(&code, open).unwrap_or_else(|| "<unnamed>".to_string());
        let mut depth = 0i32;
        let mut end = open;
        for (n, c) in code.iter().enumerate().skip(open) {
            depth += c.matches('{').count() as i32 - c.matches('}').count() as i32;
            if depth <= 0 && n > open {
                end = n;
                break;
            }
        }
        out.push((
            name,
            raw[start..open].iter().map(|l| (*l).to_string()).collect(),
            raw[open..=end].iter().map(|l| (*l).to_string()).collect(),
        ));
    }
    out
}

/// Every function a test can read brew's path directories through, folded from
/// the producer until the set stops growing.
///
/// A list of spellings is a list of what somebody remembered, and the reader
/// that arrives by a third spelling is exactly the one the walk below exists to
/// claim. So the set is derived: `brew_path_dirs` itself, every production
/// function whose body reaches it, and so on. The fold follows the shape a call
/// site spells, which is why a trait method carries the type it is declared on:
/// `.path_dirs(` alone names every manager's, and only brew's reads this seam.
fn brew_path_dir_readers() -> Vec<(String, Option<String>)> {
    let declarations = cfgd_core::test_helpers::workspace_seam_declarations(
        cfgd_core::test_helpers::WORKSPACE_CRATES,
    )
    .rows_under("cfgd/src", 139);
    cfgd_core::test_helpers::callers_reaching(
        &declarations,
        &[("brew_path_dirs".to_string(), None)],
    )
}

/// A test reading brew's path directories settles the seam and serializes.
///
/// `CFGD_BREW_BIN` names where brew is, so `brew_path_dirs` answers from it
/// alone when it is set and from the platform table otherwise. A test asserting
/// either answer while a sibling installs a brew shim reads the sibling's
/// answer: the two have to take the same lock, and the one asserting the
/// platform table has to clear the seam as well, or the shim's parent directory
/// stands in for `/home/linuxbrew/.linuxbrew/{bin,sbin}`.
///
/// The population is every declaration reaching one of the functions
/// [`brew_path_dir_readers`] derives, over this crate's whole `src` and its
/// integration tests, so a reader outside `packages/` is claimed as well.
#[test]
fn every_test_reading_brews_path_dirs_settles_the_seam_and_serializes() {
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let readers = brew_path_dir_readers();
    assert!(
        readers.len() >= 4,
        "the derivation names {} functions reaching brew's path directories: {readers:?}",
        readers.len()
    );
    let mut offenders: Vec<String> = Vec::new();
    let mut reading = 0usize;
    for root in [crate_dir.join("src"), crate_dir.join("tests")] {
        for path in cfgd_core::test_helpers::rust_sources_under(&root) {
            // unfloored-slice-ok: the test declarations judged here live in test regions.
            let body = cfgd_core::test_helpers::walked_file_body(&path);
            for (name, attrs, decl) in test_declarations(&body) {
                // The needles are judged on the CODE, so this walk spelling them
                // as literals is not itself a reader, and a comment naming the
                // seam settles nothing.
                let code = decl
                    .iter()
                    .map(|l| code_of(l))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !readers
                    .iter()
                    .any(|(fn_name, owner)| reaches_fn(&code, fn_name, owner.as_deref()))
                {
                    continue;
                }
                reading += 1;
                let serialized = attrs
                    .iter()
                    .any(|a| a.trim() == "#[serial_test::serial]" || a.trim() == "#[serial]");
                let settles = code.contains("BREW_BIN_ENV");
                if !serialized || !settles {
                    offenders.push(format!("{}: {name}", path.display()));
                }
            }
        }
    }
    assert!(
        reading >= 6,
        "the walk found {reading} tests reading brew's path directories; it has \
         stopped seeing them"
    );
    assert!(
        offenders.is_empty(),
        "a test reading brew's path directories names `BREW_BIN_ENV` to settle the \
         seam and carries `#[serial_test::serial]`:\n{}",
        offenders.join("\n")
    );
}

/// The order a mediated bootstrap tries the Unix families in is a contract.
/// The arms are read off the family table's row order, so a reordered table
/// row reorders the bootstrap, and this list is spelled out as the expectation.
#[test]
fn the_unix_arms_are_tried_in_the_bootstrap_order() {
    let order: Vec<&str> = SYSTEM_MANAGER_ARMS
        .iter()
        .map(|(method, _)| *method)
        .collect();
    assert_eq!(
        order,
        ["apt", "dnf", "yum", "zypper", "pacman", "apk", "pkg"]
    );
}

/// A manager's command can open on another program (`sudo apt-get install`),
/// so the failure names the program that is missing from PATH, whichever
/// wrapper spawned it.
#[test]
fn every_spawn_wrapper_names_the_program_that_is_not_on_path() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let missing = || Command::new("cfgd-test-no-such-elevator");
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let notes = NoteSink::default();
    let cx = cx_for(&printer, &notes);
    let errors = [
        run_pkg_cmd("apt", &mut missing(), "install").err(),
        run_pkg_query("apt", &mut missing()).err(),
        run_pkg_cmd_live(&cx, "apt", &mut missing(), "label", "install").err(),
    ];
    for err in errors {
        assert_eq!(
            err.expect("the program does not exist").to_string(),
            "apt command failed: cfgd-test-no-such-elevator not found — install it or add it to PATH"
        );
    }
}

/// A program that is there, or one named by its path, keeps the system's own
/// account of why it did not start.
#[test]
fn a_spawn_failure_of_a_program_on_path_keeps_the_system_error() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    cmd.current_dir(dir.path().join("gone"));
    let err = run_pkg_query("apt", &mut cmd).unwrap_err().to_string();
    assert!(!err.contains("install it or add it to PATH"), "{err}");

    let mut by_path = Command::new(dir.path().join("gone"));
    let err = run_pkg_query("apt", &mut by_path).unwrap_err().to_string();
    assert!(!err.contains("install it or add it to PATH"), "{err}");
}

/// A tap's remote may hold a password with a blank in it, which only the URL the
/// command was given tells from the text around it.
#[test]
fn a_failure_reason_holds_no_credentials_of_the_commands_urls() {
    let url = "https://u:my s3cr3t@h.test/x.git";
    let output = CommandOutput {
        urls: vec![url.to_string()],
        ..test_cmd_output("", &format!("fatal: {url} refused\nWarning: see {url}"))
    };
    let reason = command_failure_reason(&output);
    assert!(reason.contains("//h.test/x.git refused"), "{reason}");
    assert!(!reason.contains("s3cr3t"), "{reason}");
    for manager in ["pip", "apt"] {
        let notes = extract_caveat_bodies(manager, &output).concat();
        assert!(notes.contains("//h.test/x.git"), "{manager}: {notes}");
        assert!(!notes.contains("s3cr3t"), "{manager}: {notes}");
    }
}
