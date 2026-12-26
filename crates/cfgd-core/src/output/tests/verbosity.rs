//! Verbosity sweep: per-component verbosity sweep. 27 cases — every component
//! crossed with {Quiet, Normal, Verbose} at default theme. Catches the
//! verbosity-suppression rules and the "emitted a child" rule.

use crate::golden_at;
use crate::output::{Printer, Role, Verbosity};

// Heading × {Quiet, Normal, Verbose}
golden_at!(verbosity, heading_quiet, Verbosity::Quiet, |p| {
    p.heading("X");
});
golden_at!(verbosity, heading_normal, Verbosity::Normal, |p| {
    p.heading("X");
});
golden_at!(verbosity, heading_verbose, Verbosity::Verbose, |p| {
    p.heading("X");
});

// Section (with one bullet) × verbosity
golden_at!(verbosity, section_quiet, Verbosity::Quiet, |p| {
    let s = p.section("X");
    s.bullet("a");
});
golden_at!(verbosity, section_normal, Verbosity::Normal, |p| {
    let s = p.section("X");
    s.bullet("a");
});
golden_at!(verbosity, section_verbose, Verbosity::Verbose, |p| {
    let s = p.section("X");
    s.bullet("a");
});

// KvBlock × verbosity
golden_at!(verbosity, kv_quiet, Verbosity::Quiet, |p| {
    p.kv_block([("k", "v")]);
});
golden_at!(verbosity, kv_normal, Verbosity::Normal, |p| {
    p.kv_block([("k", "v")]);
});
golden_at!(verbosity, kv_verbose, Verbosity::Verbose, |p| {
    p.kv_block([("k", "v")]);
});

// Bullet × verbosity (need to be in a section; tests bullet's verbosity gating)
golden_at!(verbosity, bullet_quiet, Verbosity::Quiet, |p| {
    let s = p.section("X");
    s.bullet("a");
});
golden_at!(verbosity, bullet_normal, Verbosity::Normal, |p| {
    let s = p.section("X");
    s.bullet("a");
});
golden_at!(verbosity, bullet_verbose, Verbosity::Verbose, |p| {
    let s = p.section("X");
    s.bullet("a");
});

// Status(Ok) × verbosity (Quiet should suppress, Normal+ should show)
golden_at!(verbosity, status_ok_quiet, Verbosity::Quiet, |p| {
    p.status_simple(Role::Ok, "ok");
});
golden_at!(verbosity, status_ok_normal, Verbosity::Normal, |p| {
    p.status_simple(Role::Ok, "ok");
});
golden_at!(verbosity, status_ok_verbose, Verbosity::Verbose, |p| {
    p.status_simple(Role::Ok, "ok");
});

// Status(Fail) × verbosity (Fail should render even at Quiet)
golden_at!(verbosity, status_fail_quiet, Verbosity::Quiet, |p| {
    p.status_simple(Role::Fail, "boom");
});
golden_at!(verbosity, status_fail_normal, Verbosity::Normal, |p| {
    p.status_simple(Role::Fail, "boom");
});
golden_at!(verbosity, status_fail_verbose, Verbosity::Verbose, |p| {
    p.status_simple(Role::Fail, "boom");
});

// Hint × verbosity (shown at Normal+, suppressed at Quiet). Hints are off by
// default, as a cfgd run renders them, so each of these asks for one: the
// subject here is the VERBOSITY gate, which has to be reachable.
golden_at!(verbosity, hint_quiet, Verbosity::Quiet, |p| {
    p.renderer.set_hints_enabled(true);
    p.hint("h");
});
golden_at!(verbosity, hint_normal, Verbosity::Normal, |p| {
    p.renderer.set_hints_enabled(true);
    p.hint("h");
});
golden_at!(verbosity, hint_verbose, Verbosity::Verbose, |p| {
    p.renderer.set_hints_enabled(true);
    p.hint("h");
});

// Note × verbosity (only Verbose)
golden_at!(verbosity, note_quiet, Verbosity::Quiet, |p| {
    p.note("long prose");
});
golden_at!(verbosity, note_normal, Verbosity::Normal, |p| {
    p.note("long prose");
});
golden_at!(verbosity, note_verbose, Verbosity::Verbose, |p| {
    p.note("long prose");
});

// Table × verbosity
golden_at!(verbosity, table_quiet, Verbosity::Quiet, |p| {
    use crate::output::renderer::Table;
    p.table(Table::new(["k"]).row(["v"]));
});
golden_at!(verbosity, table_normal, Verbosity::Normal, |p| {
    use crate::output::renderer::Table;
    p.table(Table::new(["k"]).row(["v"]));
});
golden_at!(verbosity, table_verbose, Verbosity::Verbose, |p| {
    use crate::output::renderer::Table;
    p.table(Table::new(["k"]).row(["v"]));
});

/// Per `.claude/rules/output-module.md`: `Role::Accent` and `Role::Secondary`
/// are both suppressed at `Verbosity::Quiet` like every non-`Fail` role.
/// Direct assertion (not a golden) so the suppression contract is named and
/// the failure mode is a one-line message instead of a snapshot diff.
#[test]
fn accent_and_secondary_suppressed_at_quiet() {
    let (p, buf) = Printer::for_test_at(Verbosity::Quiet);
    p.status_simple(Role::Accent, "accent line");
    p.status_simple(Role::Secondary, "secondary line");
    p.status_simple(Role::Fail, "fail line");
    p.flush();
    let raw = crate::test_helpers::captured_text(&buf);
    let out = crate::output::strip_ansi(&raw);
    assert!(
        !out.contains("accent line"),
        "accent should be suppressed at Quiet: {out:?}"
    );
    assert!(
        !out.contains("secondary line"),
        "secondary should be suppressed at Quiet: {out:?}"
    );
    assert!(
        out.contains("fail line"),
        "fail should NOT be suppressed at Quiet: {out:?}"
    );
}

/// What a `Printer` or `SectionGuard` method does at `Verbosity::Quiet`.
enum AtQuiet {
    /// Writes to the terminal at a louder level, and nothing at all here.
    Silent(fn(&Printer)),
    /// Writes nothing itself: a reader, a constructor, or a scope guard.
    WritesNothing,
    /// Writes here too, by the output rules: an advisory about the run, the
    /// stdout data channel, a prompt that waits for an answer.
    StillShown,
}

/// Every public `&self` method of the two types, keyed `Type::method`.
fn quiet_table() -> Vec<(&'static str, AtQuiet)> {
    use crate::output::component::{ScriptStep, ScriptsForm};
    use crate::output::renderer::Table;
    use crate::output::{Doc, KvPair, OwnerLabel, PhaseLabel, TitleLabel};
    use AtQuiet::{Silent, StillShown, WritesNothing};

    fn owner() -> OwnerLabel {
        OwnerLabel::new("module", "nvim")
    }
    fn step() -> [ScriptStep; 1] {
        [ScriptStep {
            marker: Some("1/1".into()),
            body: "echo hi".into(),
        }]
    }
    fn echo() -> std::process::Command {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        cmd.args(if cfg!(windows) {
            ["/C", "echo hi"]
        } else {
            ["-c", "echo hi"]
        });
        cmd
    }

    vec![
        ("Printer::rethemed", WritesNothing),
        ("Printer::at_verbosity", WritesNothing),
        ("Printer::masks_env_values", WritesNothing),
        ("Printer::mask_env_values", WritesNothing),
        ("Printer::verbosity", WritesNothing),
        ("Printer::output_format", WritesNothing),
        ("Printer::is_structured", WritesNothing),
        ("Printer::is_wide", WritesNothing),
        ("Printer::colors", WritesNothing),
        ("Printer::arrow", WritesNothing),
        ("Printer::depth_inheritance", WritesNothing),
        ("Printer::subject_budget", WritesNothing),
        ("Printer::subject_budget_floor", WritesNothing),
        ("Printer::action_row_line_budget", WritesNothing),
        ("Printer::report_column", WritesNothing),
        ("Printer::report_column_beside", WritesNothing),
        ("Printer::live_column_for", WritesNothing),
        ("Printer::flush", WritesNothing),
        ("Printer::had_output_error", WritesNothing),
        ("Printer::can_prompt", WritesNothing),
        ("Printer::deprecation", StillShown),
        ("Printer::alert", StillShown),
        ("Printer::data_line", StillShown),
        ("Printer::prompt_confirm", StillShown),
        ("Printer::prompt_select", StillShown),
        ("Printer::prompt_text", StillShown),
        ("Printer::heading", Silent(|p| p.heading("X"))),
        (
            "Printer::heading_title",
            Silent(|p| p.heading_title(&TitleLabel::new("Status", "dev"))),
        ),
        (
            "Printer::heading_owner_prefixed",
            Silent(|p| p.heading_owner_prefixed("Add", &owner())),
        ),
        ("Printer::kv", Silent(|p| p.kv("k", "v"))),
        ("Printer::kv_block", Silent(|p| p.kv_block([("k", "v")]))),
        (
            "Printer::kv_rows",
            Silent(|p| p.kv_rows([KvPair::new("k", "v")])),
        ),
        (
            "Printer::command_list",
            Silent(|p| p.command_list([("files", "desc")])),
        ),
        ("Printer::hint", Silent(|p| p.hint("h"))),
        (
            "Printer::hint_commands",
            Silent(|p| p.hint_commands("Run", &["cfgd apply"])),
        ),
        ("Printer::note", Silent(|p| p.note("prose"))),
        (
            "Printer::table",
            Silent(|p| p.table(Table::new(["k"]).row(["v"]))),
        ),
        (
            "Printer::status_simple",
            Silent(|p| p.status_simple(Role::Ok, "x")),
        ),
        (
            "Printer::action_status",
            Silent(|p| drop(p.action_status(Role::Ok, "x"))),
        ),
        ("Printer::status", Silent(|p| drop(p.status(Role::Ok, "x")))),
        (
            "Printer::spinner",
            Silent(|p| drop(p.spinner("x").finish_ok("done"))),
        ),
        (
            "Printer::narrate",
            Silent(|p| {
                let _ = p.narrate("x", |_| Ok::<_, std::io::Error>(()));
            }),
        ),
        (
            "Printer::narrate_silent",
            Silent(|p| {
                let _ = p.narrate_silent("x", |_| Ok::<_, std::io::Error>(()));
            }),
        ),
        (
            "Printer::progress_bar",
            Silent(|p| p.progress_bar(2, "x").finish()),
        ),
        (
            "Printer::run",
            Silent(|p| {
                p.run(&mut echo(), "x").unwrap();
            }),
        ),
        (
            "Printer::run_silent",
            Silent(|p| {
                p.run_silent(&mut echo(), "x").unwrap();
            }),
        ),
        (
            "Printer::render",
            Silent(|p| p.render(Doc::new().heading("X").kv("k", "v"))),
        ),
        (
            "Printer::emit",
            Silent(|p| p.emit(Doc::new().heading("X").kv("k", "v"))),
        ),
        ("Printer::section", Silent(|p| drop(p.section("X")))),
        (
            "Printer::section_phase",
            Silent(|p| drop(p.section_phase(&PhaseLabel::new("Files")))),
        ),
        (
            "Printer::section_title",
            Silent(|p| drop(p.section_title(&TitleLabel::new("Status", "dev")))),
        ),
        (
            "Printer::section_owner",
            Silent(|p| drop(p.section_owner(&owner()))),
        ),
        (
            "Printer::section_owner_or_collapse",
            Silent(|p| {
                p.section_owner_or_collapse(&owner()).bullet("a");
            }),
        ),
        (
            "Printer::section_caveats",
            Silent(|p| drop(p.section_caveats())),
        ),
        (
            "Printer::section_or_collapse",
            Silent(|p| {
                p.section_or_collapse("X").bullet("a");
            }),
        ),
        ("Printer::diff", Silent(|p| p.diff("a\n", "b\n"))),
        (
            "Printer::syntax_highlight",
            Silent(|p| p.syntax_highlight("k: v\n", "yaml")),
        ),
        (
            "Printer::output_window",
            Silent(|p| drop(p.output_window("x").finish_ok("done"))),
        ),
        (
            "Printer::output_window_at",
            Silent(|p| drop(p.output_window_at(1, "x").finish_ok("done"))),
        ),
        (
            "SectionGuard::bullet",
            Silent(|p| {
                p.section_or_collapse("X").bullet("a");
            }),
        ),
        (
            "SectionGuard::bullet_detail",
            Silent(|p| {
                p.section_or_collapse("X").bullet_detail("a", "b");
            }),
        ),
        (
            "SectionGuard::bullet_marker",
            Silent(|p| {
                p.section_or_collapse("X").bullet_marker("a", "b");
            }),
        ),
        (
            "SectionGuard::child_row",
            Silent(|p| {
                p.section_or_collapse("X").child_row("a", "b");
            }),
        ),
        (
            "SectionGuard::kv",
            Silent(|p| {
                p.section_or_collapse("X").kv("k", "v");
            }),
        ),
        (
            "SectionGuard::kv_block",
            Silent(|p| {
                p.section_or_collapse("X").kv_block([("k", "v")]);
            }),
        ),
        (
            "SectionGuard::kv_rows",
            Silent(|p| {
                p.section_or_collapse("X").kv_rows([KvPair::new("k", "v")]);
            }),
        ),
        (
            "SectionGuard::command_list",
            Silent(|p| {
                p.section_or_collapse("X").command_list([("files", "desc")]);
            }),
        ),
        (
            "SectionGuard::hint",
            Silent(|p| {
                p.section_or_collapse("X").hint("h");
            }),
        ),
        (
            "SectionGuard::hint_commands",
            Silent(|p| {
                p.section_or_collapse("X")
                    .hint_commands("Run", &["cfgd apply"]);
            }),
        ),
        (
            "SectionGuard::note",
            Silent(|p| {
                p.section_or_collapse("X").note("prose");
            }),
        ),
        (
            "SectionGuard::table",
            Silent(|p| {
                p.section_or_collapse("X")
                    .table(Table::new(["k"]).row(["v"]));
            }),
        ),
        (
            "SectionGuard::code_block",
            Silent(|p| {
                p.section_or_collapse("X").code_block(["k: v"]);
            }),
        ),
        (
            "SectionGuard::diff",
            Silent(|p| {
                p.section_or_collapse("X").diff("a\n", "b\n");
            }),
        ),
        (
            "SectionGuard::syntax_highlight",
            Silent(|p| {
                p.section_or_collapse("X")
                    .syntax_highlight("k: v\n", "yaml");
            }),
        ),
        (
            "SectionGuard::script_steps",
            Silent(|p| {
                p.section_or_collapse("X")
                    .script_steps(step(), ScriptsForm::Full);
            }),
        ),
        (
            "SectionGuard::nested_script_steps",
            Silent(|p| {
                p.section_or_collapse("X")
                    .nested_script_steps(step(), ScriptsForm::Condensed);
            }),
        ),
        (
            "SectionGuard::empty_state",
            Silent(|p| {
                p.section("X").empty_state("(nothing)");
            }),
        ),
        (
            "SectionGuard::status_simple",
            Silent(|p| {
                p.section_or_collapse("X").status_simple(Role::Ok, "x");
            }),
        ),
        (
            "SectionGuard::action_status",
            Silent(|p| drop(p.section_or_collapse("X").action_status(Role::Ok, "x"))),
        ),
        (
            "SectionGuard::commit_header",
            Silent(|p| {
                p.section("X").commit_header();
            }),
        ),
        ("SectionGuard::live_column", WritesNothing),
        (
            "SectionGuard::section_owner",
            Silent(|p| drop(p.section_or_collapse("X").section_owner(&owner()))),
        ),
        (
            "SectionGuard::section_owner_or_collapse",
            Silent(|p| {
                p.section_or_collapse("X")
                    .section_owner_or_collapse(&owner())
                    .bullet("a");
            }),
        ),
        (
            "SectionGuard::status",
            Silent(|p| drop(p.section_or_collapse("X").status(Role::Ok, "x"))),
        ),
        (
            "SectionGuard::section",
            Silent(|p| drop(p.section_or_collapse("X").section("Y"))),
        ),
        (
            "SectionGuard::section_or_collapse",
            Silent(|p| {
                p.section_or_collapse("X")
                    .section_or_collapse("Y")
                    .bullet("a");
            }),
        ),
        (
            "SectionGuard::spinner",
            Silent(|p| drop(p.section_or_collapse("X").spinner("x").finish_ok("done"))),
        ),
        (
            "SectionGuard::progress_bar",
            Silent(|p| p.section_or_collapse("X").progress_bar(2, "x").finish()),
        ),
        (
            "SectionGuard::run",
            Silent(|p| {
                p.section_or_collapse("X").run(&mut echo(), "x").unwrap();
            }),
        ),
    ]
}

/// Drive `call` at `verbosity`, with hints on so the level is the only gate.
fn shown_at(verbosity: Verbosity, call: fn(&Printer)) -> String {
    let (p, buf) = Printer::for_test_at(verbosity);
    p.renderer.set_hints_enabled(true);
    call(&p);
    p.flush();
    crate::test_helpers::captured_text(&buf)
}

#[test]
fn every_printer_and_section_method_obeys_quiet() {
    let _path = crate::test_helpers::path_env_read_guard();
    let mut loud = Vec::new();
    let mut undriven = Vec::new();
    for (name, at_quiet) in quiet_table() {
        let AtQuiet::Silent(call) = at_quiet else {
            continue;
        };
        let out = shown_at(Verbosity::Quiet, call);
        if !out.is_empty() {
            loud.push(format!("{name}: {out:?}"));
        }
        // Waits whose bar needs a terminal leave nothing on a capture at any level.
        let live_only = ["narrate", "narrate_silent", "run_silent", "progress_bar"]
            .iter()
            .any(|m| name.ends_with(&format!("::{m}")));
        if !live_only && shown_at(Verbosity::Verbose, call).is_empty() {
            undriven.push(name);
        }
    }
    assert!(
        loud.is_empty(),
        "written under --quiet:\n{}",
        loud.join("\n")
    );
    assert!(
        undriven.is_empty(),
        "these calls print nothing at any level, so they prove nothing: {undriven:?}"
    );
}

/// The table above, held to the real `impl` blocks: a method either type gains
/// fails here until it is entered.
#[test]
fn the_quiet_table_names_every_public_printer_and_section_method() {
    let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/output");
    let mut declared = std::collections::BTreeSet::new();
    for file in [
        "printer.rs",
        "raw.rs",
        "window.rs",
        "prompts.rs",
        "section_guard.rs",
    ] {
        let source = crate::test_helpers::production_slice_of(&output.join(file));
        let mut owner = None;
        let mut lines = source.lines().peekable();
        while let Some(line) = lines.next() {
            if line.starts_with("impl") {
                let subject = line.rsplit("::").next().unwrap_or(line);
                owner = if subject.contains("SectionGuard") {
                    Some("SectionGuard")
                } else if subject.contains("Printer") {
                    Some("Printer")
                } else {
                    None
                };
            }
            // item-lead-ok: only a public method can write from outside this module
            let Some((owner, rest)) = owner.zip(line.strip_prefix("    pub fn ")) else {
                continue;
            };
            let name = rest.split(['(', '<']).next().unwrap_or(rest);
            let receiver = if rest.trim_end().ends_with('(') {
                lines.peek().map_or("", |l| l.trim())
            } else {
                rest.split_once('(').map_or("", |(_, args)| args)
            };
            if receiver.starts_with("&self") {
                declared.insert(format!("{owner}::{name}"));
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = quiet_table()
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(declared, listed);
}
