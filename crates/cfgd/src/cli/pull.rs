use super::*;

use cfgd_core::daemon::PullOutcome;
use cfgd_core::output::{Doc, Printer, Role};

// no-header-ok: this verb reports what a git pull of the config directory
// did; it loads the config only to refuse a run that has none.
pub fn cmd_pull(run: &RunContext<'_>) -> anyhow::Result<()> {
    let printer = run.printer();
    printer.heading("Pull");

    run.config_and_profile()?;
    let config_dir = run.config_dir();

    let outcome = cfgd_core::daemon::git_pull_sync(config_dir);
    let refused = matches!(outcome, PullOutcome::Failed(_));
    render_pull(printer, config_dir, outcome);

    // The same operation `cfgd sync` runs as one of its legs, so the two
    // commands answer a refused pull with the same exit code; a wrapper
    // chaining on `cfgd pull &&` must not read a refusal as a completed pull.
    if refused {
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }
    Ok(())
}

/// Render the streaming spinner + buffered Doc for a pull outcome. Heading is
/// emitted by the caller so this helper composes inside both real `cmd_pull`
/// and snapshot tests that stub the outcome. `config_dir` is what was pulled.
pub fn render_pull(printer: &Printer, config_dir: &Path, outcome: PullOutcome) {
    // A directory under no version control has nothing to fetch, so nothing
    // animates: the spinner opens only over work that can happen.
    if outcome == PullOutcome::NotARepository {
        printer.status_simple(Role::Skipped, MSG_NOT_A_REPOSITORY);
        printer.emit(build_pull_doc(&PullOutput {
            status: "not_a_repository".to_string(),
            error: None,
        }));
        return;
    }

    let sp = printer.spinner("Pulling from remote");
    let (status, err) = match outcome {
        PullOutcome::Moved(_) => {
            sp.finish_ok("Pulled new changes from remote");
            ("pulled", None)
        }
        // verdict-row-ok: nothing was fetched; this reports the checkout's state
        PullOutcome::UpToDate => {
            sp.finish_ok("Already up to date");
            ("up_to_date", None)
        }
        PullOutcome::Failed(e) => {
            sp.finish_warn("Pull failed")
                .detail(cfgd_core::daemon::pull_failure_summary(&e.message));
            printer.hint(local_pull_next_step(&e, config_dir, "cfgd pull"));
            ("failed", Some(e.message))
        }
        // Returned above; the arm exists so a new variant is classified here.
        PullOutcome::NotARepository => ("not_a_repository", None),
    };

    printer.emit(build_pull_doc(&PullOutput {
        status: status.to_string(),
        error: err,
    }));
}

/// Build the buffered `Doc` that carries the final `PullOutput` payload.
/// Pure function so snapshot tests can drive the JSON path without standing
/// up a git remote.
pub fn build_pull_doc(output: &PullOutput) -> Doc {
    Doc::new().with_data(output)
}
