//! The artifacts cfgd writes about its own command line, for programs that read
//! more narrowly than a UTF-8 terminal does.

use std::fmt::Write as _;

use clap::CommandFactory;
use clap::error::ErrorKind;
use clap_complete::Shell;

use super::Cli;

/// The page of the command `path` names, `cfgd.1` for an empty one, in 7-bit
/// roff: groff reads its input one byte at a time and warns about every byte of
/// a multi-byte character, so each one is written as the escape that names it.
///
/// A word naming no command is a `clap::Error`, which ends the run as any other
/// usage error does.
pub(super) fn man_page(path: &[String]) -> anyhow::Result<String> {
    man_page_in(&built_root(), path)
}

/// Every command a user can type. Building names each one after its parents and
/// hands it the global flags and a `help` of its own.
fn built_root() -> clap::Command {
    let mut root = crate::mcp::brontes::root_command(&crate::mcp::brontes::config());
    root.build();
    root
}

fn man_page_in(root: &clap::Command, path: &[String]) -> anyhow::Result<String> {
    let mut command = root;
    for word in path {
        let Some(sub) = command.find_subcommand(word) else {
            let under = command.get_bin_name().unwrap_or("cfgd");
            let refusal = format!("'{under}' has no command '{word}'");
            return Err(root
                .find_subcommand("man")
                .unwrap_or(root)
                .clone()
                .error(ErrorKind::InvalidSubcommand, refusal)
                .into());
        };
        command = sub;
    }
    let version = root.get_version().unwrap_or_default();
    let mut page = Vec::new();
    clap_mangen::Man::new(command.clone())
        .source(format!("cfgd {version}"))
        .render(&mut page)?;
    Ok(roff_escape_non_ascii(&String::from_utf8(page)?))
}

fn roff_escape_non_ascii(page: &str) -> String {
    let mut out = String::with_capacity(page.len());
    for c in page.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let _ = write!(out, "\\[u{:04X}]", u32::from(c));
        }
    }
    out
}

/// What clap writes where the zsh script registers itself.
const ZSH_REGISTRATION: &str = "    compdef _cfgd cfgd\n";

/// The same, in a zsh that has not started its completion system: `compdef` is
/// a function `compinit` defines, and a `.zshrc` need not have run it.
/// `-i` leaves out a completion directory another user can write to, which plain
/// `compinit` asks about and, with no terminal to answer, stops on.
const ZSH_REGISTRATION_WITH_COMPINIT: &str =
    "    (( $+functions[compdef] )) || { autoload -Uz compinit && compinit -i }
    compdef _cfgd cfgd
";

/// The completion script `shell` loads.
pub(super) fn completion_script(shell: Shell) -> anyhow::Result<String> {
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "cfgd", &mut script);
    let script = String::from_utf8(script)?;
    Ok(match shell {
        Shell::PowerShell => powershell_ascii(&script),
        Shell::Zsh => script.replace(ZSH_REGISTRATION, ZSH_REGISTRATION_WITH_COMPINIT),
        _ => script,
    })
}

/// Windows PowerShell 5.1 reads a script saved with no byte order mark in the
/// system's ANSI code page, where the last byte of an arrow is a quotation mark
/// that ends the string holding it. Only help text holds such characters, and
/// 5.1 has no escape for them, so each is spelled in ASCII.
fn powershell_ascii(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    for c in script.chars() {
        match c {
            '\u{2014}' => out.push('-'),
            '\u{2192}' => out.push_str("->"),
            c if c.is_ascii() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clap_script(shell: Shell) -> String {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "cfgd", &mut script);
        String::from_utf8(script).unwrap()
    }

    #[test]
    fn the_powershell_script_is_ascii_and_offers_every_command() {
        let script = completion_script(Shell::PowerShell).unwrap();
        assert!(script.is_ascii());
        let clap = clap_script(Shell::PowerShell);
        // A character with no spelling of its own becomes a `?`.
        assert_eq!(script.matches('?').count(), clap.matches('?').count());
        assert!(script.contains("closing `->` usage hints"));
        assert!(script.contains("[DEPRECATED - use --output"));
        let mut offered = 0;
        for command in Cli::command().get_subcommands() {
            if command.is_hide_set() {
                continue;
            }
            let name = command.get_name();
            let entry = format!("[CompletionResult]::new('{name}', '{name}', ");
            assert!(script.contains(&entry), "{name}");
            offered += 1;
        }
        assert!(offered >= 20, "only {offered} commands were checked");
    }

    #[test]
    fn the_zsh_script_starts_the_completion_system_only_where_it_registers_itself() {
        let script = completion_script(Shell::Zsh).unwrap();
        // An autoloaded `_cfgd` needs its `#compdef` line first and takes the
        // branch above the one that registers.
        assert!(script.starts_with("#compdef cfgd\n"));
        let end = "else
    (( $+functions[compdef] )) || { autoload -Uz compinit && compinit -i }
    compdef _cfgd cfgd
fi
";
        assert!(script.ends_with(end), "{}", &script[script.len() - 200..]);
    }

    // The insecure directory is made with a Unix mode, and zsh is found on the
    // Linux hosts that install it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_zsh_with_an_insecure_completion_directory_registers_without_asking() {
        use std::os::unix::fs::PermissionsExt;
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        if !cfgd_core::command_available("zsh") {
            cfgd_core::test_helpers::report_skip("zsh is not installed");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let insecure = home.path().join("insecure");
        std::fs::create_dir(&insecure).unwrap();
        std::fs::set_permissions(&insecure, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::write(insecure.join("_other"), "#compdef other\n").unwrap();
        std::fs::write(
            home.path().join("cfgd.zsh"),
            completion_script(Shell::Zsh).unwrap(),
        )
        .unwrap();
        let out = std::process::Command::new("zsh")
            .args([
                "-f",
                "-c",
                "fpath=($HOME/insecure $fpath); source $HOME/cfgd.zsh; print -r -- $_comps[cfgd]",
            ])
            .env("HOME", home.path())
            .env("ZDOTDIR", home.path())
            .current_dir(home.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "_cfgd",
            "{stderr}"
        );
        assert_eq!(stderr, "");
    }

    #[test]
    fn a_shell_that_reads_utf_8_gets_the_script_clap_writes() {
        for shell in [Shell::Bash, Shell::Fish, Shell::Elvish] {
            assert_eq!(completion_script(shell).unwrap(), clap_script(shell));
        }
    }

    /// Every visible command below `cmd`, itself included, as the words that
    /// reach it from `cfgd`.
    fn visible_paths(cmd: &clap::Command, path: &[String], out: &mut Vec<Vec<String>>) {
        out.push(path.to_vec());
        for sub in cmd.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            visible_paths(sub, &[path, &[sub.get_name().to_string()]].concat(), out);
        }
    }

    /// The pages `page` sends its reader to, as `cfgd-<command>`.
    fn references(page: &str) -> Vec<String> {
        page.replace(r"\-", "-")
            .split_whitespace()
            .filter_map(|word| word.strip_suffix("(1)"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_reference_in_every_man_page_has_a_page() {
        let root = built_root();
        let mut paths = Vec::new();
        visible_paths(&root, &[], &mut paths);
        assert!(paths.len() >= 100, "only {} commands", paths.len());

        // A reference is met by the page whose title is that name.
        let mut titles = std::collections::BTreeSet::new();
        let mut referred = std::collections::BTreeSet::new();
        for path in &paths {
            let page = man_page_in(&root, path).unwrap();
            assert!(page.is_ascii(), "{path:?}");
            let name = [&["cfgd".to_string()], path.as_slice()].concat().join("-");
            assert!(page.contains(&format!(".TH {name} 1 ")), "{path:?}: {page}");
            titles.insert(name);
            referred.extend(references(&page));
        }
        assert!(referred.contains("cfgd-mcp-start"), "{referred:?}");
        let unmet: Vec<&String> = referred.difference(&titles).collect();
        assert!(unmet.is_empty(), "no page for {unmet:?}");
    }

    #[test]
    fn a_man_page_is_found_by_the_words_a_user_types() {
        let page = |words: &[&str]| {
            let path: Vec<String> = words.iter().map(ToString::to_string).collect();
            man_page(&path)
        };
        assert_eq!(
            page(&["source", "rm"]).unwrap(),
            page(&["source", "remove"]).unwrap()
        );
        let add = page(&["module", "registry", "add"]).unwrap();
        assert!(add.contains("cfgd module registry add"), "{add}");
        // A flag declared on `cfgd` itself, which every command accepts.
        assert!(add.contains(r"\-\-state\-dir"), "{add}");

        let refused = page(&["module", "bogus", "add"]).unwrap_err();
        let refused = refused.downcast_ref::<clap::Error>().unwrap();
        assert_eq!(refused.exit_code(), 2);
        assert!(refused.to_string().contains("'bogus'"), "{refused}");
    }

    #[test]
    fn the_man_page_is_ascii_and_names_every_other_character_by_escape() {
        let page = man_page(&[]).unwrap();
        assert!(page.is_ascii());
        // The arrow and the dash the `--hints` and `--color` help texts carry.
        assert!(page.contains(r"\[u2192]"));
        assert!(page.contains(r"\[u2014]"));
    }

    #[test]
    fn a_character_past_four_hex_digits_keeps_all_of_them() {
        assert_eq!(roff_escape_non_ascii("a\u{1F600}b"), r"a\[u1F600]b");
    }
}
