---
paths: ["crates/**/*.rs"]
---
# cfgd Output System — critical design constraint

The `output` module (`crates/cfgd-core/src/output/`) provides the `Printer` struct: the sole interface for writing to the terminal. This file is the CATALOG of that surface and the RULES for reaching it; the reasoning behind each composer lives in its own rustdoc, and a rule's story in its pinning test's doc comment. **An entry or rule row here is a few sentences**: the shape, the never-clause, at most one pin name. `.claude/scripts/audit.sh` gates every entry's and table row's byte size so this density holds.

## Printer surface

Reach for the composer matching the call site's shape; never hand-build a `format!` string a composer owns.

- `heading(text)` — top-level title.
- `heading_title(&TitleLabel)` — a `Label: value` title, styled through `TitleLabel`'s three slots; `Doc::heading_title[_typed]` are the buffered entry points. A heading with no value part stays a plain `heading`.
- `heading_owner_prefixed(prefix, &OwnerLabel)` — a `<Verb> <owner>` heading (`Add source:acme`), and the ONLY heading slot an owner token may occupy; `Doc::heading_owner_prefixed` is the buffered entry point. No unprefixed counterpart exists: an owner names WHOSE the rows below it are, which is a section's job.
- `kv(key, value)` / `kv_block(pairs)` — a key/value fact and a block of them.
- `SectionGuard::kv_rows(rows)` / `Doc::kv_rows(rows)` / `SectionBuilder::kv_rows(rows)` — `kv_block` over hand-built `KvPair`s, and how a row reaches the four renderer-owned slots: `annotated(key, value, note)`, `role_valued(key, value, role)` and `nested(key, value)`. **A caller never paints or indents one itself.** All three are `#[serde(skip)]`, display-only — the plain `value` is what `-o json` reads — and why `Printer::muted` no longer exists.
- `command_list(pairs)` — a "command — description" list, `kv_block`'s counterpart for a left column that NAMES a thing and carries no data; canonical `" — "` glue, descriptions hang to their own column. `CommandPair::typed` paints a type span. `Doc` / `SectionBuilder` / `SectionGuard` counterparts exist.
- `Doc::paragraph(text)` — a prose paragraph: no glyph, no key column, for what a documentation surface says ABOUT the heading above it. Empty input emits nothing; buffered-`Doc` only.
- `status_simple(role, subject)` — a concise status line. `Role::{Ok, Info, Warn, Fail, Skipped, Pending, Running, Accent, Secondary}`; `Accent` is "attention without alarm", `Secondary` a structural pivot/label. Both are iconless and suppressed at `Verbosity::Quiet` like every non-`Fail` role.
- `status(role, subject)` — a `StatusBuilder` for `.detail`, `.duration`, `.label(role, text)`, `.qualifier(text)`, `.drift(expected, actual)`, `.with_data`. `.qualifier` composes `subject: qualifier` as THREE slots; `.drift` is the ONE canonical `want: X, have: Y` spelling. `doc::StatusFields` carries both for the buffered path, via `status_with`.
- `StatusFields::verdict(word)` (buffered `Doc` only) — a verdict-led detail: the renderer paints the word with the row's ROLE and renders `.detail` as the muted parenthetical (`— Synced (1 file)`); a caller never paints the word — `cursor_safe` eats a caller's coat. `Doc::section_annotated(name, note, build)` is the heading twin, a renderer-owned muted `(note)` on a section head. `component_health_lists_every_owner_with_a_themed_verdict` pins both.
- `status_owner_with(role, OwnerLabel, |f| …)` / `status_transition_with(subject, old, new, |f| …)` (`Doc` / `SectionBuilder`) — the two status rows whose SUBJECT the renderer PAINTS from typed parts (`PaintedSubject`); the row's single role does not coat it: an owner token's three slots, and a state change's `(<old> → <new>)` with each status word in its own vocabulary's role. The plain form still travels as the row's `subject`. A token inside a sentence keeps the plain slot. `every_status_row_naming_an_owner_takes_the_owner_subject_slot` pins the first.
- `hint(text)` / `note(text)` — supplementary output. A hint is a GATED tutorial pointer, which `spec.output.usageHints` decides; a refusal's remediation takes `HintCommands::unconditional`, and a fact about this machine (where a file went, what a directory holds) is a note row (`ActionNote::instruction`). `no_gated_hint_names_a_path_or_a_machine_state` pins the split.
- `hint_commands(prose, &[&str])` — a hint whose colon-introduced payload is commands, each on its own indented `$ ` line; the renderer owns the indent and the prompt, so a call site supplies bare commands. `SectionGuard` / `Doc` counterparts exist, and `HintCommands` is what a hint COMPOSER returns. `every_hint_command_block_line_comes_from_the_one_composer` pins it.
- `deprecation(text)` — the SPELLING the user reached for is on the way out. Always visible, stderr-only so the `-o` channel stays pure; drained at the command boundary.
- `alert(text)` — a persistent advisory about what THIS run will actually do (effect, where `deprecation` is spelling); not a substitute for `status_simple(Role::Warn, …)`, correctly suppressed under `-o json`. The ONE always-visible emit correct at any depth.
- `table(table)` — tabular data.
- `section(name)` — a `SectionGuard` (drop ends it) carrying `bullet`/`kv`/`kv_block`/`command_list`/`hint`/`note`/`table`/`code_block`/`child_row` plus `.diff` and `.syntax_highlight`. A nested plain section paints its heading `theme.secondary`, so nesting reads from styling alone.
- `section_title(&TitleLabel)` — a `Label: value` section head (`Restore: notes`), the only titled heading that can carry a block of rows; a heading plus a top-level `kv_block` reads as the command's own output, which hides that its rows are facts about the run above.
- `section_owner(&OwnerLabel)` / `section_owner_or_collapse(&OwnerLabel)` — a top-level section headed by a styled owner token; `_or_collapse` leaves no trace when nothing renders inside it. `SectionGuard` carries the nested pair, `Doc::section_owner` / `subsection_owner` the buffered ones. A `Doc` belonging wholly to one owner opens with `Doc::section_owner` — the owner is never the `Doc`'s heading.
- `SectionBuilder::script_steps(steps, form)` — the buffered slot a module's declared scripts render through: the renderer owns each step's muted marker line, its bash highlighting and the blank line between steps, and the hook heads its steps as a plain nested subsection carrying no step count (the heading reads `postApply`, with no `(7)` after it). Reach it through `cfgd_core::modules::scripts_section`; `SectionGuard::script_steps` is the same slot for a Printer-driven surface, reached through `modules::post_apply_scripts_section`; its `nested_script_steps` twin hangs one step under a status row (with no hook heading), reached through `modules::post_apply_change_body`.
- `diff(old, new)` / `syntax_highlight(code, lang)` — nest at whatever depth is ambient, flushing any pending section header first. A highlighted block is painted in the printer's own preset through `Theme::syntect_theme` (the mapping is the table on `Theme`; the bundled `.tmTheme` assets and their licences are in `output/tmthemes/THIRD_PARTY.md`), and each highlighted line closes on a reset; a line syntect refuses carries no escape at all, and `minimal` and an asset that will not parse render the whole block plain. Never name a syntect theme at a call site. `every_preset_resolves_the_syntect_theme_it_names` walks the presets.
- `spinner(label)` — a `Spinner` with `.finish_ok` / `.finish_fail(...).detail(e)` / `.set_message`. Abandoned without an explicit finish, `Drop` settles it `Role::Skipped` + `" (interrupted)"`; a spinner borrowed from a `LiveRow` is exempt, the row settling its own line.
- `narrate(running, |sp| …)` — the settle-safe wrapper, for a long wait whose failure NOBODY ELSE reports: success retires the bar silently (goldens stay goldens), failure settles `Role::Fail` at the last `set_message`. **Every site whose body can `?` reaches for this; a hand-rolled spinner + match does not belong there.** A wait inside a command deriving a Quiet printer is narrated through the OWNING printer.
- `narrate_silent(running, |sp| …)` — the same for a wait whose OUTCOME LINE belongs to somebody else. The criterion is who else SAYS the failure; how the `Err` travels does not matter.
- `Spinner::finish_silent()` — retire a bar printing nothing; only where neither wrapper fits (an `output/` internal, or no printer to call a wrapper on).
- `progress_bar(...)` — `.inc`, `.set_position`, `.set_message`, `.finish(self)`, `Drop` parity with `Spinner`. A loop driving one bar across many items routes its fallible work through an inner fn and calls `.finish()` on EVERY exit path.
- `live_row_at(depth)` / `live_row_after(depth, &row)` / `live_row_first(depth)` — a `LiveRow`, ONE line of the live region the CALLER owns and rewrites in place. `retire` ERASES the line and commits nothing; the permanent line goes separately into a `SectionGuard`. `live_row_budget()` is a ROW count — spend it on rows with nothing left to say, and NEVER retire a running row.
- `run(cmd, fmt)` — buffered command execution with live output.
- `data_line(text)` — a raw structured-output line.
- `emit(doc)` — `Doc` emit (for `-o json|yaml|jsonpath|template`).

## One titled section per command — a result section never respells the title

A command's output is headed ONCE, by the thing the command is: the title IS its section, opened with `printer.section("<Verb> <Noun>")` plus `let _inherit = printer.depth_inheritance();`, and the header facts, result rows and every owner sub-section go inside it. A second section under that title may not respell any word the title spent — `Push Module` → `Push` is banned, `Sync` → `Sources` is fine, because a sub-section names a DIFFERENT subject.

```
BAD                                   GOOD
────────────────────────────────      ────────────────────────────────
Push Module                           Push Module
  Directory: ./mod                      Directory: ./mod
  Push                                  ✓ Pushed module
    ✓ Pushed module                     Digest: sha256:…
```

`no_result_section_respells_a_word_its_command_title_already_spent` walks every `heading`/`section` literal pair under `crates/cfgd/src/cli/`.

**Every wait is narrated either IN the frame it fills or BEFORE that frame; a title over a frozen screen is the defect.** Which of the two shapes a command takes is decided by whether the frame REPORTS the wait as a row of its own. A BODY wait is reported by the frame (`✓ Pushed module`, `Initialized at …`, the Gateway verdict), so the title lands first and the wait narrates under it — a bar the library call is handed (`Some(printer)`), or one the section opens beside it. A PRE-FRAME wait is reported by nothing in the frame (a fetch that only feeds a comparison), so it narrates FIRST — `narrate` / `narrate_silent`, whose bar retires into nothing — and the title lands with the result it produced; `verify` and `doctor` are the shape, and `diff`, `sync`, `source update`, `source add`, `module registry add` and `module upgrade` follow it. A library call that commits lines of its own (`printer.run`'s clone transcript) is handed a Quiet sink (`printer.at_verbosity(Verbosity::Quiet)`) so the bar owns the wait's surface — `source add` and `source update` both fetch that way. A title whose frame reports its own wait, a wait that PROMPTS the reader, and an early return that narrates nothing each carry `// heading-first-ok: <why>`. `no_command_paints_its_heading_before_the_wait_that_fills_it` walks `crates/cfgd/src/cli/`.

## Fact classes: which verb renders which

Every fact a read verb renders is one of four classes, and the verb's shape decides which classes it may render by default:

- **DECLARED**: what the YAML says, conditions intact. A package lists every manager it names and its `prefer`; a `platforms:`-gated entry renders with its `platform_annotation()`, on every host; an `inherits:` chain is named and left unfolded.
- **RESOLVED**: what the declared spec becomes on THIS host: the manager that won, the offered version, the entries `applicable_here` kept, the merged layer fold, an effective strategy or schedule.
- **MACHINE**: what is on the machine now: installed, missing, drifted, checked live, daemon health.
- **RECORDED**: what the state store or a lockfile remembers: last apply, hashes, scan stamps, history rows, standing drift rows, a pinned commit.

| Verb shape | Default | Behind a flag | Never |
|---|---|---|---|
| `<noun> show`, `config show`, `explain` | DECLARED | RESOLVED under `--resolved` | MACHINE, RECORDED |
| `<noun> list` | DECLARED, plus at most ONE recorded status column and its age (`// list-status-ok: <why>`); `profile list`'s active marker is that column, its hostname and machine-ID reads being inputs to the selection | RESOLVED under `--resolved` | MACHINE |
| `status`, `status <module>`, `diff`, `verify`, `daemon status` | MACHINE and RECORDED, headed by the resolved header block | | |
| `log`, `compliance *`, `backup list` | RECORDED (the history the verb exists to read) | | MACHINE probes |
| `doctor` | prerequisites of the machine (tools, permissions, paths) | | a managed resource's presence or drift |

`--resolved` is the ONE spelling of the flag, and each verb declares its own (no global flag): it changes WHAT is rendered and leaves how it renders unchanged. A `show` verb's `-o yaml` is the serializer's YAML of the same payload, syntax-highlighted when colour is on. It is not a hand-rendered document and carries none of the file's comments (a literal-file channel is a separate flag). A `show` verb never opens a state store, a package context, a platform probe or a manager registry outside its `--resolved` branch, except the read-only list of links sources delivered that `cli::helpers::source_judge` takes for a constraint verdict. **Every declared env VALUE masks by default** through `mask_value`, on every surface rendering one (`module show`, `profile show`, `source show`, `status <module>`). The run-wide decision is settled once by `cli::resolve_mask_env_values` (`--mask-env-values` > `CFGD_MASK_ENV_VALUES` > `spec.output.maskEnvValues` > mask everything) and carried on the `Printer`; a verb's `--show-values` is the per-verb spelling of `none` and conflicts with the global flag. A rendered URL never carries its userinfo. A standing drift row (one the run could not re-check) renders under its own `Standing` heading at `Role::Warn` on every surface that prices it, apart from the live rows.

`every_show_and_list_verb_renders_only_its_fact_classes` derives the population from clap (every leaf named `show` or `list`, plus `explain` and `config show`) and walks each verb's builder for the MACHINE/RESOLVED/RECORDED tells, following a `run.<method>(` call into `RunContext`; a `--resolved` branch lives in its own `*_resolved_*` function, which the walk skips by name. A show or list verb that names the active profile names the one this machine runs: its read of the selection (read-only, creating nothing) carries `// active-profile-ok: <why>`, which permits that read and no other store or probe, refuses a marker with no reason, and covers `module list`'s Active column, the merged layer fold included.

## Wording rules every closing line and hint obeys

Each convention here carries a walk-the-population pin (in `crates/cfgd/src/cli/tests.rs` unless noted) that fails on the next member that breaks it.

| Rule | Shape | Pin |
|---|---|---|
| A result line is **sentence case, past-tense verb first, count after** | `✓ Accepted 1 item`, `✓ Installed daemon service` — never `Daemon service installed`, never Title Case. Partitions the sources with the body-row pin: a subject slot under `reconciler/`/`backup/` is a body row, everything else is a result line | `every_result_line_is_sentence_case` |
| A message naming a command **quotes it in backticks** | ``Run `cfgd decide accept <resource>` to answer`` — never `'cfgd …'`; covers hints, errors and clap help, both crates | `every_command_a_message_names_is_quoted_in_backticks` |
| The **up-to-date verdict is not a command's to word** | every no-actions verdict settles through `reconciler::nothing_to_do_verdict(pending)`, which withholds `Ok` while decisions are pending | `no_command_words_the_up_to_date_verdict_for_itself` |
| A **rendered label is Title Case**, whichever slot holds it | kv key, `KvPair`, row tuple and table header all read `Last Sync`; small words stay lowercase off the front; a label NAMING a thing keeps its spelling under `// name-row-ok:` | `every_rendered_label_is_title_case` |
| A **`source` verdict is counted iff the verb takes many subjects**, and every mutating verb **closes its success path on a next step** | `✓ Updated 1 source` beside bare `✓ Subscribed`; each followed by `success_next_step`'s hint (see `shared-utils.md`). A workflow-ending verb is hatched in the walk's table with its reason | `every_source_verdict_counts_iff_its_verb_takes_many_subjects`, `every_mutating_verb_closes_on_a_next_step` |
| A **count belongs to its section's annotation** and no row carries it | `Pending Decisions (1 item)` via `reconciler::pending_decisions_title`; no `⊙ 1 pending item` row | `pending_decisions_title`'s unit tests + goldens |
| A **decisions instruction closes the surface** | the answer and the include-declined hints are closing hints: the section names the withheld items, the surface prints its verdict, and the hint renders at the run's own depth after a blank line, through `ApplyRun::withheld_hints` for a run and the document's own foot for `decide` / `status` | `every_decisions_hint_closes_the_surface_not_its_section` |
| The **closing line holds one em-dash and one trailing parenthetical** | `✓ Apply complete — 21 actions succeeded (278.2s wall)`, with `∅ 1 not attempted: no session manager` on the line below: the em-dash joins title to detail, the withheld clause comes last with its reason after a colon, the one `(…)` is the elapsed. `outcome_clauses` is the ONE decomposition, laid out by `rollup_lines` one line per clause and joined by `outcome_counts` (through `join_clauses`) for the daemon's log line alone | `the_closing_line_holds_one_em_dash_and_one_trailing_parenthetical` (`reconciler/run/tests.rs`) |
| A hint's **colon-introduced command drops to a `$` block** | inline backticks stay for one short command named mid-sentence; a colon-introduced payload, or more than one command, goes to `hint_commands`. Two alternatives of the SAME command differing in one token collapse to one `[a\|b]` line; distinct commands keep their own lines. `MSG_RUN_APPLY` and the `helpers.rs` profile-not-found flow stay as they are by ruling. A `` : ` `` left in a hint's own text is the walk's tell | `every_hint_command_block_line_comes_from_the_one_composer` |
| A verb's **closing next step renders at the RUN's own depth** | `success_next_step(Mutation)` is the last thing a mutating verb says, addressed to the whole run, so it goes on the printer or on the `Doc` the verb emits after its section closes — never through a `SectionGuard`, which indents the run's last word to the section's depth and its `$` block one further. A hint that qualifies the ROW above it, and after which the run goes on, is a different thing and stays inside its section | `every_mutating_verbs_next_step_renders_at_the_runs_own_depth` (`crates/cfgd/src/cli/tests.rs`) |
| A **closing hint names the command that comes next**, in backticks | ``Run `cfgd apply` to …`` — never "changes take effect on next reconcile". A hint built elsewhere is pinned by its producer and registered on the walk's `PINNED_HINT_COMPOSERS` allowlist, and a site that UNGATES a hint it did not compose on `UNCONDITIONAL_HINT_CALL_SITES`; a genuinely command-less instruction carries `// hint-ok: <why>`. A run's non-`Success` verdict closes through `reconciler::run_next_step`, and a verdict line states facts only | `every_closing_hint_names_a_command`, `every_unfinished_verdict_closes_on_the_one_next_step` (`reconciler/run/tests.rs`) |
| A **gated hint names no path and no machine state** | `usageHints: false` stops tutorials and leaves facts alone: a hint interpolating a path producer, or spelling `~/` in its own text, is `HintCommands::unconditional` or a note row. `PINNED_HINT_COMPOSERS` pairs each composer with its class, and a composer rostered a tutorial names no path in its own arms either; `// gated-hint-ok: <why>` hatches a path that withholds no fact about what this run did — it is the argument of the command the hint names, an unconditional row on the surface states it already, or the run put nothing on the machine | `no_gated_hint_names_a_path_or_a_machine_state`, `every_hint_composer_declares_its_class` |

## Rendering rules every action row obeys

Seven conventions about the SHAPE of a settled row, each pinned (in `crates/cfgd-core/src/` unless noted). A row is painted by three surfaces and settled by two trees, so every rule is enforced at the ONE seam all five read, and no call site enforces one.

| Rule | Shape | Pin |
|---|---|---|
| A **withheld row holds its subject back and lets the reason speak** | `Pending`/`Skipped` render the subject muted and the detail bright; every other role the reverse. Both halves answer from `renderer::{action_subject_style, action_detail_is_muted}` | `both_trees_paint_a_withheld_row_with_the_same_bytes` (`reconciler/run/tests.rs`) |
| **One alignment column per report**, shared by every phase — and every detail-bearing ROW SHAPE pads to it | measured once over every action the run will print, claimed through `Printer::report_column`, pseudo-phases included; a bullet's trailing detail pads to the same claim through `Emitting::bullet_column`, a deploy's per-file child through `Emitting::child_row_column`. The claim, the trailing allowance and the subject budget are one computation (see `shared-utils.md`, `report_align_width`, which folds a child's own effective width in too); a too-wide subject or child glues instead, and neither widens nor withdraws the column | `every_detail_bearing_row_of_a_report_lands_in_the_reports_one_column` (`reconciler/run/tests.rs`) |
| A **pre-skipped action is priced by ONE predicate at both ends** | `Action::pre_skip_reason` keeps it out of `Actions N planned` AND out of the counted rollup; its row keeps the reason, the verdict names it as the last clause — never as a `skipped` that ran | `a_pre_skipped_action_is_priced_outside_the_counted_rollup` (`reconciler/run/tests.rs`) |
| A **wrapped row puts its duration at the group's column; the terminal edge plays no part** | the group's settled column is threaded through to `wrap::wrap_body_with_trailer`: a last line short of it pads out, one past it glues inline, a group with no column glues on every row | `a_wrapped_row_in_a_group_with_a_column_pads_its_last_line_to_that_column` (`output/renderer/wrap.rs`) |
| A **run's total is wall-clock and says so; a row's span never does** | the rollup composes ` (278.2s wall)` through `Elapsed::wall`; every row, spinner finish and window takes `Elapsed::row`. Lanes run concurrently, so rows may sum past the total — the word is the explanation | `a_wall_clock_total_says_wall_and_a_row_span_does_not` (`output/renderer/status.rs`) |
| An **action row's subject opens on a lowercase verb** | `create ~/.zshrc`, `brew install jq`, `snapshot notes.md.<stamp>` — the row names WORK and the glyph says how it went; sentence-case past tense is the closing line's grammar. A subject opening on a proper noun takes `// name-row-ok:` | `every_action_row_subject_opens_on_a_lowercase_verb` (`crates/cfgd/src/cli/tests.rs`) |
| A **duration slot never renders a zero** | anything rounding to `0.0` renders ` (<0.1s)` — a sub-tick action DID run. One composer (`renderer::status::duration_text`) feeds every duration slot | `a_sub_tick_duration_renders_the_floor_and_never_a_zero` (`output/renderer/status.rs`) |

### The grammar split, stated once

Three grammars share one screen, and which one a string takes is decided by WHAT the string is; the surface that prints it has no say:

| Kind | Grammar | Example | Pin |
|---|---|---|---|
| **Body row of a run** — previewed by the plan and settled by the apply, ONE string in both slots | lowercase imperative | `create ~/.zshrc`, `provision npm via apt (rustc)` | `every_action_row_subject_opens_on_a_lowercase_verb` |
| **Result line** — an outcome reported once and not previewed | sentence case, past-tense verb first | `✓ Installed daemon service`, `✓ Cloned repository` | `every_result_line_is_sentence_case` |
| **Note row beside a run's rows** — a `.report(` body under a settled row, or a fact a run leaves under its owner (`// note-row-ok:`) | a sentence, or the command as it was run | `Updated /etc/environment`, `Previous contents backed up to ~/notes.md.cfgd-backup; put them back with …` | `every_action_row_subject_opens_on_a_lowercase_verb` |

Headings are not in any of the three: a heading is a Title Case label. A note echoing a command keeps the command's own spelling, which is why the note population is judged on its ROLE and its case is ignored. Both snapshot normalizers know the duration floor's spelling, so goldens stay host-stable.

## A run's two ends come from one skeleton

**A command that closes with the shared rollup opens with the shared header.** Both ends come from `reconciler::ApplyRun`; a run whose body the caller renders builds one through `ApplyRun::unplanned(ctx, actions)`; a synthesized empty `Plan` and a second header renderer are both wrong (`output::config_header_rows` is the ONE builder of the four header rows). `RunContext::subject` puts the acted-on unit in the title, `RunContext::unit_source` its declared path in the header — an INPUT fact, so it heads the run and renders BEFORE any confirmation prompt. `every_run_that_renders_the_rollup_also_renders_the_run_header` walks both crates (`// run-header-ok: <why>` where the caller already rendered one).

**A run's only phase prints no phase row.** A plan-less `ApplyRun` renders its backups through `reconciler::sole_phase` (owner groups at the run's own depth); a run carrying a `Plan` keeps `pseudo_phase(BACKUPS_PHASE_LABEL)`. `a_backup_run_prints_no_phase_row_for_its_only_phase` (`backup/tests.rs`) pins the split.

## Blank lines: the composer owns the separator

**One blank line between sibling blocks; none at the start, none at the end, none after a heading that owns rows, and at most one in a row.** Every blank line belongs to a producer, and no call site writes one: a top-level section close and a top-level group boundary each ARM one pending blank, and the next line drains it. A streamed child line consumes the pending blank and re-arms the boundary, so a finish line still binds to what it announced. `data_line` writes a payload as ONE line.

A title that owns no rows of its own (`Doctor`, `Verify`) is a DOCUMENT title; a titled RUN (`Diff: nvim`) carries its header rows. A call site never emits a bare blank line; a missing blank names a composer that cleared the boundary without re-arming it. `every_golden_separates_sibling_blocks_with_one_blank_line` walks every golden under both crates.

## Rules every key/value block and shared table obeys

| Rule | Shape | Pin |
|---|---|---|
| A **command's produced facts are its rows' details and sit in no row between them** | INPUT facts are ONE kv block before the action rows; a fact a step PRODUCES is that step's row detail (`✓ Pushed module — sha256:69c3…`) or a closing kv block after the LAST row. A kv row never sits between two result lines; a branch printing a kv INSTEAD of a status carries `// facts-block-ok: <why>`. The action-row half is produced once by `reconciler::action_produced_detail` | `no_kv_row_sits_between_two_result_lines` (`crates/cfgd/src/cli/tests.rs`) |
| A **heading owns every block under it until a row or a paragraph is printed** | a heading's kv facts indent beneath it; a ROW ends the scope, so a verb's closing facts block stays at the report's own depth, and so does PROSE — a paragraph is the heading's last word, and `explain`'s `Location` / `Docs` pointers after it are the surface's own block at column 0. A surface ordering heading, verdict, facts loses the binding for its whole header — order it heading, facts, verdict | `no_kv_block_renders_at_column_zero_under_a_heading` (`crates/cfgd/src/cli/tests.rs`) |
| A **recorded scope's tokens paint like every other owner** | the kv slot takes `KvPair::scope_valued`, a table column `Table::owner_column`; a value that is not a `kind:name` list renders fully plain, with no partial styling | `every_recorded_scope_slot_declares_its_owner_tokens` (`crates/cfgd/src/cli/tests.rs`) |
| **One key column per section**, whatever else the section printed between the blocks | the width is carried on the open `SectionFrame` and is not computed at close — the earlier rows are already on the terminal | `a_section_keeps_one_key_column_across_everything_it_prints` (`output/renderer/kv.rs`) |
| An **annotation states a fact the row cannot show** | `KvPair::annotated`'s muted `(note)` earns its place only by saying something the key, the value and the neighbouring rows do not already say: `Profile  base (from source:team-config)` names an owner nothing else states, `Locked Commit  9f3c1ab2 (same as last commit)` restates a comparison two visible rows already answer. A slot's verdict is recorded in the pin's table, so a new one is classified before it ships | `every_annotated_kv_slot_states_a_fact_its_row_cannot_show` (`crates/cfgd/src/cli/tests.rs`) |
| A **kv value never hand-builds the annotation slot** | `KvPair::annotated(key, value, note)` owns the muted `value (note)` — never `KvPair::new("Source", "remote (locked)")`, which hides the note from anything reading the value | `no_kv_value_hand_builds_the_annotation_slot` (`crates/cfgd/src/cli/tests.rs`) |
| A **kv value that is a link never hand-builds the fallback** | `KvPair::linked(key, text, url)` owns the OSC 8 slot: `text` where the theme carries hyperlinks, the `url` ITSELF everywhere else; the capability is detected by the two production constructors alone and gated by colour | `every_docs_pointer_the_cli_renders_goes_through_the_linked_slot` (`crates/cfgd/src/cli/tests.rs`) |
| A table **drops a column no row can fill** | every `Table` the CLI renders settles through `Table::without_unfillable_columns`; the absence token is the ONE `cfgd_core::ABSENT`, which is what lets one predicate judge a column; `-o json` keeps every field | `every_listing_the_cli_renders_drops_a_column_no_row_can_fill` (`crates/cfgd/src/cli/tests.rs`) |
| A table **data row ends on its last glyph** | only the HEADER keeps the pad its widest cell earned, because the `──` rule spans that width; a data row has nothing to its right, so a trailing pad is bytes no reader sees. A physical line with no glyph in any column is emitted as nothing. The shipped population the second pin walks is every derived golden root AND `docs/**/*.md`, so a doc block pasted from a regressed renderer is caught with the goldens | `every_table_shape_rules_the_full_width_of_its_grid` (`output/renderer/table.rs`), `every_trailing_space_in_a_golden_belongs_to_a_table_header` (`output/tests/fences.rs`) |
| A **module's Scripts inventory renders through the one composer** | `cfgd_core::modules::scripts_section` builds the `Scripts` section wherever a module's declared hooks are listed (`Condensed` or `Full`), and `modules::post_apply_scripts_section` is its `SectionGuard` twin for module approval; a profile's hooks take `scripts_block`, a backup's `backup_hook_sections`; `modules/surfaces.rs` is the only file that reads the inventory or names that section, and outside `output/` a site painting a script body block says why with `// script-body-ok:`. A confirmation line for ONE script handed to a setter is no inventory | `every_scripts_inventory_a_surface_renders_comes_from_the_one_composer` (`crates/cfgd/src/cli/tests.rs`) |
| Every surface listing config sources renders **the one `Sources` table** | `source list`, `status` and `daemon status` all build through `source::list::sources_table` under `SOURCES_SECTION`; a surface holding live facts merges them OVER a catalog row | `both_sources_surfaces_render_through_the_one_table_builder` (`crates/cfgd/src/cli/tests.rs`) |

## The reconcile loop has no printer to report to

A daemon under systemd/launchd is read through its journal, so the loop's own account of itself goes to `tracing` and NOTHING to the `Printer` — a printed duplicate is a second copy on the stream the live region repaints. `daemon/service/` is the exception at any depth: install/uninstall are one-shot commands watched from a terminal. `every_daemon_info_event_names_its_subsystem` (`output/tests/fences.rs`) walks the loop's files.

## The colour decision gates every escape, colour or otherwise

`ThemedStyle::apply_to`'s `Display` (`output/theme.rs`) is the ONE place a styled span becomes bytes, and it reads the decision `ColorChoice::resolve` took at the printer's construction: resolved `false`, the slot emits bare text — bold, dim, italic, underline and the OSC 8 hyperlink withheld along with the foreground. **No painter decides a second time, and nothing under `output/` writes an SGR or OSC sequence of its own** without `// style-gate-ok: <why>`; `every_styled_span_reaches_bytes_through_the_one_gate` walks for one.

## Sanitizing text cfgd did not author

`cursor_safe` (`output/mod.rs`) is the ONE renderer FOLD, and it covers every slot above that carries caller text. **A call site echoing a gateway field, a remote source's description or a tool's captured stderr through one of those slots does NOT sanitize it by hand.**

Two other policies exist and are not interchangeable with it: a PRE-APPROVAL surface ESCAPES (a screen the operator approves from has to SHOW it; a buffered one through `Doc::escaping_control_chars`), and `prompt_text`'s `default` STRIPS (a default is returned AS the answer). Every payload — a `plain()` form, a persisted string, `-o json`, `data_line` — stays byte-exact.

**The full routed-slot inventory, the escape/strip surfaces and the terminal writers that take no policy are in `output/mod.rs`'s module doc.** A new slot rendering caller text routes through `cursor_safe` and is added there.

**An error `Doc` under a selector format always echoes to stderr first.** A success-shaped selector almost never matches an error doc, so `doc.error_message()` reaches `sink_stderr` unconditionally before the selector runs (`output/structured.rs`); kept in sync with `docs/cli-reference.md`'s "Error output".

**Every module receives a `&Printer` (or `Arc<Printer>` in async contexts). This is non-negotiable.**

## Collapsing an error or a script body into a subject

**Collapse a captured error before it becomes a status subject**: route it through `cfgd_core::output::collapse_to_subject_line(err)` — an error's line breaks are an artifact of capture. A genuinely multi-line subject may carry `\n`; the renderer lays continuations out, so do not hand-roll the indent.

**A DETAIL takes `cfgd_core::output::captured_output_detail(err)` instead** — same bound, no flattening. Both folds cap at the live window's `VISIBLE_LINES` and elide from the middle. Display-only: the journal, `ActionResult.error` and `-o json` keep the full text.

For a user-authored script body landing in a subject, route through `cfgd_core::output::condense_script_label(body)` — a lossy, DISPLAY-only summary. Never use it for: persisted / machine-matched strings; pre-approval security-review contexts (the user must see the FULL script — use `bullet()` or `code_block()`); "not found" echoes of a user-typed search argument (prefer `collapse_to_subject_line`). Holding an `Action` and its formatted description, call `reconciler::condense_action_desc_for_display(action, desc)` so no call site decides for itself.

## Forbidden outside the `output/` module

- `println!`, `eprintln!`, `print!`, `eprint!`
- `console::*` direct use
- `indicatif::ProgressBar::new` / `MultiProgress::new` directly
- `log::*` macros — use `tracing::*`
- These method names are reserved-banned (rejected by `.claude/scripts/audit.sh` outside `output/`): `success`, `warning`, `info`, `error`, `header`, `subheader`, `key_value`, `newline`, `plan_phase`, `stdout_line`.

See Hard Rule #1 in `hard-rules.md`.

## Provider narration goes to the note sink and does not reach the printer

A `PackageManager` or `SystemConfigurator` executes UNDER an action line the reconciler settles from the plan, so a `status_simple` from inside one lands outside the phase tree. Both traits carry a context whose `report` is the narration channel:

```rust
// PackageManager — the tag names the speaker, because the action line names the package
cx.report(Role::Warn, self.name(), "brew: run `brew link --force`");

// SystemConfigurator — no tag: the action line already reads system:<name>.<key>
cx.report(Role::Info, format!("systemctl {action} {name}"));
```

Every note collects into `ApplyResult.caveats`, grouped by the `kind:name` owner that produced it, and renders once as a closing `Caveats` section:

```
✓ set sysctl.net.ipv4.ip_forward: 0 → 1     ← the reconciler's line, from the plan

✓ Apply complete — 1 action succeeded (0.1s)

Caveats
  profile:work
    ⚠ reload deferred: /proc is read-only     ← Warn renders before Info within a group
    ◉ sysctl -w net.ipv4.ip_forward=1
```

**A note's role answers ONE question — must the reader act?** A caveat or degraded fallback is `Role::Warn`; a report of work done on the side is `Role::Info`; an instruction goes through `SystemContext::instruction` / `NoteSink::instruction` and renders as a `Role::Info` note row, which no knob can suppress; nothing is `Role::Ok`. Brew's `==> Caveats` is a SECTION and carries no severity, so a brew body is classified by `packages::shared::brew_caveat_asks_the_reader_to_act`. `every_provider_note_takes_its_role_from_whether_the_reader_must_act` walks every `.report(` literal under `packages/**` and `system/**`.

Both land in one `NoteSink` and route through one rule (`NoteSink::report_tagged`), one collection point (`Reconciler::settle_action`) and one render path (`reconciler::render_caveats`, opened through `Printer::section_caveats` / `output::AccentHeading`). **Never grow a second drain or a second render path.** A context nobody drains settles on the printer, so a standalone caller loses nothing.

`SystemContext`'s fields are private: `report` and `run_silent` are the whole surface for output (`write_file`, `edit_file`, `wrote` and `remember` record files), so `cx.printer.status_simple` is not expressible. **Never add a `printer()` accessor.**

## Source-constraint mode (every `compose_with_sources` call site)

**`ConstraintMode::Report` is for read paths; every path that mutates the machine composes in `Enforce`.** Decide on what the command *does*; what it reads does not decide it: `backup run` reads config like `status` but executes hooks and writes snapshots, so it is `Enforce`. `Report` records a violation and continues; `Enforce` aborts on the first one.

| Mode | Commands |
|---|---|
| `Report` | `status`, `diff`, `verify`, `compliance *`, `backup list`, `checkin`, `decide` — anything whose whole job is to describe state (`decide`'s composition is a classification READ; its write is a decision-store row, and `Enforce` would disable answering exactly when a source violates a constraint) |
| `Enforce` | `apply`, `plan`, `daemon`, `backup run`, `backup restore`, `source add` — anything that runs a script, writes a file, or takes a snapshot |

`Report` is not "skip the check": `compose` still warns per violation, and any script surface a read path would EXECUTE is marked unrunnable in the composed spec (`composition::block_barred_scripts`). A new script surface a `Report`-mode command evaluates extends that marking too.

## Structured-output coverage

Every `cmd_*` function in `crates/cfgd/src/cli/` must have a row in `.claude/rules/structured-output-coverage.md`; `.claude/scripts/audit.sh` fails when one is missing.

## No `tracing::info!`/`warn!`/`error!` in the config/module/source domains

Banned anywhere under `crates/cfgd-core/src/{config,modules,sources}/` — the three domains turning user-authored YAML/TOML into typed config. Those macros write to a channel invisible without `RUST_LOG`, so an advisory routed there is one the user never sees. Use instead: collect the message into a `Vec<String>` the caller drains through `printer.deprecation(text)` — or `printer.alert(text)` for a run-affecting notice — at the command boundary; `CfgdConfig.deprecations` is the working example to extend.

The gate enforces this on the DOMAIN — every non-test `.rs` under those directories — never on a function-name shape. Escape hatch for a genuinely internal diagnostic, mirroring `native-ok:`:

```rust
tracing::warn!("cache miss for {}", key); // tracing-ok: internal cache-timing diagnostic, read under RUST_LOG alone
```

The marker counts only inside a comment, only with a reason, inherited only from the line or the line above. **Disqualified from the hatch regardless**: any message describing the user's own config, a key they wrote, or anything that changes what they should do next. "Internal" means the entire audience is someone already reading `RUST_LOG`.

## A tracing event never restates a Printer line

**If a `Printer` already says it on this path, the tracing event may not say it again** — the duplicate lands on the ONE stream the live region repaints, and a write bypassing the region strands the last paint of whatever bar is on screen.

```rust
// WRONG — the caller already prints "Signed artifact"
tracing::info!(reference = artifact_ref, "artifact signed with cosign");

// RIGHT — the fields are a debugging detail, the sentence is the Printer's
tracing::debug!(reference = artifact_ref, "artifact signed with cosign");
```

Demote to `debug!` when the event carries a field the printed line does not; delete it when it carries nothing extra.

**What the audit gate enforces, exactly.** `tracing::info!` is rejected in every non-test `.rs` under both crates, with one exemption and one hatch: **`daemon/` is exempt at any depth** (there the log IS the output, which is why the reconcile loop keeps `info` as its floor), and the `// tracing-ok: <why>` hatch applies. `warn!`/`error!` are NOT part of the audit gate — outside the three banned domains they reach the user. On the APPLY PATH (`reconciler/`, `packages/`) the two louder levels are mechanically enforced instead by `no_apply_path_warn_restates_a_printer_line` (`crates/cfgd/src/cli/tests.rs`): hatch or demote, because a restatement there lands at column 0 in the middle of the phase tree.

## The two mechanisms that keep tracing off the live region

One is the writer, in `output/`; the other is the default filter, in `main.rs`. Nothing outside `output/` may build a `MakeWriter` of its own, and nothing but `main.rs` picks a default filter.

- **`output::LiveTracingWriter`** (`output/tracing_writer.rs`) — the `MakeWriter` the binary installs: every event writes through the printer's `MultiProgress`, so it clears the bars, lands, and lets them repaint. Unattached, it writes plain stderr. The `every_subscriber_writes_through_a_folding_writer` fence (`output/tests/fences.rs`) keeps it the writer every subscriber takes, with a POSITIVE predicate; a non-terminal writer takes `// unfolded-writer-ok: <why>`.
- **`crates/cfgd/src/main.rs::tracing_filter_for(quiet, verbose, daemon)`** — the default filter: `warn` by default, `-v` debug, `-vv` trace, `--quiet` error. The RECONCILE LOOP keeps `info` as its floor (selected by `runs_reconcile_loop`); `daemon install`/`uninstall`/`status` report through the `Printer` and keep `warn`. `RUST_LOG` outranks all of it.

## `LiveBarState` is shared by every renderer writing one live region

`renderer::LiveBarState` (the live-bar count plus the broken-terminal latch) is held in an `Arc` and carried through `Printer::build_derived`: a derived renderer counting its own bars answers the routing gate "no bar is live" while the parent's spinner paints, and raw-writes over it. **Never mint a fresh `LiveBarState` for a renderer sharing an existing region.** A claim about a stranded paint is provable only on `Printer::for_test_live_terminal` (`shared-utils.md`, Test guards).

## The cursor is hidden for the life of the live region

`renderer::LiveBarGuard` — the ONE seam every bar passes through — hides the cursor as the count goes 0→1 and shows it as the count returns to 0 (`output/cursor.rs`); a per-bar toggle would flash it back mid-region. The first hide arms a `signal-hook` action on SIGINT/SIGTERM that restores the cursor, then emulates the default handler unless a cooperative owner called `output::claim_termination_signals()` first. A capture sink records the escape as a `TermLike` move; the scrollback capture carries neither escape, which is what keeps every golden a golden. `the_cursor_hides_on_the_first_bar_and_shows_when_the_last_drops` (`output/renderer/mod.rs`) pins it.
