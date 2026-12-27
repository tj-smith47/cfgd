//! The MCP tool surface cfgd exposes through brontes.
//!
//! cfgd's clap tree walks out to more tools than a client can usefully hold
//! in one `tools/list`. The groups below let a server be
//! launched against the slice of cfgd a session actually needs
//! (`cfgd mcp start --group modules`), and the hints let a client tell
//! `cfgd plan` apart from `cfgd apply` without reading prose.

use brontes::{Config, SchemaType, TaskMode, ToolAnnotations};
use clap::CommandFactory;

use crate::cli::{Cli, PathArg};

/// Examples block appended to `cfgd mcp --help`. brontes mints the `mcp`
/// command without cfgd's help convention (every top-level command carries an
/// `Examples:` block), so cfgd attaches one before mounting the subcommand.
const MCP_HELP_EXAMPLES: &str = "Examples:\n  \
    cfgd mcp start    # run the MCP server over stdio\n  \
    cfgd mcp tools    # list the tools the server exposes\n  \
    cfgd mcp stream   # stream events over the MCP transport";

/// The command tree a user can type: `Cli`'s own, with `mcp` mounted on it.
pub fn root_command(config: &Config) -> clap::Command {
    Cli::command().subcommand(brontes::command(Some(config)).after_help(MCP_HELP_EXAMPLES))
}

/// Commands that write nothing but cfgd's own state database and caches,
/// whatever arguments the call carries. A command with one flag that writes
/// (`doctor --fix`, `plan --from`) is no member.
const READ_ONLY: &[&str] = &[
    "alias list",
    "alias show",
    "backup list",
    "clusterconfigpolicy validate",
    "compliance",
    "compliance diff",
    "compliance history",
    "config get",
    "daemon status",
    "config show",
    "configpolicy validate",
    "diff",
    "explain",
    "host list",
    "host show",
    "log",
    "machineconfig validate",
    "module list",
    "module registry list",
    "module search",
    "module show",
    "module validate",
    "module keys list",
    "paths",
    "profile list",
    "profile show",
    "profile validate",
    "skill list",
    "source list",
    "source show",
    "source validate",
    "status",
    "verify",
];

/// Commands that block on `$EDITOR`. A tool call has no terminal to hand the
/// editor, so each would hang until the client gave up.
const INTERACTIVE: &[&str] = &[
    "config edit",
    "module edit",
    "profile edit",
    "secret edit",
    "source edit",
];

/// Commands that create or update state, and whatever their arguments delete
/// nothing and overwrite no file a user may have written. `pull` and `sync` move
/// the config repository forward and refuse a move that would replace an
/// uncommitted change.
const ADDITIVE: &[&str] = &[
    "alias set",
    "checkin",
    "compliance export",
    "config migrate",
    "config set",
    "decide",
    "doctor",
    "enroll",
    "host bind",
    "host set",
    "host unbind",
    "image pack",
    "module build",
    "module keys generate",
    "module registry add",
    "module registry rename",
    "module upgrade",
    "plan",
    "profile migrate",
    "profile switch",
    "pull",
    "secret encrypt",
    "secret init",
    "source add",
    "source create",
    "source override",
    "source priority",
    "source update",
    "sync",
    "upgrade",
];

/// Commands that remove or overwrite state a user could not trivially
/// reconstruct.
const DESTRUCTIVE: &[&str] = &[
    "alias delete",
    "config unset",
    "generate",
    "generate module",
    "generate profile",
    "host delete",
    "init",
    "module delete",
    "module keys rotate",
    "module registry remove",
    "daemon uninstall",
    "profile delete",
    "rollback",
    "secret decrypt",
    "skill remove",
    "source remove",
    "source replace",
];

/// Commands that can remove or overwrite state, and that leave nothing to do for
/// an identical second call. `apply` replaces files and restarts services, and
/// `daemon` and `daemon install` start the loop that applies. `module create`
/// applies under `--apply`. `module update` and `profile update` delete the
/// source of a file entry they remove, and `profile create` puts a link where each
/// file it adopts was. `module push --apply` replaces the cluster's `Module` of that
/// name. `module export`, `module pull`, the
/// `skill` pair and `workflow generate --force` write over files already there.
/// `backup gc` deletes the snapshots a `destination:` change stranded.
const DESTRUCTIVE_ONCE: &[&str] = &[
    "apply",
    "backup gc",
    "daemon",
    "daemon install",
    "module create",
    "module export",
    "module pull",
    "module push",
    "module update",
    "profile create",
    "profile update",
    "skill install",
    "skill update",
    "workflow generate",
];

/// Commands that can reach a git remote, a registry, a gateway, a package
/// server or a model API, or that run commands the config supplies. A command
/// that resolves modules is one: it clones a locked module no cache holds.
/// `every_open_world_hint_is_what_the_call_graph_says` derives this list.
const OPEN_WORLD: &[&str] = &[
    "apply",
    "backup gc",
    "backup restore",
    "backup rollback",
    "backup run",
    "checkin",
    "compliance",
    "compliance export",
    "daemon",
    "daemon install",
    "decide",
    "diff",
    "doctor",
    "enroll",
    "generate",
    "generate module",
    "generate profile",
    "image pack",
    "init",
    "module build",
    "module create",
    "module export",
    "module keys generate",
    "module keys rotate",
    "module list",
    "module pull",
    "module push",
    "module search",
    "module show",
    "module upgrade",
    "plan",
    "profile update",
    "pull",
    "source add",
    "source remove",
    "source replace",
    "source update",
    "status",
    "sync",
    "upgrade",
    "verify",
];

/// Commands that routinely run for minutes, or wait on a remote. Handed back
/// as task handles so a client can poll, stream progress and cancel instead
/// of holding one request open for the whole reconcile.
const LONG_RUNNING: &[&str] = &[
    "apply",
    "daemon install",
    "daemon uninstall",
    "image pack",
    "module build",
    "module pull",
    "module push",
    "module upgrade",
    "pull",
    "sync",
    "upgrade",
];

/// Group name → the top-level commands it covers. Membership reaches a
/// path's descendants, so naming `module` takes the whole `module` subtree.
const GROUPS: &[(&str, &str, &[&str])] = &[
    (
        "core",
        "Reconcile this machine: preview, apply, inspect drift, roll back",
        &[
            "apply", "plan", "status", "diff", "verify", "log", "rollback", "doctor", "paths",
            "backup",
        ],
    ),
    (
        "sources",
        "Where config comes from: remotes, sync, pending decisions, upgrades",
        &["source", "sync", "pull", "decide", "upgrade"],
    ),
    (
        "modules",
        "Author, publish and consume cfgd modules",
        &["module"],
    ),
    (
        "profiles",
        "Per-machine profile selection and authoring",
        &["profile", "host"],
    ),
    (
        "secrets",
        "Encrypt and decrypt sops-managed secrets",
        &["secret"],
    ),
    (
        "authoring",
        "Write cfgd resources: scaffolding, CRD validation, schema docs, aliases, skills",
        &[
            "init",
            "generate",
            "explain",
            "machineconfig",
            "configpolicy",
            "clusterconfigpolicy",
            "skill",
            "alias",
            "config",
            "workflow",
        ],
    ),
    (
        "fleet",
        "Device-gateway enrollment, daemon lifecycle and compliance evidence",
        &["daemon", "checkin", "enroll", "compliance"],
    ),
    (
        "image",
        "Pack a host directory into an OCI image",
        &["image"],
    ),
];

/// Publish every [`PathArg`] flag below `command` as a path. brontes types a
/// flag by its parser and reads one it does not know as a plain string.
fn typing_path_flags(mut cfg: Config, command: &clap::Command, path: &str) -> Config {
    for arg in command.get_arguments() {
        if arg.get_long().is_some()
            && arg.get_value_parser().type_id() == std::any::TypeId::of::<PathArg>()
        {
            cfg = cfg.flag_type_override(path, arg.get_id().as_str(), SchemaType::StringPath);
        }
    }
    for sub in command.get_subcommands() {
        cfg = typing_path_flags(cfg, sub, &format!("{path} {}", sub.get_name()));
    }
    cfg
}

/// Build the brontes configuration for cfgd's `mcp` subtree.
pub fn config() -> Config {
    let mut cfg = Config::default().tool_name_prefix("cfgd");

    // Every tool call starts cfgd as a child process, and none of them is the
    // place for cfgd's own errands. The release check would make every tool
    // reach GitHub, and `spec.migrationPolicy: Update` (or a call's `yes`)
    // would let a tool hinted read-only rewrite `cfgd.yaml`.
    cfg = cfg
        .default_env(cfgd_core::CFGD_NO_UPDATE_CHECK_ENV, "1")
        .default_env(cfgd_core::CFGD_MIGRATION_POLICY_ENV, "warn");

    // The bare root prints help. Annotated on its own because group membership
    // covers a path's descendants, and the root's descendants are the entire
    // tree.
    cfg = cfg.annotation("cfgd", read(false));

    let open = |path: &str| OPEN_WORLD.contains(&path);
    for path in READ_ONLY {
        cfg = cfg.annotation(*path, read(open(path)));
    }
    for path in ADDITIVE {
        cfg = cfg.annotation(*path, write(false, true, open(path)));
    }
    for path in DESTRUCTIVE {
        cfg = cfg.annotation(*path, write(true, false, open(path)));
    }

    for path in DESTRUCTIVE_ONCE {
        cfg = cfg.annotation(*path, write(true, true, open(path)));
    }

    // Each of these overwrites live data or prunes older snapshots, and none
    // is a no-op when repeated: a second `run` prunes again, a second
    // `restore` leaves another safety copy, a second `rollback` puts the
    // displaced contents back.
    for path in ["backup run", "backup restore", "backup rollback"] {
        cfg = cfg.annotation(path, write(true, false, open(path)));
    }

    for path in LONG_RUNNING {
        cfg = cfg.task_mode_for(*path, TaskMode::Detached);
    }

    // `mcp-server` is cfgd's own hand-rolled MCP server; exposing it as a
    // tool invites a client to start a second server inside this one.
    // `daemon run` runs in the foreground until killed, and `man` /
    // `completion` are shell-prompt artifacts.
    cfg = cfg
        .hide_command("mcp-server")
        .hide_command("daemon run")
        .hide_command("man")
        .hide_command("completion");
    for path in INTERACTIVE {
        cfg = cfg.hide_command(*path);
    }

    for (name, description, commands) in GROUPS {
        cfg = cfg
            .group(*name, commands.iter().copied())
            .group_description(*name, *description);
    }

    cfg = typing_path_flags(cfg, &Cli::command(), "cfgd");

    // The whole tree is more list than a client's context should spend on one
    // server, and the majority of it is authoring surface a session that
    // wants to reconcile a machine will never call. `core` is the slice
    // everyone needs; `--group`/`--command`/`--tool` widen it and `--all`
    // drops the pin entirely, so nothing here is reachable only by editing
    // this file.
    cfg.expose_group("core")
}

/// A read-only hint set. `destructive` and `idempotent` are left unset
/// because the spec only reads them when `read_only_hint` is not `true`.
fn read(open_world: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: Some(true),
        open_world_hint: Some(open_world),
        ..Default::default()
    }
}

/// A writing hint set: `idempotent` says whether a second identical call is a
/// no-op.
fn write(destructive: bool, idempotent: bool, open_world: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(destructive),
        idempotent_hint: Some(idempotent),
        open_world_hint: Some(open_world),
        ..Default::default()
    }
}
