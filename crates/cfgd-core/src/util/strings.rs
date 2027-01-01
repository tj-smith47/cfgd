use std::collections::{BTreeMap, HashSet};

use crate::config;

/// Parse a `KEY=VALUE` string into an `EnvVar`.
///
/// The entry is UNGATED: `--env` writes a declaration that applies everywhere,
/// and `platforms:` is declared in the YAML. A CLI flag that gated an entry
/// would have to name the tags in the same token as the value.
pub fn parse_env_var(input: &str) -> std::result::Result<config::EnvVar, String> {
    let (key, value) = input
        .split_once('=')
        .ok_or_else(|| format!("invalid env var '{}' — expected KEY=VALUE", input))?;
    validate_env_var_user_name(key)?;
    validate_env_var_value(key, value)?;
    Ok(config::EnvVar {
        name: key.to_string(),
        value: value.to_string(),
        platforms: vec![],
    })
}

/// Validate that an environment variable name is safe for shell interpolation
/// and is not in the reserved `CFGD_*` namespace.
pub fn validate_env_var_user_name(name: &str) -> std::result::Result<(), String> {
    validate_env_var_name(name)?;
    if name.starts_with("CFGD_") {
        return Err(format!(
            "env var name '{}' is reserved — the CFGD_* prefix is for \
             cfgd runtime metadata. Rename to e.g. APP_{} or MY_{}.",
            name,
            name.trim_start_matches("CFGD_"),
            name.trim_start_matches("CFGD_"),
        ));
    }
    if name == "BASH_ENV" || name == "ZDOTDIR" {
        return Err(format!(
            "env var name '{name}' is reserved — cfgd uses it for \
             alias delivery to lifecycle scripts"
        ));
    }
    Ok(())
}

/// Validate that an environment variable name is safe for shell interpolation.
/// Accepts names matching `[A-Za-z_][A-Za-z0-9_]*`.
pub fn validate_env_var_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("environment variable name must not be empty".to_string());
    }
    let first = name.as_bytes()[0];
    if !first.is_ascii_alphabetic() && first != b'_' {
        return Err(format!(
            "invalid env var name '{}' — must start with a letter or underscore",
            name
        ));
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!(
            "invalid env var name '{}' — must contain only letters, digits, and underscores",
            name
        ));
    }
    Ok(())
}

/// Refuse a value one of the env files cfgd writes cannot hold.
///
/// No process environment holds a NUL. systemd drops an assignment whose value
/// carries a Unicode noncharacter, and release 259 then crashes with the rest of
/// the file unread.
///
/// # Errors
///
/// A message naming the variable and the character.
pub fn validate_env_var_value(name: &str, value: &str) -> std::result::Result<(), String> {
    let unusable = |c: &char| {
        let code = u32::from(*c);
        code == 0 || (0xFDD0..=0xFDEF).contains(&code) || code & 0xFFFE == 0xFFFE
    };
    match value.chars().find(unusable) {
        Some(c) => Err(format!(
            "invalid value for env var '{name}': it holds the character U+{:04X}, which an \
             environment variable cannot carry",
            u32::from(c)
        )),
        None => Ok(()),
    }
}

/// Expand `$VAR` and `${VAR}` references in `value`, resolving each name via
/// `lookup`. A name `lookup` returns `None` for expands to the empty string
/// (shell-faithful for an unset variable). Every `$` that
/// [`escape_double_quoted`] makes literal (`$5`, `$(cmd)`, `${x:-y}`, an
/// unterminated `${`) stays literal here too. PowerShell's `$env:VAR` and
/// `${env:VAR}` name `VAR` on Windows, and are literal on every other system.
///
/// This is the non-shell equivalent of the expansion a login shell performs when
/// it sources an `export FOO=...:$PATH` line. It exists because declared
/// `spec.env` values are injected directly into a child process environment,
/// where no shell is present to expand them — and a literal `$PATH` would corrupt
/// the variable (e.g. break `PATH` so the interpreter itself can't be found).
pub fn expand_env_vars(value: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    expand_references(value, lookup, cfg!(windows))
}

fn expand_references(
    value: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    powershell: bool,
) -> String {
    let b = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut literal_start = 0;
    let mut i = 0;
    while i < b.len() {
        let reference = (b[i] == b'$')
            .then(|| env_reference(value, i, powershell))
            .flatten();
        let Some((name, end)) = reference else {
            i += 1;
            continue;
        };
        out.push_str(&value[literal_start..i]);
        out.push_str(&lookup(name).unwrap_or_default());
        i = end;
        literal_start = end;
    }
    out.push_str(&value[literal_start..]);
    out
}

/// The variable named by the reference the `$` at `at` opens, and the byte index
/// just past that reference.
fn env_reference(value: &str, at: usize, powershell: bool) -> Option<(&str, usize)> {
    let b = value.as_bytes();
    let spelled = |end: usize| {
        value[at + 1..end]
            .trim_start_matches('{')
            .trim_end_matches('}')
    };
    if let Some(end) = plain_var_reference_end(b, at) {
        return Some((spelled(end), end));
    }
    let end = powershell_variable_reference_end(b, at).filter(|_| powershell)?;
    let (drive, name) = spelled(end).split_once(':')?;
    let names_one = drive.eq_ignore_ascii_case("env") && !name.is_empty() && !name.contains(':');
    names_one.then_some((name, end))
}

/// Validate that a shell alias name is safe for shell interpolation.
/// Accepts names matching `[A-Za-z0-9_.-]+`.
pub fn validate_alias_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("alias name must not be empty".to_string());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(format!(
            "invalid alias name '{}' — must contain only letters, digits, underscores, hyphens, and dots",
            name
        ));
    }
    Ok(())
}

/// Parse a `name=command` string into a `ShellAlias`.
///
/// Ungated for the same reason [`parse_env_var`]'s entry is.
pub fn parse_alias(input: &str) -> std::result::Result<config::ShellAlias, String> {
    let (name, command) = input
        .split_once('=')
        .ok_or_else(|| format!("invalid alias '{}' — expected name=command", input))?;
    validate_alias_name(name)?;
    Ok(config::ShellAlias {
        name: name.to_string(),
        command: command.to_string(),
        platforms: vec![],
    })
}

/// Sanitize a string for use as a Kubernetes object name (RFC 1123 DNS label).
/// Lowercases, replaces underscores with hyphens, filters non-alphanumeric chars,
/// and trims leading/trailing hyphens.
pub fn sanitize_k8s_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .replace('_', "-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Escape a value for use in shell `export` statements.
///
/// Uses single quotes for values containing shell metacharacters (`$`, backtick,
/// `\`, `"`). Single quotes within the value are escaped via `'\''`.
/// Single-pass scan: returns double-quoted string when no metacharacters are present
/// (zero intermediate allocations in the common case).
pub fn shell_escape_value(value: &str) -> String {
    if !value
        .bytes()
        .any(|b| matches!(b, b'$' | b'`' | b'\\' | b'"' | b'\''))
    {
        return format!("\"{}\"", value);
    }
    // Single-quote strategy: only `'` needs escaping inside single quotes
    if !value.contains('\'') {
        return format!("'{}'", value);
    }
    // Value contains both metacharacters and single quotes — break-out escaping
    let mut out = String::with_capacity(value.len() + 8);
    out.push('\'');
    for c in value.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Escape a value for use inside bash/zsh double quotes (single pass).
///
/// Escapes `\`, `"`, and `` ` ``, and escapes `$` **unless** it opens a plain
/// `$NAME` / `${NAME}` parameter reference. That one exemption is the whole
/// contract: a declared value such as `/opt/bin:$PATH` must still pick up the
/// surrounding environment when the login shell sources the generated file,
/// while every other `$` construct — `$(cmd)`, `$((…))`, `${x:-$(cmd)}`,
/// `${x@P}` — is a command-execution vector and becomes a literal `$`. So does
/// the `$` of PowerShell's `$env:NAME`; `${env}:NAME` refers to a variable
/// called `env`.
///
/// `!` is deliberately NOT escaped: history expansion applies to lines read
/// from the terminal, never to a sourced file, so `\!` would leave a literal
/// backslash in the value rather than protecting anything.
pub fn escape_double_quoted(s: &str) -> String {
    escape_double_quoted_with(s, "\\$")
}

/// [`escape_double_quoted`] with `literal_dollar` standing for every `$` that
/// opens no plain reference.
fn escape_double_quoted_with(s: &str, literal_dollar: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    let mut skip_to = 0usize;
    for (i, c) in s.char_indices() {
        if i < skip_to {
            continue;
        }
        match c {
            '\\' | '"' | '`' => {
                out.push('\\');
                out.push(c);
            }
            '$' => match plain_var_reference_end(bytes, i) {
                Some(end) => {
                    out.push_str(&s[i..end]);
                    skip_to = end;
                }
                None => out.push_str(literal_dollar),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Byte index just past the plain `$NAME` / `${NAME}` reference starting at
/// `at`, or `None` when the `$` at `at` does not open one. A braced form
/// qualifies only when the braces hold nothing but the name — `${x:-…}`,
/// `${!x}` and `${x@P}` all expand through further shell evaluation and are
/// rejected so the caller escapes them. PowerShell's `$env:NAME` is rejected
/// too: read as a reference to `env`, it would lose its first four characters.
fn plain_var_reference_end(b: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    let braced = b.get(i) == Some(&b'{');
    if braced {
        i += 1;
    }
    if !matches!(b.get(i), Some(c) if c.is_ascii_alphabetic() || *c == b'_') {
        return None;
    }
    while matches!(b.get(i), Some(c) if c.is_ascii_alphanumeric() || *c == b'_') {
        i += 1;
    }
    if !braced {
        let powershell = b[at + 1..i].eq_ignore_ascii_case(b"env")
            && b.get(i) == Some(&b':')
            && powershell_bare_name_end(b, i + 1).is_some();
        return (!powershell).then_some(i);
    }
    (b.get(i) == Some(&b'}')).then_some(i + 1)
}

/// A value as a complete bash/zsh double-quoted word — quotes included.
///
/// Callers interpolate the result directly (`export NAME={}`) rather than
/// wrapping [`escape_double_quoted`] themselves, so a generated line cannot
/// end up carrying an unquoted value.
pub fn posix_double_quoted(value: &str) -> String {
    format!("\"{}\"", escape_double_quoted(value))
}

/// A complete `NAME="value"` assignment for an `environment.d(5)` file.
///
/// systemd quotes differently from a shell. Nothing joins two quoted runs, so
/// the `'\''` idiom of [`posix_single_quoted`] leaves stray quotes in the value,
/// and a literal `$` is written `$$` in either quoting style. Which `$` stays a
/// reference is decided as in [`posix_double_quoted`], so a declared value reads
/// the same in a login shell and in a systemd session.
///
/// systemd ignores an assignment with nothing after its `=`, quoted or not. An
/// empty value is therefore written as a reference that expands to nothing.
///
/// ```
/// use cfgd_core::systemd_env_assignment;
///
/// assert_eq!(systemd_env_assignment("K", "it's $5"), r#"K="it's $$5""#);
/// assert_eq!(systemd_env_assignment("K", "/opt/bin:$PATH"), r#"K="/opt/bin:$PATH""#);
/// ```
pub fn systemd_env_assignment(name: &str, value: &str) -> String {
    if value.is_empty() {
        return format!("{name}=\"${{{name}:+}}\"");
    }
    format!("{name}=\"{}\"", escape_double_quoted_with(value, "$$"))
}

/// A value as a complete fish single-quoted word — quotes included, fully
/// literal.
///
/// Fish honours exactly two escapes inside single quotes, `\'` and `\\`, so
/// both the quote and the backslash must be escaped: a value ending in a lone
/// backslash otherwise swallows the closing quote and the rest of the file
/// parses as one unterminated string.
pub fn fish_single_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if c == '\'' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A value as a complete PowerShell single-quoted word — quotes included,
/// fully literal. PowerShell performs no expansion at all inside single
/// quotes; doubling `'` is the only escape.
pub fn powershell_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A value as a complete POSIX single-quoted word — quotes included.
///
/// No escape exists inside POSIX single quotes, so an embedded `'` closes the
/// quoted run and is re-supplied by the classic `'\''` concatenation idiom
/// (close, escaped quote, reopen). Everything else — backslashes, newlines,
/// `"`, `#`, leading and trailing spaces — survives byte-for-byte.
///
/// For a shell only: a file systemd parses takes [`systemd_env_assignment`].
pub fn posix_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Render C0/C1 control characters as visible `\xNN` text.
///
/// For untrusted content shown on a terminal before the operator approves it.
/// A raw `\x1b[2K` or a lone `\r` lets the value repaint or erase the very
/// lines describing it, so the operator approves something other than what
/// they read. Escaping rather than stripping keeps the display faithful: the
/// value's true length and shape stay visible, and a control character
/// announces itself instead of vanishing.
///
/// Backslash is deliberately left alone. Doubling it would turn every Windows
/// path on the surface into `C:\\Users\\…` to buy only the ability to tell a
/// real escape from the literal text `\x1b` — and both of those render
/// identically inert, so the ambiguity costs nothing.
pub fn escape_control_chars(s: &str) -> String {
    escape_controls(s, |_| false)
}

/// [`escape_control_chars`] with `\n` left intact.
///
/// The form a slot needs when an embedded newline is legitimate structure it
/// lays out itself — the status subject renders one as an indented
/// continuation line, so escaping it would print `\x0a` in the middle of every
/// multi-sentence caveat. `\t` is NOT exempt: alignment is computed in columns
/// and a tab jumps to a terminal tab stop the column count cannot predict, so
/// a tabbed value mis-pads every field after it.
pub(crate) fn escape_control_chars_except_newline(s: &str) -> String {
    escape_controls(s, |c| c == '\n')
}

/// Render every control character `keep` does not exempt as visible `\xNN`.
fn escape_controls(s: &str, keep: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        // Unicode Cc covers C1 (U+0080..U+009F) as well as C0, which matters:
        // a terminal decoding UTF-8 still acts on U+009B as CSI.
        if c.is_control() && !keep(c) {
            out.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Escape a value for use inside PowerShell double quotes (single pass).
///
/// The PowerShell analogue of [`escape_double_quoted`]: backtick is the escape
/// character, and `$` is escaped unless it opens a plain variable reference
/// (`$NAME`, a scope- or drive-qualified `$env:NAME`, or a braced
/// `${env:NAME}`). Subexpressions — `$(…)`, `$($x.Foo)` — are the execution
/// vector and become a literal `$`.
pub fn escape_powershell_double_quoted(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    let mut skip_to = 0usize;
    for (i, c) in s.char_indices() {
        if i < skip_to {
            continue;
        }
        match c {
            '`' => out.push_str("``"),
            '"' => out.push_str("`\""),
            '$' => match powershell_variable_reference_end(bytes, i) {
                Some(end) => {
                    out.push_str(&s[i..end]);
                    skip_to = end;
                }
                None => out.push_str("`$"),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Byte index just past the PowerShell variable reference starting at `at`, or
/// `None` when the `$` at `at` does not open one.
fn powershell_variable_reference_end(b: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    if b.get(i) == Some(&b'{') {
        i += 1;
        let start = i;
        while matches!(b.get(i), Some(c) if c.is_ascii_alphanumeric() || *c == b'_' || *c == b':') {
            i += 1;
        }
        if i == start || b.get(i) != Some(&b'}') {
            return None;
        }
        return Some(i + 1);
    }
    let mut end = powershell_bare_name_end(b, i)?;
    // A scope or drive qualifier (`env:`, `script:`) prefixes a second name.
    if b.get(end) == Some(&b':') {
        end = powershell_bare_name_end(b, end + 1)?;
    }
    Some(end)
}

/// Byte index just past a bare PowerShell identifier starting at `at`, or
/// `None` when no identifier starts there.
fn powershell_bare_name_end(b: &[u8], at: usize) -> Option<usize> {
    if !matches!(b.get(at), Some(c) if c.is_ascii_alphabetic() || *c == b'_') {
        return None;
    }
    let mut i = at;
    while matches!(b.get(i), Some(c) if c.is_ascii_alphanumeric() || *c == b'_') {
        i += 1;
    }
    Some(i)
}

/// A value as a complete PowerShell double-quoted word — quotes included,
/// with plain variable references left live.
pub fn powershell_double_quoted(value: &str) -> String {
    format!("\"{}\"", escape_powershell_double_quoted(value))
}

/// A value as a complete `cmd.exe`/batch double-quoted word — quotes
/// included.
///
/// `cmd.exe` expands `%NAME%` **inside** double quotes — unlike every
/// POSIX-family shell quoted here, where escaping `` ` `` and `$` is enough
/// to stop all expansion — and `%` is a legal NTFS filename character, so a
/// resolved path such as `deploy%PATH%.cmd` would splice the caller's own
/// `PATH` into the value if left unescaped. Doubling every `%` to `%%` is the
/// batch-parser escape for a literal percent. Whether `cmd.exe /C <string>`
/// (the shape this crate always uses) collapses `%%` the way a `.cmd` file
/// body does is NOT settled here — the two parsers are documented
/// inconsistently and no host running this code can execute `cmd.exe`. A
/// resolved path containing a literal `%` therefore has one of two failure
/// modes on Windows and neither is worse than the unescaped form, which
/// splices in the variable's value unconditionally. `"` is not escaped: NTFS
/// forbids the character in a filename, so a real resolved path can never
/// carry one.
pub fn cmd_double_quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('%', "%%"))
}

/// A value as one argument of a Windows command line that the MSVC runtime and
/// `CommandLineToArgvW` split back into the same value.
///
/// The escaping matches `Command::arg`: inside the quotes a `"` is written as
/// `\"`, and a run of backslashes is doubled when a `"` follows it, including
/// the closing quote. Without that doubling `C:\dir with space\` wrapped bare
/// ends in `\"`, which the split reads as a literal quote, swallowing every
/// argument after it.
///
/// `Command::arg` quotes a value that is empty or holds a space or a tab; this
/// also quotes one holding a `"`, a newline or a vertical tab, so a bare `"`
/// never opens a quoted span of its own and no whitespace is left outside
/// quotes. Not for `cmd.exe`, which parses its own command line
/// ([`cmd_double_quoted`]).
pub fn msvc_argv_quoted(value: &str) -> String {
    if !value.is_empty() && !value.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in value.chars() {
        if c == '\\' {
            backslashes += 1;
        } else {
            if c == '"' {
                out.extend(std::iter::repeat_n('\\', backslashes + 1));
            }
            backslashes = 0;
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
    out
}

/// The manager family a package manager name belongs to: everything before the
/// first `-`.
///
/// `brew`, `brew-tap` and `brew-cask` are three registered managers over ONE
/// binary and one prefix. A sub-manager has no bootstrap of its own, answers
/// `is_available()` with its parent's, and is stranded by its parent's removal
/// — so the family, not the name, is the unit that three separate surfaces
/// have to agree on: the planner pairing a sub-manager's install with its
/// parent's bootstrap, the CLI's stranded-install warning, and the concurrent
/// `Packages` dispatch, whose lane must be the binary rather than the name or
/// three `brew` processes run at once.
///
/// One action lanes on somebody else's family: a `ManagerAction::Provision`
/// takes its `via`'s, because the command that runs is the mediator's
/// (`provision npm via apt` is an `apt-get install`) and two provisions
/// mediated by one system manager, laned on their own names, hold that
/// manager's lock against each other.
///
/// Never applied where the manager is NAMED rather than serialized: the phase
/// tree's action subjects, the journal's `resource_id`, every other persisted
/// or `-o json` string, and the availability sub-gate (`Slot::drains`, which
/// asks the registry whether a manager needs bootstrapping) all keep the
/// REGISTERED name — those surfaces have to say the manager the user declared,
/// and `brew-cask` is not `brew`. The one display exception is the
/// blocked-action wait bar, which names the LANE on purpose: an action held
/// back by a running `brew` is waiting on brew, and `waiting on brew-cask`
/// would name something that is not in the way.
#[must_use]
pub fn manager_family(manager: &str) -> &str {
    manager.split('-').next().unwrap_or(manager)
}

/// Render a byte count for a human, at the largest scale that keeps it under
/// four digits.
///
/// The single byte-size renderer for the whole workspace: `cfgd upgrade` sizes
/// a release asset, `cfgd backup list --snapshots` sizes a snapshot, and a
/// backup group's snapshot line sizes the artifact it just wrote. Two surfaces
/// of one binary reporting `1.5 MB` and `1.5 MiB` for the same number is
/// exactly the consumer-facing drift the output conventions exist to stop.
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// A stored lowercase word raised to the sentence case a human surface renders
/// it in (`recommended` → `Recommended`, `accepted` → `Accepted`).
///
/// The ONE such lift, because the alternative is `to_uppercase()`: `cfgd decide
/// accept --all` shouted `✓ ACCEPTED 1 item` at a reader nothing else in the
/// product shouts at. The stored literal never changes — this is display only.
pub fn sentence_case(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The ONE rendering of a yes/no fact in a human column, and the reason `-`
/// means exactly one thing everywhere: NOT KNOWN.
///
/// `Some(true)` → `yes`, `Some(false)` → `no`, `None` → `-`. Columns that
/// spelled a false as `-` (a profile's `Active`, a module's) made an answered
/// question indistinguishable from an unanswerable one, which is precisely the
/// distinction `source list`'s `Signed` column exists to draw: a source whose
/// HEAD commit is unsigned and a source whose checkout cfgd could not read are
/// different facts with different fixes.
pub fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => ABSENT,
    }
}

/// The ONE token a table cell renders for a fact nothing recorded — what
/// [`yes_no`] answers for `None`, what [`crate::humanize_until_cell`] answers
/// for an unscheduled instant, and what every listing spells for a slot it
/// cannot fill. One spelling is what lets
/// `Table::without_unfillable_columns` judge a column with a single predicate;
/// a second absence word (`n/a`, an empty cell) would be a column of nothing
/// the drop rule cannot see. A PAST instant's absence reads `never` through
/// [`crate::humanize_age_cell`] and is a fact, not an absence.
pub const ABSENT: &str = "-";

/// The ONE plural rendering in the workspace, because the alternative shipped
/// for a year: `22 actions succeeded` is a program telling the reader it did
/// not bother to look at a number it is printing IN THE SAME SENTENCE. Every
/// count-carrying line — the apply/backup rollups, the daemon's notifications,
/// the plan's totals — reads from here.
///
/// English-regular nouns only (`action`, `check`, `file`, `resource`,
/// `alias`). A noun whose plural is neither `+s` nor the `-es` a sibilant
/// ending calls for has no business being formatted by a rule this small;
/// spell that one out at its call site.
pub fn pluralize(count: usize, noun: &str) -> String {
    format!("{count} {}", plural_noun(count, noun))
}

/// The noun alone, in the number `count` calls for — for a sentence that names
/// the things rather than counting them (`referenced by profiles: work, home`).
pub fn plural_noun(count: usize, noun: &str) -> String {
    if count == 1 {
        return noun.to_string();
    }
    // The same `-es` a sibilant ending calls for in the verb below
    // (`alias` -> `aliases`), read from the one predicate, so a bare `+ "s"`
    // cannot render `aliass` on one surface and `aliases` on another.
    if ends_in_sibilant(noun) {
        return format!("{noun}es");
    }
    format!("{noun}s")
}

/// Whether a word ends in a sound that takes `-es` rather than `-s`.
fn ends_in_sibilant(word: &str) -> bool {
    ["s", "x", "z", "ch", "sh"]
        .iter()
        .any(|end| word.ends_with(end))
}

/// A regular verb in the form `count` calls for: `1 resource matches`,
/// `2 resources match`.
///
/// The counterpart to [`plural_noun`] and the other half of making a counted
/// sentence read: a line that pluralizes its noun and leaves the verb behind
/// says `1 non-file action require manual review`, which is worse than the
/// `(s)` it replaced. Regular verbs only — `be` and `have` are not spelled by
/// any rule this small.
pub fn agreeing_verb(count: usize, verb: &str) -> String {
    if count != 1 {
        return verb.to_string();
    }
    // The third-person singular of a regular verb: `-es` after a sibilant or a
    // bare `o` (`match` → `matches`, `go` → `goes`), `-ies` for a consonant
    // followed by `y` (`apply` → `applies`), `-s` otherwise. A bare `+ "s"`
    // renders `matchs`.
    let sibilant = ends_in_sibilant(verb) || (verb.ends_with('o') && !verb.ends_with("oo"));
    if sibilant {
        format!("{verb}es")
    } else if verb.ends_with('y')
        && verb
            .chars()
            .nth_back(1)
            .is_some_and(|c| !matches!(c, 'a' | 'e' | 'i' | 'o' | 'u'))
    {
        format!("{}ies", &verb[..verb.len() - 1])
    } else {
        format!("{verb}s")
    }
}

/// The ONE separator between free-text clauses a surface joins into one line.
///
/// A comma joins members a reader can tell apart by the comma alone: names,
/// identifiers, paths, a count and its noun. A CLAUSE carries punctuation of its
/// own: `3 of 5 sources, 1 skipped` is one fact, and `, ` glues it to the next
/// fact into `3 of 5 sources, 1 skipped, local repo not pulled`, three items
/// where the run reported two. A semicolon is the boundary a comma cannot be,
/// so every joiner whose members are sentences, `Display`ed errors, or
/// `format!`s carrying commas reads from here and none spells `"; "` itself.
///
/// The rule is about the MEMBERS: a list of package names on
/// the same report keeps its comma, because no name can hold one.
pub fn join_clauses(clauses: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    const SEPARATOR: &str = "; ";
    let mut iter = clauses.into_iter();
    let Some(first) = iter.next() else {
        return String::new();
    };
    // No capacity hint: a streaming iterator cannot state a total without a
    // second pass, and a hint sized from the first member alone would read as
    // one the whole join has. The growth is amortized instead.
    let mut out = String::new();
    out.push_str(first.as_ref());
    for clause in iter {
        out.push_str(SEPARATOR);
        out.push_str(clause.as_ref());
    }
    out
}

/// Escape a string for safe inclusion in XML/plist content (single pass).
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Map a raw boolish env-var value to the canonical `"true"`/`"false"` clap's
/// `BoolishValueParser` accepts. Case-insensitive: TRUE = {1, y, yes, t, true,
/// on}, FALSE = {0, n, no, f, false, off}. Returns `None` for anything else,
/// so a genuinely-invalid value still surfaces as a validation error at
/// whichever call site parsed it rather than being silently coerced.
///
/// Shared by the `cfgd` binary crate's env pre-normalization (rewriting
/// `CFGD_QUIET=1` to `"true"` before clap parses it) and the `cfgd` library
/// crate's own manual reads of a boolean env var not bound to a clap field
/// (`CFGD_USAGE_HINTS`, read by `cli::resolve_hints_enabled`) — the two are
/// separate crate compilations, so a `cfgd-core` helper is what lets them
/// agree on one accept-set instead of drifting into two.
pub fn canonical_bool_str(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "y" | "yes" | "t" | "true" | "on" => Some("true"),
        "0" | "n" | "no" | "f" | "false" | "off" => Some("false"),
        _ => None,
    }
}

/// The ONE absence vocabulary this workspace renders, so three call sites
/// naming the same kind of gap never drift into three different spellings.
/// The choice is about WHAT is absent, not how badly:
/// - [`Absence::NotInstalled`] — could exist on this machine (a package a
///   manager reports it does not have)
/// - [`Absence::Missing`] — the user's own config DECLARED it and it is not
///   on disk (a file, a resource an apply expected to find)
/// - [`Absence::NotFound`] — a LOOKUP came back empty (searching a registry,
///   resolving a name/id that matches nothing)
///
/// `Display` renders the bare word so a caller composes it into a longer
/// sentence (``format!("{} — run `cfgd source update`", Absence::NotFound)``);
/// reach for [`Absence::as_str`] where a `&'static str` is required directly
/// (a `.qualifier(...)` or `.detail(...)` call that takes `impl Into<String>`
/// accepts either).
///
/// `as_str`'s three literals are also a WIRE CONTRACT: `cli/diff.rs` writes
/// `Absence::Missing` into a `-o json` `shape` field a consumer may match on,
/// and `compliance/mod.rs` writes `Absence::{NotInstalled,Missing}` into a
/// `ComplianceCheck.detail` that `snapshot_content_hash` digests to decide
/// whether a machine changed — so a reword here changes both what an
/// external `-o json` matcher sees and what every daemon in a fleet reports
/// on its very next tick, for machines that did not actually change.
/// `absence_literals_are_a_pinned_wire_contract` in this file's test module
/// pins the three literals byte-for-byte; touching one means updating that
/// test deliberately, not by accident, and auditing both consumers.
///
/// A fourth absence-shaped phrase in the same family but answering a DIFFERENT
/// question — "not cached", a source cache miss rather than "does this exist" —
/// stays outside the enum on purpose. Widening it to catch every such phrase
/// would blur the three questions it exists to keep separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    NotInstalled,
    Missing,
    NotFound,
}

impl Absence {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Absence::NotInstalled => "not installed",
            Absence::Missing => "missing",
            Absence::NotFound => "not found",
        }
    }
}

impl std::fmt::Display for Absence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The two `expected` words a package PRESENCE drift row carries, and so the
/// whole vocabulary distinguishing one from a package VERSION row, whose
/// `expected` is the declared floor instead.
///
/// They are stored operands like [`Absence::as_str`]'s literals, written by
/// every producer of the row shape and read back by
/// [`crate::output::drift_terse_cause`] to word the row without re-parsing
/// either operand — a packaging grammar (`0.10.2_1`, `2:8.2.3995-1ubuntu2`) is
/// a version its own manager compares and the shared parser cannot.
pub const PACKAGE_WANT_INSTALLED: &str = "installed";
/// The removal half of [`PACKAGE_WANT_INSTALLED`]'s pair.
pub const PACKAGE_WANT_ABSENT: &str = "absent";

/// Whether a package drift row's `expected` word came from the PRESENCE pass
/// rather than the declared-floor one — the one reading of the pair above.
///
/// Two callers ask it for two reasons and must not answer differently: a
/// surface filing rows by shape (`cli::live_drift::is_presence_package_row`)
/// would render a package the machine HAS under the presence pass's
/// `not installed` wording, and [`crate::output::drift_terse_cause`] would
/// word a missing package as a version mismatch.
#[must_use]
pub fn is_package_presence_want(expected: &str) -> bool {
    matches!(expected, PACKAGE_WANT_INSTALLED | PACKAGE_WANT_ABSENT)
}

/// What a string being stripped holds, which decides where a URL in it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// One URL: whitespace is part of it.
    OneUrl,
    /// Text that may name URLs: whitespace ends each.
    Text,
}

/// `url`, one URL cfgd was given, as a report renders it: the same string
/// without its userinfo.
///
/// A git remote may legitimately carry credentials in its authority
/// (`https://user:ghp_xxx@github.com/acme/config.git`), and cfgd stores what
/// the author declared. Every surface naming a source, a registry or a module's
/// origin renders that string, so the token reaches a terminal scrollback, a
/// CI log, an MCP client and a pasted bug report. The stored value and the
/// value cfgd clones from keep the URL whole; everything cfgd prints, the
/// `-o json` payload included, is stripped ([`strip_json_urls`]).
///
/// Whitespace is data here, so `https://user:my pass@host/x` loses its password
/// whole. Text that names URLs goes through [`display_urls_in`], and a declared
/// value that may be either through [`display_url_value`].
///
/// The strip reads the text without parsing a URL. cfgd accepts
/// shapes no parser agrees on — `git@github.com:acme/config.git` (scp-like, no
/// scheme), a bare `owner/repo` shorthand, a local directory — and a parse that
/// refuses one of those would have to fall back to rendering the raw string,
/// which is the leak. An authority is the span between `://` and the first `/`
/// after it, where libgit2 ends it too, so a password holding a raw
/// `#` or `?` is inside. Text after the first `:` of the host part that is no
/// port is a password cut by a raw `/` when an `@` stands further on,
/// and the authority runs on to the host after the last `@`. A number is no port
/// over 65535, or after a name with no dot where a host with a path or a port
/// follows a later `@`. An empty port is kept after a Windows drive (`file://C:/x`).
/// `user:p@ss/w0rd@host/x` runs on too, where `ss` is no certain host and the
/// text after a later `@` is one with a path or a port. So does `https://tok/en@host/x`,
/// where `tok` has no dot. An `@` after a repository's `.git` names a tag.
///
/// A one-line list with no blank in it stays whole where its next member is a
/// URL or names a version (`["https://h:8443","a/b@1"]`).
///
/// An authority with no scheme (`//user:pass@host/x`, how Git for Windows
/// repeats a `file://` remote) is stripped too. It starts the text or follows a
/// blank, a quote or a bracket, so an `//` inside a path is none. A `//` comment
/// has a blank after it, or an `@` in parentheses (`//TODO(me@a.test)`), and
/// stays; `//me@a.test` reads as a remote and is stripped. A Windows WebDAV share
/// (`//server@SSL/x`, `//server@8080/x`) names a port after its `@`, and stays.
/// A string with no `//` is returned unchanged: an address in prose, and an
/// scp-like remote, whose `git@` is the account ssh logs in as and can hold no
/// password.
#[must_use]
pub fn display_url(url: &str) -> String {
    without_userinfo(url, Holds::OneUrl)
}

/// [`display_url`] over every URL that `text` names, a tool's output or an
/// error, where whitespace ends each.
///
/// A quoted URL's authority also ends at its closing quote; userinfo is whatever
/// precedes the last `@` inside it. A quote ends nothing while an `@` after it
/// may still close a userinfo, and the text in between is dropped.
///
/// Text about a remote the caller knows goes through `display_output_naming`,
/// which removes that remote's userinfo first, blanks included.
#[must_use]
pub fn display_urls_in(text: &str) -> String {
    without_userinfo(text, Holds::Text)
}

/// A declared value or setting name as a report renders it: [`display_url`]
/// where it is one URL, a prefix such as git's `url.<base>.insteadOf` or quotes
/// around the whole included, and [`display_urls_in`] for anything else.
#[must_use]
pub fn display_url_value(value: &str) -> String {
    for quote in ['"', '\''] {
        let inner = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote));
        if let Some(inner) = inner.filter(|inner| !inner.contains(quote)) {
            return format!("{quote}{}{quote}", display_url_value(inner));
        }
    }
    let is_one_url = value.split_once("//").is_some_and(|(before, _)| {
        !before.contains(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '`' | '(' | '[' | '{' | '<' | ',' | ';' | '|'
                )
        })
    });
    match is_one_url {
        true => display_url(value),
        false => display_urls_in(value),
    }
}

/// What each of `names` is printed as: [`display_url_value`], numbered from the
/// second on (`… (2)`) where names that differ in their credentials alone would
/// read the same. A name that holds none keeps its own spelling.
#[must_use]
pub fn display_url_names<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<&'a str, String> {
    let mut named: Vec<(bool, &str, String)> = names
        .into_iter()
        .map(|name| (name, display_url_value(name)))
        .map(|(name, shown)| (shown != name, name, shown))
        .collect();
    named.sort_unstable();
    named.dedup();
    let mut taken = HashSet::new();
    named
        .into_iter()
        .map(|(_, name, shown)| {
            let mut unique = shown.clone();
            let mut nth = 1;
            while !taken.insert(unique.clone()) {
                nth += 1;
                unique = format!("{shown} ({nth})");
            }
            (name, unique)
        })
        .collect()
}

/// Whether the text before a URL's first `/` is `[userinfo@]host[:port]`, an empty
/// port included. ssh takes an IPv6 address with no brackets, and a zone after it
/// (`fe80::1%eth0`), so one is a host.
pub(crate) fn is_an_authority(text: &str) -> bool {
    let host = text.rsplit_once('@').map_or(text, |(_, host)| host);
    let address = host.split('%').next().unwrap_or_default();
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        return true;
    }
    let after_host = match host.strip_prefix('[') {
        Some(address) => address.split_once(']').map(|(_, rest)| rest),
        None => Some(host.find(':').map_or("", |colon| &host[colon..])),
    };
    after_host.is_some_and(|rest| match rest.strip_prefix(':') {
        Some(port) => {
            port.is_empty()
                || port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
        }
        None => rest.is_empty(),
    })
}

/// Whether two URLs name one remote. The credentials in a URL do not name it.
///
/// An authority ends where git ends it: at the first `/`, and over http at a `?` or
/// a `#` too. A URL whose text before it is none, a password with a raw `/` in it, is
/// compared as [`display_url`] prints it, so correcting that password does not change
/// the remote.
#[must_use]
pub fn is_same_remote(a: &str, b: &str) -> bool {
    let bare = |url: &str| {
        let (scheme, after) = url.split_once("://")?;
        let over_http = matches!(scheme, "http" | "https");
        let authority = after
            .split(|c| c == '/' || over_http && matches!(c, '?' | '#'))
            .next()?;
        let host =
            is_an_authority(authority).then(|| authority.rfind('@').map_or(0, |at| at + 1))?;
        Some(format!("{scheme}://{}", &after[host..]))
    };
    let named = |url: &str| bare(url).unwrap_or_else(|| display_url(url));
    named(a) == named(b)
}

fn without_userinfo(text: &str, holds: Holds) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(slashes) = rest.find("//") {
        let (before, after) = rest.split_at(slashes + "//".len());
        shown.push_str(before);
        rest = after;
        let has_scheme = before.ends_with("://");
        if !has_scheme && !opens_an_authority(&shown) {
            continue;
        }
        let whole = authority_end(before, after, holds);
        let end = match holds {
            Holds::OneUrl => None,
            Holds::Text => closing_quote(before, &after[..whole]),
        }
        .unwrap_or(whole);
        if let Some((userinfo, host)) = after[..end].rsplit_once('@')
            && (has_scheme
                || !(userinfo.is_empty()
                    || userinfo.contains('(') && host.contains(')')
                    || names_a_webdav_port(userinfo, host)))
        {
            rest = &after[userinfo.len() + 1..];
        }
    }
    shown.push_str(rest);
    shown
}

/// Where the authority that `after` starts with ends, a closing quote aside.
/// `scheme` is the text before it, its `//` included. The rule is
/// [`display_url`]'s. It is private to this file because it reads a tag as a host
/// where a password could hold the `/` before it: what is fetched, stored or
/// compared ends an authority at the first `/`.
fn authority_end(scheme: &str, after: &str, holds: Holds) -> usize {
    let blank_ends = |c: char| holds == Holds::Text && c.is_whitespace();
    let ends = |c: char| c == '/' || blank_ends(c);
    let end = after.find(ends).unwrap_or(after.len());
    if !after[end..].starts_with('/') {
        return end;
    }
    let word = after.split(blank_ends).next().unwrap_or_default();
    let is_over = |rest: &str| {
        rest.is_empty()
            || holds == Holds::Text
                && rest.starts_with(['"', '\'', '`', ',', ';', ')', ']', '}', '|'])
    };
    let repository = word[end..]
        .match_indices(".git")
        .map(|(at, suffix)| end + at + suffix.len())
        .find(|&at| word[at..].starts_with(['@', '/', '?']) || is_over(&word[at..]));
    let word = &word[..repository.unwrap_or(word.len())];
    let Some(last) = word.rfind('@').filter(|&at| at > end) else {
        return end;
    };
    let (userinfo, host) = after[..end].rsplit_once('@').unwrap_or(("", &after[..end]));
    // A proxy is a host and a port with no path, a shape no tag and no digest has.
    let has_a_port = |host: &str| {
        host.rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
    };
    // Before a repository's `.git`, an `@` names no tag, so a host with no dot counts.
    let opens_a_path = |text: &str| {
        text.starts_with(|c: char| c.is_ascii_alphabetic())
            && text.split_once('/').is_some_and(|(host, _)| {
                host.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
            })
    };
    let names_a_host_further_on = || {
        word[end..].split('@').skip(1).any(|text| {
            repository.is_some() && opens_a_path(text)
                || after_a_host(text).is_some_and(|rest| {
                    rest.starts_with('/')
                        || is_over(rest) && has_a_port(&text[..text.len() - rest.len()])
                })
        })
    };
    let an_address = host.strip_prefix('[').and_then(|host| host.split_once(']'));
    let holds_a_raw_slash = if let Some((_, rest)) = an_address {
        !(rest.is_empty() || rest.starts_with(':'))
    } else if let Some((name, port)) = host.split_once(':') {
        let is_a_port = if port.is_empty() {
            scheme.ends_with("file://") && name.len() == 1 && name.starts_with(char::is_alphabetic)
        } else {
            port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
                && (!userinfo.is_empty()
                    || name.contains('.')
                    || name.eq_ignore_ascii_case("localhost")
                    || !names_a_host_further_on())
        };
        !is_a_port && !starts_another_url(host, &after[end..]) && !is_listed(host, &word[end..])
    } else if userinfo.is_empty() {
        scheme.ends_with("://")
            && !scheme.ends_with("file://")
            && !host.contains(['.', '"', '\'', '`', ',', ';', ')', ']', '}', '|'])
            && !host.eq_ignore_ascii_case("localhost")
            && names_a_host_further_on()
    } else {
        // `user:p@ss/w0rd@host/x` against `user:pass@host/x@tag`: a whole host
        // further on, with a path of its own, is no tag.
        let is_a_host = after_a_host(host).is_some_and(is_over);
        userinfo.contains(':')
            && !host.eq_ignore_ascii_case("localhost")
            && !is_a_host
            && names_a_host_further_on()
    };
    if !holds_a_raw_slash {
        return end;
    }
    word[last..]
        .find(ends)
        .map_or(word.len(), |length| last + length)
}

/// The userinfo of each URL in `text`, which holds no prose around them.
fn userinfos_of(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("//").filter_map(move |(slashes, _)| {
        let (scheme, after) = text.split_at(slashes + "//".len());
        let authority = &after[..authority_end(scheme, after, Holds::OneUrl)];
        let (userinfo, _) = authority.rsplit_once('@')?;
        (!userinfo.is_empty()).then_some(userinfo)
    })
}

/// `text` without the userinfo of each URL in `urls` wherever it repeats one as
/// written. A member may hold several URLs.
pub(crate) fn without_userinfo_of(urls: &[String], text: &str) -> String {
    urls.iter()
        .flat_map(|url| userinfos_of(url))
        .fold(text.to_string(), |text, userinfo| {
            text.replace(&format!("//{userinfo}@"), "//")
        })
}

/// Whether the text cut at a `/` ran into the scheme of the next URL of a list
/// with no blank in it (`https://a.test,https://b.test/x`).
fn starts_another_url(first: &str, rest: &str) -> bool {
    rest.starts_with("//")
        && first.strip_suffix(':').is_some_and(|first| {
            ["http", "https", "ssh", "git", "file"]
                .iter()
                .any(|scheme| {
                    first.strip_suffix(scheme).is_some_and(|before| {
                        before.ends_with(|c: char| {
                            c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '|')
                        })
                    })
                })
        })
}

/// Whether `first` is a whole `host[:port]` and the next member of a list with
/// no blank in it, where every `@` in `rest` names a version
/// (`["https://h:8443","a/b@1"]`).
fn is_listed(first: &str, rest: &str) -> bool {
    first
        .find([',', ';', '"', '\''])
        .is_some_and(|at| match first[..at].split_once(':') {
            Some((_, port)) => !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
            None => true,
        })
        && rest.split('@').skip(1).all(|after| {
            let end = after
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')))
                .unwrap_or(after.len());
            after
                .strip_prefix('v')
                .unwrap_or(after)
                .starts_with(|c: char| c.is_ascii_digit())
                && after_a_host(after).is_none()
                && !after[end..].starts_with(['/', ':'])
        })
}

/// What follows the host `text` opens on, its port included, where that is
/// certainly a host: a bracketed or an IPv4 address, a dotted name whose last
/// label is a word, or any name with a port.
fn after_a_host(text: &str) -> Option<&str> {
    if let Some(address) = text.strip_prefix('[') {
        return address.split_once(']').map(|(_, rest)| {
            rest.strip_prefix(':').map_or(rest, |port| {
                port.trim_start_matches(|c: char| c.is_ascii_digit())
            })
        });
    }
    let (name, rest) = split_name(text);
    let after_port = rest
        .strip_prefix(':')
        .map(|port| port.trim_start_matches(|c: char| c.is_ascii_digit()))
        .filter(|after| after.len() + 1 < rest.len());
    let is_a_host = match name.trim_end_matches('.').rsplit_once('.') {
        Some((_, last)) => {
            (last.len() > 1 && last.starts_with(char::is_alphabetic))
                || name.parse::<std::net::Ipv4Addr>().is_ok()
        }
        None => !name.is_empty() && after_port.is_some(),
    };
    is_a_host.then(|| after_port.unwrap_or(rest))
}

/// `text` split where the host name or the single label it opens on ends.
fn split_name(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_')))
        .unwrap_or(text.len());
    text.split_at(end)
}

/// Whether `//<server>@<host>` is how Windows spells a WebDAV share: the part
/// after the `@` is `SSL`, a port, or (`server@SSL@8443`) both.
fn names_a_webdav_port(server: &str, host: &str) -> bool {
    !server.contains(':')
        && !host.is_empty()
        && (host.eq_ignore_ascii_case("ssl") || host.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether the `//` that `shown` ends on can start an authority with no scheme.
fn opens_an_authority(shown: &str) -> bool {
    shown
        .trim_end_matches('/')
        .chars()
        .next_back()
        .is_none_or(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '`' | '(' | '[' | '{' | '<' | '=' | ',' | ';' | ':' | '|'
                )
        })
}

/// What was written about `url`, without the userinfo of any URL in it.
///
/// A command can repeat `url` in a spelling [`display_urls_in`] does not know, so
/// the userinfo `url` itself carries is removed wherever it stands before an
/// `@`: whole or the user alone, as written or percent-decoded. An scp-like
/// `url` carries none, as [`display_url`] says. The text can also name a remote
/// git's own config put in place of `url`, so every other `user:password@` that
/// stands before a host goes too: a dotted name, an address, or a single label
/// that `: ` or ` (port ` follows.
pub(crate) fn display_output_naming(url: Option<&str>, text: &str) -> String {
    let userinfo = url
        .and_then(|url| userinfos_of(url).next())
        .unwrap_or_default();
    let user = userinfo.split(':').next().unwrap_or_default();
    let spellings = [
        userinfo.to_string(),
        percent_decoded(userinfo),
        user.to_string(),
        percent_decoded(user),
    ];
    let mut shown = text.to_string();
    for spelling in spellings.iter().filter(|spelling| !spelling.is_empty()) {
        shown = shown.replace(&format!("//{spelling}@"), "//");
    }
    shown = display_urls_in(&shown);
    let (whole, user_alone) = spellings.split_at(2);
    for spelling in whole.iter().filter(|spelling| !spelling.is_empty()) {
        shown = shown.replace(&format!("{spelling}@"), "");
    }
    // Every other remote loses its userinfo before the user alone goes: the user
    // can end another password, and taking its `@` would show the rest of it.
    shown = without_passwords(&shown, |_, after| opens_on_a_host(after));
    for spelling in user_alone.iter().filter(|spelling| !spelling.is_empty()) {
        shown = shown.replace(&format!("{spelling}@"), "");
    }
    shown
}

/// [`display_urls_in`] over what any command wrote, with the `user:password@` ssh and
/// git put before a host removed too: they name a remote that way, with no `//`.
///
/// Other commands write the same shape for what is no credential
/// (`serviceAccount:bot@proj.test`, `npm:left-pad@latest`), so it is removed
/// only in the sentences ssh and git write it in.
pub(crate) fn display_command_output(text: &str) -> String {
    without_passwords(&display_urls_in(text), |before, after| {
        let rest = match after.strip_prefix('[') {
            Some(address) => address.split_once(']').map_or("", |(_, rest)| rest),
            None => split_name(after).1,
        };
        before.ends_with("unable to connect to ")
            || [": Permission denied", "'s password", " (port "]
                .iter()
                .any(|said| rest.starts_with(said))
    })
}

/// `text` without each `user:password@` whose surroundings `names_a_remote`
/// accepts, given the text before the userinfo and the text after its `@`. A
/// Windows path (`C:/Users/me@a.test`) has the shape and is none.
fn without_passwords(text: &str, names_a_remote: impl Fn(&str, &str) -> bool) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut read = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let start = word.len()
            - word
                .trim_start_matches(['"', '\'', '`', '(', '[', '{', '<'])
                .len();
        let host = word.rfind('@').map(|at| at + 1).filter(|&host| {
            word.get(start..host - 1)
                .and_then(|userinfo| userinfo.split_once(':'))
                .is_some_and(|(user, password)| {
                    !user.is_empty()
                        && !user.contains(['/', '"', '\''])
                        && !user.eq_ignore_ascii_case("mailto")
                        && !password.is_empty()
                        && !password.starts_with("//")
                        && !(user.len() == 1 && password.starts_with(['/', '\\']))
                })
                && names_a_remote(&text[..read + start], &text[read + host..])
        });
        match host {
            Some(host) => {
                shown.push_str(&word[..start]);
                shown.push_str(&word[host..]);
            }
            None => shown.push_str(word),
        }
        read += word.len();
    }
    shown
}

fn opens_on_a_host(text: &str) -> bool {
    let (name, rest) = split_name(text);
    after_a_host(text).is_some()
        || !name.is_empty()
            && !name.contains('.')
            && (rest == ":" || rest.starts_with(": ") || rest.starts_with(" (port "))
}

/// `text` with every `%XX` replaced by the byte it stands for.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |offset: usize| {
            let digit = char::from(*bytes.get(at + offset)?).to_digit(16)?;
            u8::try_from(digit).ok()
        };
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (hex(1), hex(2))
        {
            decoded.push(high * 16 + low);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Where the quote opened right before `scheme` (`https://`, or the bare `//` of
/// an authority with none) closes inside `authority`: that
/// quote again, unescaped, with punctuation or nothing after it, and a complete
/// `[userinfo@]host[:port]` before it.
fn closing_quote(scheme: &str, authority: &str) -> Option<usize> {
    let quote = scheme
        .trim_end_matches('/')
        .trim_end_matches(':')
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .chars()
        .next_back()
        .filter(|c| matches!(c, '"' | '\'' | '`'))?;
    authority
        .match_indices(quote)
        .map(|(at, _)| at)
        .find(|&at| {
            let (before, after) = (&authority[..at], &authority[at + 1..]);
            // `user:secret` with no `@` yet reads as a host whose port is no number:
            // the quote is then part of the password.
            let whole = before.contains('@')
                || before
                    .rsplit_once(':')
                    .is_none_or(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()));
            // An `@` further on closes a userinfo this quote is inside, unless what
            // follows it is no `host[:port]`, as in `git@host:path`.
            let userinfo_goes_on = after.split('@').skip(1).any(|host| {
                let host = host.split(quote).next().unwrap_or_default();
                host.starts_with('[')
                    || host.split_once(':').is_none_or(|(_, port)| {
                        port.chars().next().is_none_or(|c| c.is_ascii_digit())
                    })
            });
            whole
                && !userinfo_goes_on
                && !before.ends_with('\\')
                && after
                    .chars()
                    .next()
                    .is_none_or(|c| matches!(c, ',' | ':' | ';' | ')' | ']' | '}'))
        })
}

/// [`display_url_value`] over every string and key of a payload about to be
/// printed. Two keys that would read the same are told apart as
/// [`display_url_names`] does, so no entry is lost.
pub fn strip_json_urls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) if s.contains("//") => *s = display_url_value(s),
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_json_urls),
        serde_json::Value::Object(map) => {
            map.values_mut().for_each(strip_json_urls);
            if map.keys().any(|key| key.contains("//")) {
                let declared = std::mem::take(map);
                let names = display_url_names(declared.keys().map(String::as_str));
                *map = declared
                    .iter()
                    .map(|(key, value)| (names[key.as_str()].clone(), value.clone()))
                    .collect();
            }
        }
        _ => {}
    }
}

/// [`strip_json_urls`] for a declared YAML value, its keys kept in their order.
pub fn strip_yaml_urls(value: &mut serde_yaml::Value) {
    use serde_yaml::Value;
    match value {
        Value::String(s) if s.contains("//") => *s = display_url_value(s),
        Value::Sequence(items) => items.iter_mut().for_each(strip_yaml_urls),
        Value::Mapping(map) => {
            map.values_mut().for_each(strip_yaml_urls);
            if map
                .keys()
                .any(|key| key.as_str().is_some_and(|key| key.contains("//")))
            {
                let declared = std::mem::take(map);
                let names = display_url_names(declared.keys().filter_map(Value::as_str));
                *map = declared
                    .iter()
                    .map(|(key, value)| {
                        let shown = key.as_str().and_then(|key| names.get(key));
                        (
                            shown.map_or_else(|| key.clone(), |key| Value::String(key.clone())),
                            value.clone(),
                        )
                    })
                    .collect();
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point of the helper is that a member carrying a comma of its
    /// own stays one item, so the pin joins exactly that shape and reads the
    /// separator back.
    #[test]
    fn join_clauses_separates_members_a_comma_could_not() {
        assert_eq!(
            join_clauses(["3 of 5 sources, 1 skipped", "local repo not pulled"]),
            "3 of 5 sources, 1 skipped; local repo not pulled"
        );
        // One member is the whole string: nothing is appended to a list of one.
        assert_eq!(join_clauses(["only this"]), "only this");
        // An empty list renders the empty string: no separator either.
        assert_eq!(join_clauses(Vec::<String>::new()), "");
        // Owned members and borrowed ones reach the same bytes.
        assert_eq!(
            join_clauses(vec!["a, b".to_string(), "c".to_string()]),
            join_clauses(["a, b", "c"])
        );
    }

    #[test]
    fn display_url_strips_userinfo_and_leaves_every_other_shape_alone() {
        assert_eq!(
            display_url("https://user:ghp_token@github.com/acme/config.git"),
            "https://github.com/acme/config.git"
        );
        assert_eq!(
            display_url("https://token@github.com/acme/config.git"),
            "https://github.com/acme/config.git"
        );
        // No userinfo, and the path survives whole.
        assert_eq!(
            display_url("https://github.com/acme/config.git"),
            "https://github.com/acme/config.git"
        );
        // An authority with no path at all still strips.
        assert_eq!(
            display_url("https://u:p@example.test"),
            "https://example.test"
        );
        // A query or fragment ends the authority the same way a slash does.
        assert_eq!(
            display_url("https://u:p@example.test?ref=main"),
            "https://example.test?ref=main"
        );
        // No scheme: an scp-like remote, a shorthand and a local path are
        // returned verbatim, `git@host` included.
        assert_eq!(
            display_url("git@github.com:acme/config.git"),
            "git@github.com:acme/config.git"
        );
        assert_eq!(display_url("acme/config"), "acme/config");
        assert_eq!(display_url("/srv/config"), "/srv/config");
        // An `@` in the PATH is not userinfo.
        assert_eq!(
            display_url("https://example.test/acme@2/config.git"),
            "https://example.test/acme@2/config.git"
        );
        // Text naming URLs: every one is stripped, and a quote inside a
        // password ends nothing.
        assert_eq!(
            display_urls_in("fetch 'https://u:p@a.test/x' failed; see http://t'k@b.test"),
            "fetch 'https://a.test/x' failed; see http://b.test"
        );
        assert_eq!(
            display_urls_in("could not read Password for 'https://ghp_token@a.test'"),
            "could not read Password for 'https://a.test'"
        );
    }

    /// libgit2 ends an authority at `/` alone, so the first rows are URLs that
    /// clone. git refuses a raw `/` in a password and repeats the URL.
    #[test]
    fn display_url_strips_a_password_holding_a_raw_delimiter() {
        for (text, shown) in [
            (
                "https://deploy:s3#cr3t@h.test/x.git",
                "https://h.test/x.git",
            ),
            (
                "https://deploy:s3?cr3t@h.test/x.git",
                "https://h.test/x.git",
            ),
            ("https://s3#cr3t@h.test", "https://h.test"),
            ("https://u:s3/cr3t@h.test/x.git", "https://h.test/x.git"),
            ("https://u:s3/cr/3t@h.test:8443/x", "https://h.test:8443/x"),
            ("https://u:s3/c@r3t@h.test", "https://h.test"),
            ("https://u:12:s3/cr3t@h.test/x", "https://h.test/x"),
            ("https://u:s3]/cr3t@h.test/x", "https://h.test/x"),
            ("//u:s3/cr3t@h.test/x", "//h.test/x"),
            ("https://me@a.test:s3/cr3t@h.test/x", "https://h.test/x"),
            // A complete userinfo before the `/` leaves the path alone.
            ("https://u:p@h.test/x@v1", "https://h.test/x@v1"),
            ("https://u:p@h.test:8080/x@v1", "https://h.test:8080/x@v1"),
            ("https://u:p@[::1]/x@v1", "https://[::1]/x@v1"),
            (
                "unable to access 'https://u:s3/cr3t@h.test/x.git/': URL rejected",
                "unable to access 'https://h.test/x.git/': URL rejected",
            ),
            (
                "'https://u:s3/cr3t@h.test': see me@a.test",
                "'https://h.test': see me@a.test",
            ),
            // A password that starts with the `/`, or holds a `:` before it.
            (
                "https://deploy:/s3cret@h.test/x.git",
                "https://h.test/x.git",
            ),
            ("https://deploy:a:12/b@h.test/x.git", "https://h.test/x.git"),
            ("https://deploy:a:/b@h.test/x.git", "https://h.test/x.git"),
            ("https://deploy::/b@h.test/x.git", "https://h.test/x.git"),
            ("https://deploy:%2Fa/b%40@h.test/x", "https://h.test/x"),
            ("https://deploy:/s3cret@nas/x", "https://nas/x"),
            (
                "https://deploy:/s3cret@[::1]:8080/x",
                "https://[::1]:8080/x",
            ),
            ("https://host:/x@v1", "https://v1"),
            ("https://h:/x@v1", "https://v1"),
            ("https://d:/s3cret@h.test/y.git", "https://h.test/y.git"),
            // One that opens on digits and a `/`.
            ("https://deploy:5/8CH@h.test/x.git", "https://h.test/x.git"),
            (
                "https://deploy:5/8CH@h.test/x.git@v1",
                "https://h.test/x.git@v1",
            ),
            ("https://bot:5/pw@h/x.git@v1", "https://h/x.git@v1"),
            ("https://bot:5/pw@nas/t/x.git", "https://nas/t/x.git"),
            (
                "https://aGVs/bG8@nas:3000/t/x.git",
                "https://nas:3000/t/x.git",
            ),
            (
                "http://deploy:5/8CH@proxy.corp.test:3128",
                "http://proxy.corp.test:3128",
            ),
            (
                "http://deploy:5/8CH@proxy.corp.test:3128/",
                "http://proxy.corp.test:3128/",
            ),
            ("http://deploy:5/8CH@proxy:3128", "http://proxy:3128"),
            (
                "http://u:p@ss/w0rd@proxy.corp.test:3128",
                "http://proxy.corp.test:3128",
            ),
            (
                "https://aGVs/bG8rd29@git.corp.test/x.git",
                "https://git.corp.test/x.git",
            ),
            ("https://deploy:65536/8CH@nas", "https://nas"),
            ("https://a.b:65536/8CH@nas", "https://nas"),
            ("https://nas:8443/me@a.test/x", "https://a.test/x"),
            ("https://nas/me@a.test/x", "https://a.test/x"),
            // What follows a host name is no part of one.
            (
                "https://u:P@ss.word!/1@h.test/x.git",
                "https://h.test/x.git",
            ),
            ("https://[a]b:c/1@h.test/x.git", "https://h.test/x.git"),
            ("https://u:12,s3/cr3t@h.test/x@v1", "https://v1"),
            ("https://u:12,s3/cr3t@10.0.0.7", "https://10.0.0.7"),
            ("https://u:12,s3/cr3t@nas/x", "https://nas/x"),
            // One that holds an `@` and then a `/`.
            ("https://u:p@ss/w0rd@h.test/x", "https://h.test/x"),
            ("https://u:p@s.s/w0rd@h.test/x", "https://h.test/x"),
            ("https://u:p@ss/w0rd@nas:8443/x", "https://nas:8443/x"),
            ("https://u:p@ss/w0rd@10.0.0.7/x", "https://10.0.0.7/x"),
            ("https://u:p@ss/w0rd@[::1]/x", "https://[::1]/x"),
            // The same shape with a tag or an address in the path.
            ("https://u:p@git/team/x.git@v1", "https://git/team/x.git@v1"),
            ("https://u:p@git/x@v1.2/y", "https://git/x@v1.2/y"),
            (
                "https://u:p@localhost/me@a.test/x",
                "https://localhost/me@a.test/x",
            ),
            (
                "https://u:p@h.test/me@a.test/x",
                "https://h.test/me@a.test/x",
            ),
            ("https://me@git/me@a.test/x", "https://git/me@a.test/x"),
            ("https://u:@h.test/x@v1", "https://h.test/x@v1"),
            ("https://u:p%2Fw%40@h.test/x@v1", "https://h.test/x@v1"),
            ("https://u:p@[::1]:8080/x@v1", "https://[::1]:8080/x@v1"),
            (
                "[https://u:p@a.test,https://v:q@b.test/x@v1]",
                "[https://a.test,https://b.test/x@v1]",
            ),
            // A tag after such a URL goes with the password: its `@` is the last.
            ("https://u:s3/cr3t@h.test/x@v1", "https://v1"),
        ] {
            assert_eq!(display_urls_in(text), shown, "{text}");
            if !text.contains(' ') {
                assert_eq!(display_url_value(text), shown, "{text}");
            }
        }
        for kept in [
            "https://h:8080/x@v1",
            "https://h/x@v1",
            "https://[::1]/x@v1",
            "https://[::1]:8080/x@v1",
            "https://h:abc/x and me@a.test",
            "file:///srv/a:b/x@v1",
            "file://C:/srv/x@v1",
            "https://h/x?y=a@b#c@d",
            "https://h.test:8443/me@a.test/x",
            "https://h.test:8443/x?to=me@a.test",
            "https://localhost/me@a.test/x",
            "file://nas/me@a.test/x",
            "file://C:/Users/me@corp.test/x",
            "git@h.test:acme/x@v1",
            // A one-line list with no blank in it.
            "[https://h:8443,x/y@1]",
            r#"["https://h:8443","a/b@1"]"#,
            r#"["https://h:8443","a/b@1","c/d@v2.0"]"#,
            r#"{"url":"https://h.test","ref":"a/b@1"}"#,
            "[https://a.test,https://b.test/x@v1]",
            "[https://a.test:8443,https://b.test/x@v1]",
            r#"{"https://a.test":"https://b.test/x@v1"}"#,
            "https://localhost:8443/me@a.test/x",
            "https://git:80/x@v1.2/y",
        ] {
            assert_eq!(display_urls_in(kept), kept);
            if !kept.contains(' ') {
                assert_eq!(display_url_value(kept), kept);
            }
        }
    }

    #[test]
    fn two_urls_name_one_remote_when_only_their_credentials_differ() {
        for (a, b, same) in [
            ("https://u:one@h.test/x", "https://u:two@h.test/x", true),
            ("https://u:one@h.test/x", "https://h.test/x", true),
            ("https://h.test/x", "https://h.test/y", false),
            ("https://u:s3/one@h.test/x", "https://u:two@h.test/x", true),
            ("https://u:s3/one@h.test/x", "https://u:two@g.test/x", false),
            ("git@h.test:a/b", "git@h.test:a/b", true),
            ("git@h.test:a/b", "git@other.test:a/b", false),
            // The `@` is in the path, so the hosts differ.
            (
                "https://gitea:3000/@scope/x.git",
                "https://scope/x.git",
                false,
            ),
            ("ssh://2001:db8::5/me@a.test/x", "ssh://a.test/x", false),
            ("ssh://git@2001:db8::5/x", "ssh://2001:db8::5/x", true),
            // git hands ssh all the text before the `/`.
            ("ssh://dom#me@h.test/x", "ssh://h.test/x", true),
            ("ssh://u?q@h.test/x", "ssh://h.test/x", true),
            ("ssh://u?q@h.test/x", "ssh://u?q@g.test/x", false),
            // Over http a `?` or a `#` ends a host as a `/` does.
            ("https://a.test?@b.test/x", "https://b.test/x", false),
            ("http://a.test?@b.test/x", "http://b.test/x", false),
            ("http://a.test#@b.test/x", "http://b.test/x", false),
            (
                "http://u:one@a.test?@b.test/x",
                "http://a.test?@b.test/x",
                true,
            ),
            (
                "https://nas/me@a.test/x",
                "https://gitea/me@a.test/x",
                false,
            ),
        ] {
            assert_eq!(is_same_remote(a, b), same, "{a} {b}");
        }
    }

    /// Text on the far side of a quoted URL's closing quote survives, and a quote
    /// or comma that may belong to a password never exposes the rest of it.
    #[test]
    fn display_urls_in_ends_a_quoted_url_at_its_closing_quote() {
        for (text, shown) in [
            (r#"["https://a.test","x"]"#, r#"["https://a.test","x"]"#),
            (
                r#"{"https://u:p@a.test:8443":"git@b.test:c/d"}"#,
                r#"{"https://a.test:8443":"git@b.test:c/d"}"#,
            ),
            (
                "tried ('https://a.test','git@b.test:c/d')",
                "tried ('https://a.test','git@b.test:c/d')",
            ),
            ("https://u:p,w@a.test", "https://a.test"),
            ("https://u:p',w@a.test", "https://a.test"),
            ("'https://u:p',w@a.test'", "'https://a.test'"),
            (r#""https://u:p\",w@a.test""#, r#""https://a.test""#),
            (r#""https://u:p',w@a.test""#, r#""https://a.test""#),
            ("'https://u:12',x@a.test'", "'https://a.test'"),
            ("'https://tok',x@a.test'", "'https://a.test'"),
            ("'https://u:p@h',x@a.test'", "'https://a.test'"),
            // Two quotes in one password, and one that reads as a list.
            ("'https://tok',a',b@a.test'", "'https://a.test'"),
            ("'https://tok','b@a.test'", "'https://a.test'"),
            ("'https://tok',a',b@[::1]:80'", "'https://[::1]:80'"),
            ("'https://tok','b@a.test:8443/x'", "'https://a.test:8443/x'"),
            (
                "'https://tok',a@a.test','git@b.test:c/d'",
                "'https://a.test','git@b.test:c/d'",
            ),
            (
                "'https://tok',a',b@a.test','https://u:p@b.test/x'",
                "'https://a.test','https://b.test/x'",
            ),
        ] {
            assert_eq!(display_urls_in(text), shown, "{text}");
        }
    }

    #[test]
    fn display_urls_in_strips_an_authority_with_no_scheme() {
        for (text, shown) in [
            ("//u:p@h/x", "//h/x"),
            (
                "fatal: '//u:p@h/x' does not appear to be a git repository",
                "fatal: '//h/x' does not appear to be a git repository",
            ),
            ("remote=//tok@h", "remote=//h"),
            ("file:////u:p@h/x", "file:////h/x"),
            ("('//u:p@h','git@b.test:c/d')", "('//h','git@b.test:c/d')"),
            ("(//u:p@h)", "(//h)"),
            // Nothing tells this comment from a remote, so the strip wins.
            ("//me@a.test", "//a.test"),
            ("//bob@nas/share", "//nas/share"),
            ("//u:p@8080/x", "//8080/x"),
        ] {
            assert_eq!(display_urls_in(text), shown, "{text}");
        }
        for kept in [
            "x = 1; // ask me@a.test\n//TODO(me@a.test): later\n//@ts-check",
            "/srv/a//b@2/c",
            "https://a.test/x//b@2/c",
            "git@h.test:acme/config.git",
            "write to me@a.test",
            "//server@SSL/DavWWWRoot/x",
            "//server@ssl/DavWWWRoot/x",
            "//server@8080/x",
            "//server@SSL@8443/DavWWWRoot/x",
            "open '//server@SSL'",
        ] {
            assert_eq!(display_urls_in(kept), kept);
        }
    }

    /// Whitespace is part of a value that is one URL, and ends a URL in text.
    #[test]
    fn display_url_strips_a_password_holding_a_blank() {
        for (url, shown) in [
            (
                "https://deploy:my pass@h.test/x.git",
                "https://h.test/x.git",
            ),
            ("http://deploy:my pass@p.test:3128", "http://p.test:3128"),
            ("https://deploy:my /pa ss@h.test/x", "https://h.test/x"),
            ("//deploy:my pass@h.test/x", "//h.test/x"),
            (
                "url.https://deploy:my pass@h.test/.insteadOf",
                "url.https://h.test/.insteadOf",
            ),
            (
                "https://a.test https://u:my pass@b.test/x",
                "https://a.test https://b.test/x",
            ),
        ] {
            assert_eq!(display_url(url), shown, "{url}");
            assert_eq!(display_url_value(url), shown, "{url}");
        }
        for text in [
            "https://h.test: contact me@a.test",
            "'https://h.test:8443': see me@a.test",
        ] {
            assert_eq!(display_urls_in(text), text);
        }
        assert_eq!(
            display_url_value("see https://h.test: contact me@a.test"),
            "see https://h.test: contact me@a.test"
        );
        let url = "https://deploy:my pass@h.test/x";
        assert_eq!(
            display_output_naming(Some(url), &format!("cannot read '{url}': refused")),
            "cannot read 'https://h.test/x': refused"
        );
    }

    /// The passwords are drawn from a fixed seed, so a failure repeats.
    #[test]
    fn no_password_shows_in_any_rendering_of_a_url() {
        const ALPHABET: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=@:#?%&!$ -._~";
        const SCHEMES: [&str; 5] = ["https://", "http://", "ssh://", "git://", "//"];
        const HOSTS: [&str; 5] = [
            "host.test/a/b.git",
            "host.test",
            "host.test/",
            "host.test:3128",
            "host.test:3128/",
        ];
        // The shape that reads as a URL with no password in its path, an `@` and a
        // whole host before a `/`: `https://user:aB3@nas.de/Xy9@host.test/a/b.git`
        // against `https://user:pass@h.test/me@a.test/b.git`.
        fn names_a_host_before_a_slash(password: &str) -> bool {
            let first = password.split('/').next().unwrap_or_default();
            first.len() < password.len()
                && first.rsplit_once('@').is_some_and(|(_, host)| {
                    host.split_once(':').map_or_else(
                        || after_a_host(host) == Some(""),
                        |(name, port)| !name.is_empty() && port.parse::<u16>().is_ok(),
                    )
                })
        }
        // With no path and no port behind the host, text after a `/` reads as a
        // path: `https://user:12/Xy9@host.test` against `https://nas:8443/me@a.test`,
        // `https://user:aB3@nas/Xy9@host.test` against `https://user:pass@nas/me@a.test`.
        fn reads_as_a_path(password: &str) -> bool {
            password
                .split_once('/')
                .is_some_and(|(first, _)| first.contains('@') || first.parse::<u16>().is_ok())
        }
        let mut state = 0x5eed_u64;
        let mut below = |n: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(state >> 33).unwrap_or_default() % n
        };
        let (mut judged, mut excepted, mut bare) = (0, 0, 0);
        let mut shown_whole = Vec::new();
        while judged < 20_000 {
            let length = 8 + below(33);
            let password: String = (0..length)
                .map(|_| char::from(ALPHABET[below(ALPHABET.len())]))
                .collect();
            if password.bytes().filter(u8::is_ascii_alphanumeric).count() < 4 {
                continue;
            }
            if names_a_host_before_a_slash(&password) {
                excepted += 1;
                continue;
            }
            judged += 1;
            let leaks = |shown: &str, secret: &str| {
                (0..=secret.len() - 8).any(|at| shown.contains(&secret[at..at + 8]))
            };
            // A token is what base64 writes: no `:`, `@`, `.` or blank.
            let token: String = password
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
                .collect();
            for (scheme, host) in SCHEMES
                .iter()
                .flat_map(|scheme| HOSTS.map(|host| (*scheme, host)))
            {
                if host == "host.test" && reads_as_a_path(&password) {
                    bare += 1;
                    continue;
                }
                let mut secrets = vec![(format!("user:{password}"), password.as_str())];
                if scheme != "//" && host.ends_with(".git") && token.len() >= 8 {
                    secrets.push((token.clone(), token.as_str()));
                }
                for (userinfo, secret) in secrets {
                    let url = format!("{scheme}{userinfo}@{host}");
                    let line = format!("fatal: unable to access '{url}/': refused");
                    let mut json = serde_json::json!({ "url": url });
                    strip_json_urls(&mut json);
                    let renderings = [
                        display_url(&url),
                        display_output_naming(Some(&url), &line),
                        json.to_string(),
                    ];
                    let tagged = host
                        .ends_with(".git")
                        .then(|| display_url(&format!("{url}@v1")));
                    for shown in renderings.into_iter().chain(tagged) {
                        if leaks(&shown, secret) || !shown.contains(&format!("//{host}")) {
                            shown_whole.push(format!("{url} -> {shown}"));
                        }
                    }
                }
            }
        }
        assert!(
            shown_whole.is_empty(),
            "{} renderings show a password:\n{}",
            shown_whole.len(),
            shown_whole[..shown_whole.len().min(20)].join("\n")
        );
        // The exception stays as rare as the shape it names.
        assert!(excepted * 50 < judged, "{excepted} of {judged}");
        assert!(
            bare < judged,
            "{bare} of {} bare hosts",
            judged * SCHEMES.len()
        );
        for (password, real) in [
            ("12/Xy9", "https://nas:8443/me@a.test"),
            ("aB3@nas/Xy9", "https://user:pass@nas/me@a.test"),
        ] {
            assert!(reads_as_a_path(password), "{password}");
            assert_eq!(display_url(real), real.replacen("user:pass@", "", 1));
        }
        for (password, real) in [
            ("aB3@nas.de/Xy9", "https://user:pass@h.test/me@a.test/b.git"),
            ("aB3@nas:80/Xy9", "https://user:pass@nas:8443/me@a.test/b"),
        ] {
            assert!(names_a_host_before_a_slash(password), "{password}");
            assert_eq!(display_url(real), real.replacen("user:pass@", "", 1));
        }
    }

    /// Most rows hold a spelling [`display_url`] alone leaves in.
    #[test]
    fn output_naming_a_url_loses_its_userinfo_in_every_spelling() {
        for (text, shown) in [
            ("me@corp.test:p/w=,x@h.test:22", "h.test:22"),
            ("'u:p@h.test'", "'h.test'"),
            ("to u:p@10.0.0.7 port 22", "to 10.0.0.7 port 22"),
            ("to u:p@[::1]:22", "to [::1]:22"),
            ("a\n  u:p@h.test\tb", "a\n  h.test\tb"),
            ("C:/Users/me@corp.test/x", "C:/Users/me@corp.test/x"),
        ] {
            assert_eq!(display_output_naming(None, text), shown, "{text}");
        }
        let url = Some("https://de%70loy:s3%2Fcr3t@h.test/x.git");
        for (text, shown) in [
            ("at '//de%70loy:s3%2Fcr3t@h.test/x'", "at '//h.test/x'"),
            (r"at \\de%70loy:s3%2Fcr3t@h.test\x", r"at \\h.test\x"),
            ("for deploy:s3/cr3t@h.test", "for h.test"),
            ("for de%70loy@h.test", "for h.test"),
            ("for deploy@h.test", "for h.test"),
            ("see https://u:p@other.test/x", "see https://other.test/x"),
            // Another URL whose password ends in this one's user.
            (
                "see https://v:qdeploy@other.test/x",
                "see https://other.test/x",
            ),
            // The same with no `//`.
            ("v:qdeploy@h2.test: denied", "h2.test: denied"),
            // A remote git's config put in place of this one.
            ("u:p@other.test: denied", "other.test: denied"),
        ] {
            assert_eq!(display_output_naming(url, text), shown, "{text}");
        }
        for url in [
            "https://deploy:s3#cr3t@h.test/x.git",
            "https://deploy:s3?cr3t@h.test/x.git",
            "https://deploy:s3/cr3t@h.test/x.git",
        ] {
            let userinfo = &url["https://".len()..url.find("@h.test").unwrap()];
            assert_eq!(
                display_output_naming(Some(url), &format!("for {userinfo}@h.test")),
                "for h.test"
            );
        }
        // Decoded, the password holds both an `@` and a `/`.
        assert_eq!(
            display_output_naming(
                Some("https://u:a%40b%2Fc@h.test/x"),
                "at 'https://u:a@b/c@h.test/x'"
            ),
            "at 'https://h.test/x'"
        );
        for url in [
            None,
            Some("https://h.test/x"),
            Some("git@h.test:x"),
            Some("/srv/x"),
        ] {
            let text = "git@h.test: Permission denied (publickey).";
            assert_eq!(display_output_naming(url, text), text, "{url:?}");
        }
    }

    #[test]
    fn command_output_loses_a_password_standing_before_a_host() {
        for (text, shown) in [
            (
                "u:p@h.test: Permission denied (publickey).",
                "h.test: Permission denied (publickey).",
            ),
            (
                "me@corp.test:p/w=,x@h.test: Permission denied",
                "h.test: Permission denied",
            ),
            ("u:p@nas: Permission denied", "nas: Permission denied"),
            (
                "u:p@10.0.0.7: Permission denied",
                "10.0.0.7: Permission denied",
            ),
            ("u:p@[::1]: Permission denied", "[::1]: Permission denied"),
            ("u:p@h.test's password:", "h.test's password:"),
            ("look up u:p@nas (port 9418)", "look up nas (port 9418)"),
            (
                "fatal: unable to connect to u:p@h.test:\nh.test: refused",
                "fatal: unable to connect to h.test:\nh.test: refused",
            ),
            ("https://u:p@h.test/x", "https://h.test/x"),
        ] {
            assert_eq!(display_command_output(text), shown, "{text}");
        }
        for kept in [
            "C:/Users/me@corp.test/x",
            r"C:\Users\me@corp.test: Permission denied",
            "C:/Users/me@corp.test: Permission denied",
            "serviceAccount:x@y",
            "serviceAccount:bot@proj.iam.gserviceaccount.com",
            "- user:me@corp.test",
            "npm:foo@1.0.0-beta.rc",
            "npm:foo@latest: not found",
            "nginx:1.25@sha256: no",
            r#"["https://h:8443","a/b@1"]"#,
            r#"["user:me@corp.test","npm:a@1"]"#,
            "git@h.test: Permission denied (publickey).",
            "git@h.test:acme/config.git",
            "+ string-width@npm:string-width@4.2.3",
            "npm:left-pad@latest",
            "npm:left-pad@1.x",
            "nginx:1.25@sha256:0a1b",
            "docker.io/library/nginx:1.25@h.test",
            "https://h.test/x@v1.beta",
            "mailto:me@a.test",
            r#"{"author":"me@a.test"}"#,
            "12:30 me@a.test",
            "@ : @:@",
        ] {
            assert_eq!(display_command_output(kept), kept);
        }
    }

    #[test]
    fn strip_json_urls_reaches_every_nested_string_and_key() {
        let mut payload = serde_json::json!({
            "url": "https://u:p@a.test/x",
            "sources": [{"origin": {"url": "https://u:p@b.test"}}, 3, null],
            "git": {"url.https://u:p@c.test/.insteadOf": "https://c.test/"},
        });
        strip_json_urls(&mut payload);
        assert_eq!(
            payload,
            serde_json::json!({
                "url": "https://a.test/x",
                "sources": [{"origin": {"url": "https://b.test"}}, 3, null],
                "git": {"url.https://c.test/.insteadOf": "https://c.test/"},
            })
        );
    }

    #[test]
    fn stripping_a_map_keeps_the_entries_whose_keys_differ_in_credentials() {
        let declared = [
            ("url.https://a:p@h.test/.insteadOf", "one"),
            ("url.https://b:q@h.test/.insteadOf", "two"),
            ("url.https://h.test/.insteadOf", "three"),
        ];
        let want = [
            ("url.https://h.test/.insteadOf (2)", "one"),
            ("url.https://h.test/.insteadOf (3)", "two"),
            ("url.https://h.test/.insteadOf", "three"),
        ];
        let mut json = serde_json::json!(BTreeMap::from(declared));
        strip_json_urls(&mut json);
        assert_eq!(json, serde_json::json!(BTreeMap::from(want)));

        let mut yaml: serde_yaml::Value = declared
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect::<serde_yaml::Mapping>()
            .into();
        strip_yaml_urls(&mut yaml);
        let printed: Vec<_> = yaml
            .as_mapping()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.as_str().unwrap(), value.as_str().unwrap()))
            .collect();
        assert_eq!(printed, want);
    }

    #[test]
    fn canonical_bool_str_accepts_truthy_spellings() {
        for raw in [
            "1", "y", "yes", "t", "true", "on", "YES", "Yes", "ON", "True",
        ] {
            assert_eq!(
                canonical_bool_str(raw),
                Some("true"),
                "{raw:?} should normalize to true"
            );
        }
    }

    #[test]
    fn canonical_bool_str_accepts_falsey_spellings() {
        for raw in ["0", "n", "no", "f", "false", "off", "NO", "Off", "FALSE"] {
            assert_eq!(
                canonical_bool_str(raw),
                Some("false"),
                "{raw:?} should normalize to false"
            );
        }
    }

    #[test]
    fn canonical_bool_str_trims_surrounding_whitespace() {
        assert_eq!(canonical_bool_str("  1  "), Some("true"));
        assert_eq!(canonical_bool_str("\toff\n"), Some("false"));
    }

    #[test]
    fn canonical_bool_str_passes_through_canonical_values() {
        assert_eq!(canonical_bool_str("true"), Some("true"));
        assert_eq!(canonical_bool_str("false"), Some("false"));
    }

    #[test]
    fn canonical_bool_str_rejects_unrecognized_values() {
        // Unrecognized values return None so they remain untouched and clap's
        // bool parser still rejects them, preserving validation.
        for raw in ["garbage", "", "2", "tru", "yess", "10"] {
            assert_eq!(
                canonical_bool_str(raw),
                None,
                "{raw:?} should not be recognized as boolish"
            );
        }
    }

    #[test]
    fn absence_wording_carries_no_severity_vocabulary() {
        // The three arms are chosen by WHAT is absent — a package
        // (`NotInstalled`), a file (`Missing`), a named lookup (`NotFound`)
        // — never by how alarming the absence is. Severity is the caller's
        // `Role`; a status carrying `Role::Warn` and one carrying
        // `Role::Fail` may both pair with `Absence::NotFound`, so the arm's
        // own text must never leak a severity word that would make one of
        // those pairings read as self-escalating.
        for (arm, text) in [
            (Absence::NotInstalled, Absence::NotInstalled.as_str()),
            (Absence::Missing, Absence::Missing.as_str()),
            (Absence::NotFound, Absence::NotFound.as_str()),
        ] {
            let lower = text.to_lowercase();
            for word in ["error", "fail", "critical", "warn", "urgent"] {
                assert!(
                    !lower.contains(word),
                    "{arm:?} leaks severity vocabulary via {word:?}: {text}"
                );
            }
        }
    }

    #[test]
    fn absence_display_matches_as_str() {
        assert_eq!(
            Absence::NotInstalled.to_string(),
            Absence::NotInstalled.as_str()
        );
        assert_eq!(Absence::Missing.to_string(), Absence::Missing.as_str());
        assert_eq!(Absence::NotFound.to_string(), Absence::NotFound.as_str());
    }

    #[test]
    fn absence_literals_are_a_pinned_wire_contract() {
        // `diff.rs`'s `-o json` `shape` field and `compliance/mod.rs`'s
        // hashed snapshot `detail` field both consume `Absence::as_str()`.
        // A reword here changes an external matcher's answer and flips
        // every daemon's drift-detection hash fleet-wide — so this pin
        // exists to make that change deliberate, never an incidental find-
        // and-replace.
        assert_eq!(Absence::NotInstalled.as_str(), "not installed");
        assert_eq!(Absence::Missing.as_str(), "missing");
        assert_eq!(Absence::NotFound.as_str(), "not found");
    }

    #[test]
    fn a_count_agrees_with_its_noun_in_both_numbers() {
        assert_eq!(pluralize(1, "action"), "1 action");
        assert_eq!(pluralize(0, "action"), "0 actions");
        assert_eq!(pluralize(22, "action"), "22 actions");
        assert_eq!(plural_noun(1, "profile"), "profile");
        assert_eq!(plural_noun(2, "profile"), "profiles");
    }

    /// A noun whose sound calls for `-es` gets it, or a status table renders
    /// `2 aliass` beside the `2 files` on the row above.
    #[test]
    fn a_plural_noun_takes_the_ending_its_sound_calls_for() {
        assert_eq!(plural_noun(2, "alias"), "aliases");
        assert_eq!(plural_noun(1, "alias"), "alias");
        assert_eq!(pluralize(2, "alias"), "2 aliases");
        assert_eq!(plural_noun(2, "match"), "matches");
        assert_eq!(plural_noun(2, "box"), "boxes");
        assert_eq!(plural_noun(2, "dish"), "dishes");
        // A regular noun keeps the bare `-s`, `o` included: the verb's own
        // `go` -> `goes` rule is not a noun rule (`photo` -> `photos`).
        assert_eq!(plural_noun(2, "env var"), "env vars");
        assert_eq!(plural_noun(2, "photo"), "photos");
    }

    #[test]
    fn a_singular_verb_takes_the_ending_its_stem_calls_for() {
        // The bug this exists to prevent is a bare `+ "s"`, which renders
        // `1 resource matchs desired state`.
        assert_eq!(agreeing_verb(1, "match"), "matches");
        assert_eq!(agreeing_verb(1, "require"), "requires");
        assert_eq!(agreeing_verb(1, "name"), "names");
        assert_eq!(agreeing_verb(1, "apply"), "applies");
        assert_eq!(agreeing_verb(1, "go"), "goes");
        assert_eq!(agreeing_verb(1, "pass"), "passes");
        assert_eq!(agreeing_verb(1, "fix"), "fixes");
        assert_eq!(agreeing_verb(1, "push"), "pushes");
        assert_eq!(agreeing_verb(1, "stay"), "stays");
    }

    #[test]
    fn a_plural_verb_is_the_stem_itself() {
        for count in [0, 2, 22] {
            assert_eq!(agreeing_verb(count, "match"), "match");
            assert_eq!(agreeing_verb(count, "apply"), "apply");
        }
    }

    #[test]
    fn format_bytes_zero() {
        assert_eq!(format_bytes(0), "0 B");
    }

    #[test]
    fn format_bytes_small_value() {
        assert_eq!(format_bytes(512), "512 B");
    }

    #[test]
    fn format_bytes_just_below_kb_boundary() {
        assert_eq!(format_bytes(1023), "1023 B");
    }

    #[test]
    fn format_bytes_exact_kb_boundary() {
        assert_eq!(format_bytes(1024), "1.0 KB");
    }

    #[test]
    fn format_bytes_fractional_kb() {
        assert_eq!(format_bytes(1536), "1.5 KB");
    }

    #[test]
    fn format_bytes_just_below_mb_boundary() {
        assert_eq!(format_bytes(1048575), "1024.0 KB");
    }

    #[test]
    fn format_bytes_exact_mb_boundary() {
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn format_bytes_large_mb_value() {
        assert_eq!(format_bytes(52_428_800), "50.0 MB");
    }

    #[test]
    fn format_bytes_fractional_mb() {
        assert_eq!(format_bytes(1_572_864), "1.5 MB");
    }

    #[test]
    fn expand_env_vars_basic_and_braced() {
        let look = |n: &str| match n {
            "HOME" => Some("/h".to_string()),
            "X" => Some("v".to_string()),
            _ => None,
        };
        // $NAME, ${NAME}, and an unset $PATH (→ empty) in one value.
        assert_eq!(expand_env_vars("$HOME/bin:${X}:$PATH", &look), "/h/bin:v:");
    }

    #[test]
    fn expand_env_vars_unknown_expands_to_empty() {
        let look = |_: &str| None;
        assert_eq!(expand_env_vars("x${NOPE}y", &look), "xy");
    }

    #[test]
    fn expand_env_vars_preserves_non_references() {
        let look = |_: &str| Some("SHOULD_NOT_APPEAR".to_string());
        // `$5` (digit), a trailing `$`, and an unterminated `${` stay literal.
        assert_eq!(expand_env_vars("$5 and $", &look), "$5 and $");
        assert_eq!(expand_env_vars("a${UNCLOSED b", &look), "a${UNCLOSED b");
    }

    #[test]
    fn a_powershell_reference_names_its_variable_where_powershell_is_the_shell() {
        let look = |n: &str| (n == "PATH").then(|| r"C:\w".to_string());
        for (value, expanded) in [
            (r"C:\x;$env:PATH", r"C:\x;C:\w"),
            (r"C:\x;${ENV:PATH};z", r"C:\x;C:\w;z"),
            ("$env:NOPE.", "."),
            ("$script:PATH", ":PATH"),
            ("${env::PATH}", "${env::PATH}"),
            ("$env:", ":"),
        ] {
            assert_eq!(expand_references(value, &look, true), expanded, "{value}");
        }
    }

    /// A script gets the value a generated env file holds for the same
    /// declaration, so both read a `$` by one rule.
    #[cfg(not(windows))]
    #[test]
    fn a_value_expands_where_the_generated_file_leaves_a_reference() {
        let look = |_: &str| Some("<>".to_string());
        for literal in [
            r"C:\x;$env:PATH",
            "$ENV:Path",
            "${5}",
            "$(id)",
            "${x:-y}",
            "$5",
        ] {
            assert_eq!(expand_env_vars(literal, &look), literal);
            assert!(escape_double_quoted(literal).contains(r"\$"), "{literal}");
        }
        for (reference, expanded) in [("${env}:PATH", "<>:PATH"), ("$env/x", "<>/x")] {
            assert_eq!(expand_env_vars(reference, &look), expanded);
            assert_eq!(escape_double_quoted(reference), reference);
        }
    }

    #[test]
    fn expand_env_vars_preserves_utf8_literals() {
        let look = |n: &str| (n == "V").then(|| "→".to_string());
        assert_eq!(expand_env_vars("café $V θ", &look), "café → θ");
    }

    /// The values a hostile module would reach for, each of which historically
    /// either executed at shell start or broke the quoted region it sat in.
    /// Every per-shell quoting test below runs the whole set.
    const HOSTILE: &[(&str, &str)] = &[
        ("cmdsub", "$(id)"),
        ("backtick", "`id`"),
        ("brace_ifs", "${IFS}"),
        ("double_quote", "a\"b"),
        ("single_quote", "a'b"),
        ("trailing_backslash", "a\\"),
        ("newline", "a\nb"),
        ("var_ref", "$HOME"),
        ("arith", "$((1+1))"),
        ("brace_default", "${x:-$(id)}"),
        ("prompt_op", "${x@P}"),
        ("percent_var", "%PATH%"),
        ("combo", "x$(id)`id`\"'\\"),
    ];

    #[test]
    fn posix_double_quoted_neutralizes_command_substitution() {
        assert_eq!(posix_double_quoted("$(id)"), "\"\\$(id)\"");
        assert_eq!(posix_double_quoted("`id`"), "\"\\`id\\`\"");
        assert_eq!(posix_double_quoted("$((1+1))"), "\"\\$((1+1))\"");
        assert_eq!(posix_double_quoted("${x:-$(id)}"), "\"\\${x:-\\$(id)}\"");
        assert_eq!(posix_double_quoted("${x@P}"), "\"\\${x@P}\"");
        assert_eq!(posix_double_quoted("${!x}"), "\"\\${!x}\"");
    }

    #[test]
    fn posix_double_quoted_keeps_plain_variable_references_live() {
        assert_eq!(posix_double_quoted("/opt/bin:$PATH"), "\"/opt/bin:$PATH\"");
        assert_eq!(posix_double_quoted("${HOME}/bin"), "\"${HOME}/bin\"");
        assert_eq!(posix_double_quoted("$HOME/$USER"), "\"$HOME/$USER\"");
    }

    #[test]
    fn posix_double_quoted_escapes_quote_backslash_and_leaves_bang_alone() {
        assert_eq!(posix_double_quoted("a\"b"), "\"a\\\"b\"");
        assert_eq!(posix_double_quoted("a\\"), "\"a\\\\\"");
        assert_eq!(posix_double_quoted("a'b"), "\"a'b\"");
        // `\!` inside a sourced file is a literal backslash, not an escape.
        assert_eq!(posix_double_quoted("hi!"), "\"hi!\"");
    }

    #[test]
    fn posix_double_quoted_keeps_newline_literal_inside_the_quotes() {
        assert_eq!(posix_double_quoted("a\nb"), "\"a\nb\"");
    }

    /// Every quoted word is balanced (an even number of unescaped `"`) and
    /// carries no live command substitution, for the whole hostile set.
    #[test]
    fn posix_double_quoted_is_balanced_and_inert_for_every_hostile_value() {
        for (label, value) in HOSTILE {
            let quoted = posix_double_quoted(value);
            assert!(
                quoted.starts_with('"') && quoted.ends_with('"'),
                "{label}: not wrapped: {quoted}"
            );
            let inner = &quoted[1..quoted.len() - 1];
            assert!(
                !contains_unescaped(inner, "$("),
                "{label}: live command substitution in {quoted}"
            );
            assert!(
                !contains_unescaped(inner, "`"),
                "{label}: live backtick in {quoted}"
            );
            assert!(
                !contains_unescaped(inner, "\""),
                "{label}: unescaped quote in {quoted}"
            );
            assert!(
                !ends_with_odd_backslash_run(inner),
                "{label}: closing quote escaped by a trailing backslash run in {quoted}"
            );
        }
    }

    #[test]
    fn fish_single_quoted_escapes_backslash_and_quote() {
        assert_eq!(fish_single_quoted("a\\"), "'a\\\\'");
        assert_eq!(fish_single_quoted("it's"), "'it\\'s'");
        assert_eq!(fish_single_quoted("$(id)"), "'$(id)'");
        assert_eq!(fish_single_quoted("`id`"), "'`id`'");
        assert_eq!(fish_single_quoted("a\nb"), "'a\nb'");
    }

    #[test]
    fn fish_single_quoted_is_balanced_for_every_hostile_value() {
        for (label, value) in HOSTILE {
            let quoted = fish_single_quoted(value);
            assert!(
                quoted.starts_with('\'') && quoted.ends_with('\''),
                "{label}: not wrapped: {quoted}"
            );
            let inner = &quoted[1..quoted.len() - 1];
            assert!(
                !contains_unescaped(inner, "'"),
                "{label}: unescaped quote in {quoted}"
            );
            assert!(
                !ends_with_odd_backslash_run(inner),
                "{label}: closing quote escaped by a trailing backslash run in {quoted}"
            );
        }
    }

    #[test]
    fn powershell_single_quoted_doubles_quotes_and_stays_literal() {
        assert_eq!(powershell_single_quoted("it's"), "'it''s'");
        assert_eq!(powershell_single_quoted("$(id)"), "'$(id)'");
        assert_eq!(powershell_single_quoted("a\\"), "'a\\'");
        assert_eq!(powershell_single_quoted("a\nb"), "'a\nb'");
    }

    #[test]
    fn powershell_single_quoted_is_balanced_for_every_hostile_value() {
        for (label, value) in HOSTILE {
            let quoted = powershell_single_quoted(value);
            let inner = &quoted[1..quoted.len() - 1];
            assert_eq!(
                inner.matches('\'').count() % 2,
                0,
                "{label}: odd quote count in {quoted}"
            );
        }
    }

    #[test]
    fn powershell_double_quoted_neutralizes_subexpressions() {
        assert_eq!(powershell_double_quoted("$(id)"), "\"`$(id)\"");
        assert_eq!(powershell_double_quoted("`id`"), "\"``id``\"");
        assert_eq!(powershell_double_quoted("a\"b"), "\"a`\"b\"");
        // The opening `$(` is neutralized, so the inner `$x` is left resolving
        // inside what is now plain text — no subexpression runs.
        assert_eq!(powershell_double_quoted("$($x.Foo)"), "\"`$($x.Foo)\"");
    }

    #[test]
    fn powershell_double_quoted_keeps_variable_references_live() {
        assert_eq!(
            powershell_double_quoted(r"C:\tools;$env:PATH"),
            "\"C:\\tools;$env:PATH\""
        );
        assert_eq!(powershell_double_quoted("${env:PATH}"), "\"${env:PATH}\"");
        assert_eq!(powershell_double_quoted("$HOME"), "\"$HOME\"");
    }

    #[test]
    fn powershell_double_quoted_is_balanced_and_inert_for_every_hostile_value() {
        for (label, value) in HOSTILE {
            let quoted = powershell_double_quoted(value);
            let inner = &quoted[1..quoted.len() - 1];
            assert!(
                !contains_unescaped_by_backtick(inner, "$("),
                "{label}: live subexpression in {quoted}"
            );
            assert!(
                !contains_unescaped_by_backtick(inner, "\""),
                "{label}: unescaped quote in {quoted}"
            );
            assert!(
                !ends_with_odd_run(inner, '`'),
                "{label}: closing quote escaped by a trailing backtick run in {quoted}"
            );
        }
    }

    #[test]
    fn cmd_double_quoted_doubles_percent_to_neutralize_expansion() {
        assert_eq!(
            cmd_double_quoted("deploy%PATH%.cmd"),
            "\"deploy%%PATH%%.cmd\""
        );
        assert_eq!(cmd_double_quoted("%USERPROFILE%"), "\"%%USERPROFILE%%\"");
        assert_eq!(cmd_double_quoted("plain"), "\"plain\"");
    }

    /// Each row walked by hand through the MSVC argv rules: `\` is literal
    /// unless a run of them precedes a `"`, where `2n` backslashes and a `"`
    /// read as `n` backslashes and a delimiter, `2n+1` as `n` and a literal `"`.
    #[test]
    fn msvc_argv_quoted_survives_the_msvc_split_rules() {
        let table: [(&str, &str); 9] = [
            ("daemon", "daemon"),
            ("", r#""""#),
            (r"C:\cfgd\cache\", r"C:\cfgd\cache\"),
            (r"C:\Program Files\cfgd", r#""C:\Program Files\cfgd""#),
            (r"C:\cfgd cache\", r#""C:\cfgd cache\\""#),
            (r"C:\cfgd cache\\", r#""C:\cfgd cache\\\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            ("tab\there", "\"tab\there\""),
        ];
        for (value, quoted) in table {
            assert_eq!(msvc_argv_quoted(value), quoted, "{value:?}");
        }
    }

    #[test]
    fn cmd_double_quoted_is_wrapped_and_carries_no_lone_percent() {
        for (label, value) in HOSTILE {
            let quoted = cmd_double_quoted(value);
            assert!(
                quoted.starts_with('"') && quoted.ends_with('"'),
                "{label}: not wrapped: {quoted}"
            );
            let inner = &quoted[1..quoted.len() - 1];
            assert!(
                inner.matches('%').count().is_multiple_of(2),
                "{label}: odd number of percents in {quoted}"
            );
        }
    }

    #[test]
    fn an_env_value_nothing_can_carry_is_refused_naming_the_variable() {
        for value in ["a\0b", "\u{fffe}", "\u{1ffff}", "x\u{fdd0}"] {
            let refusal = validate_env_var_value("TOKEN", value).expect_err("must be refused");
            assert!(refusal.contains("'TOKEN'"), "{refusal}");
            assert!(parse_env_var(&format!("TOKEN={value}")).is_err());
        }
        for value in ["", "a\nb", "\u{feff}", "\u{fdcf}", "\u{fffd}", "\x01"] {
            assert_eq!(validate_env_var_value("TOKEN", value), Ok(()));
        }
    }

    #[test]
    fn systemd_env_assignment_doubles_a_literal_dollar_and_keeps_a_reference() {
        assert_eq!(systemd_env_assignment("K", "$HOME/bin"), "K=\"$HOME/bin\"");
        assert_eq!(systemd_env_assignment("K", "$(id)"), "K=\"$$(id)\"");
        assert_eq!(systemd_env_assignment("K", "$$HOME"), "K=\"$$$HOME\"");
        assert_eq!(systemd_env_assignment("K", ""), "K=\"${K:+}\"");
    }

    /// PowerShell's `$env:NAME` names nothing bash or systemd reads, and each
    /// would expand its `$env` to nothing.
    #[test]
    fn a_powershell_env_reference_is_literal_outside_powershell() {
        for (value, literal) in [
            ("$env:PATH", true),
            ("$Env:PATH", true),
            ("$env:${HOME}", false),
            ("${env}:PATH", false),
            ("$env", false),
            ("$env:", false),
            ("$env:/opt", false),
            ("$environment:x", false),
            ("$HOME:x", false),
        ] {
            let (posix, systemd) = match literal {
                true => (format!("\\{value}"), format!("${value}")),
                false => (value.to_string(), value.to_string()),
            };
            assert_eq!(posix_double_quoted(value), format!("\"{posix}\""));
            let line = systemd_env_assignment("K", value);
            assert_eq!(line, format!("K=\"{systemd}\""));
        }
    }

    #[test]
    fn posix_single_quoted_re_supplies_an_embedded_quote() {
        assert_eq!(posix_single_quoted("a'b"), "'a'\\''b'");
        assert_eq!(posix_single_quoted("'"), "''\\'''");
    }

    #[test]
    fn posix_single_quoted_keeps_everything_else_byte_for_byte() {
        assert_eq!(posix_single_quoted("a\\"), "'a\\'");
        assert_eq!(posix_single_quoted("a\nb"), "'a\nb'");
        assert_eq!(posix_single_quoted("$(id)"), "'$(id)'");
        assert_eq!(posix_single_quoted(" a b # c "), "' a b # c '");
    }

    /// Every quoted word closes: once the `'\''` idiom is accounted for, one
    /// opening and one closing `'` remain and nothing between them can end the
    /// quoted run early — which is what stops a value ending the assignment or
    /// statement it sits in. Quote parity is deliberately NOT the invariant:
    /// the idiom spends three quotes per embedded one, so a correct word can
    /// hold an odd number.
    #[test]
    fn posix_single_quoted_closes_for_every_hostile_value() {
        for (label, value) in HOSTILE {
            let quoted = posix_single_quoted(value);
            let idiom_free = quoted.replace("'\\''", "\u{1}");
            assert!(
                idiom_free.starts_with('\'') && idiom_free.ends_with('\''),
                "{label}: not wrapped: {quoted}"
            );
            assert!(
                !idiom_free[1..idiom_free.len() - 1].contains('\''),
                "{label}: quoted run ends early in {quoted}"
            );
            assert_eq!(
                idiom_free,
                format!("'{}'", value.replace('\'', "\u{1}")),
                "{label}: value altered by quoting: {quoted}"
            );
        }
    }

    #[test]
    fn escape_control_chars_renders_terminal_control_sequences_visible() {
        assert_eq!(escape_control_chars("a\rb"), "a\\x0db");
        assert_eq!(escape_control_chars("a\x1b[2Kb"), "a\\x1b[2Kb");
        assert_eq!(escape_control_chars("a\nb\tc"), "a\\x0ab\\x09c");
    }

    #[test]
    fn escape_control_chars_covers_c1_and_leaves_text_alone() {
        // U+009B is CSI to a terminal decoding UTF-8, so it needs escaping
        // even though it is not a C0 byte.
        assert_eq!(escape_control_chars("a\u{9b}2Kb"), "a\\x9b2Kb");
        assert_eq!(
            escape_control_chars("C:\\Users\\me — café"),
            "C:\\Users\\me — café"
        );
    }

    /// True when `needle` occurs in `hay` at a position not preceded by an odd
    /// run of backslashes (i.e. it is live rather than escaped).
    fn contains_unescaped(hay: &str, needle: &str) -> bool {
        hay.match_indices(needle)
            .any(|(i, _)| !ends_with_odd_backslash_run(&hay[..i]))
    }

    /// The PowerShell counterpart: the escape character is the backtick.
    fn contains_unescaped_by_backtick(hay: &str, needle: &str) -> bool {
        hay.match_indices(needle)
            .any(|(i, _)| !ends_with_odd_run(&hay[..i], '`'))
    }

    fn ends_with_odd_backslash_run(s: &str) -> bool {
        ends_with_odd_run(s, '\\')
    }

    fn ends_with_odd_run(s: &str, c: char) -> bool {
        s.chars().rev().take_while(|ch| *ch == c).count() % 2 == 1
    }
}
