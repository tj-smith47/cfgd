//! The artifacts cfgd writes about its own command line, for programs that read
//! more narrowly than a UTF-8 terminal does.

use std::fmt::Write as _;

use clap::CommandFactory;
use clap_complete::Shell;

use super::Cli;

/// The `cfgd.1` page, in 7-bit roff: groff reads its input one byte at a time
/// and warns about every byte of a multi-byte character, so each one is written
/// as the escape that names it.
pub(super) fn man_page() -> anyhow::Result<String> {
    let mut page = Vec::new();
    clap_mangen::Man::new(Cli::command()).render(&mut page)?;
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

    #[test]
    fn a_shell_that_reads_utf_8_gets_the_script_clap_writes() {
        for shell in [Shell::Bash, Shell::Fish, Shell::Elvish] {
            assert_eq!(completion_script(shell).unwrap(), clap_script(shell));
        }
    }

    #[test]
    fn the_man_page_is_ascii_and_names_every_other_character_by_escape() {
        let page = man_page().unwrap();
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
