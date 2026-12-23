//! The artifacts cfgd writes about its own command line, for programs that read
//! more narrowly than a UTF-8 terminal does.

use std::fmt::Write as _;

use clap::CommandFactory;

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

#[cfg(test)]
mod tests {
    use super::*;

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
