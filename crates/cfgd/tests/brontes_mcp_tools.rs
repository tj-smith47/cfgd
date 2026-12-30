//! Dogfood test: cfgd's CLI tree must produce a valid brontes tool list under
//! the configuration the binary actually ships.
//!
//! Exercises brontes' library API against the full cfgd clap surface so that
//! a regression in either crate (cfgd Cli reshape, brontes walker behaviour)
//! is caught here before it reaches downstream consumers. `generate_tools`
//! rejects a config path that names no walked command, so the annotation and
//! group tables in `cfgd::mcp::brontes` are pinned against the clap tree too.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::process::Stdio;

use cfgd::{Cli, mcp::brontes as mcp};
use clap::CommandFactory;

mod cfgd_binary;

/// Every tool the config can serve, with the shipped default trim lifted.
///
/// The classification and hiding rules below are properties of the whole
/// surface, not of whichever slice happens to be pinned — checking them
/// against the trimmed default would stop covering a command the moment it
/// fell outside the pinned group.
fn all_tools() -> Vec<brontes::Tool> {
    brontes::generate_tools(&Cli::command(), &mcp::config().expose_all())
        .expect("cfgd CLI must produce a valid brontes tool list")
}

fn tool_names() -> Vec<String> {
    all_tools().iter().map(|t| t.name.to_string()).collect()
}

/// Tool names a server started with no selection flags actually serves.
fn shipped_tool_names() -> Vec<String> {
    brontes::generate_tools(&Cli::command(), &mcp::config())
        .expect("the shipped config must produce a tool list")
        .iter()
        .map(|t| t.name.to_string())
        .collect()
}

#[test]
fn cfgd_cli_produces_valid_brontes_tool_list() {
    let names = tool_names();
    assert!(!names.is_empty(), "expected at least one tool");
    for name in &names {
        assert!(
            name == "cfgd" || name.starts_with("cfgd_"),
            "tool name must start with cfgd prefix, got {name}"
        );
    }
}

#[test]
fn every_tool_carries_a_safety_hint() {
    // A client decides whether to prompt from `readOnlyHint`, so a command
    // added to the CLI without a row in one of the classification tables is a
    // tool the client has to guess about. Fail here instead.
    let tools = all_tools();

    let unclassified: Vec<&str> = tools
        .iter()
        .filter(|t| {
            t.annotations
                .as_ref()
                .and_then(|a| a.read_only_hint)
                .is_none()
        })
        .map(|t| t.name.as_ref())
        .collect();

    assert!(
        unclassified.is_empty(),
        "every tool needs a readOnlyHint; add these to a table in cfgd::mcp::brontes: {unclassified:?}"
    );
}

#[test]
fn a_path_flag_is_published_as_a_path() {
    let tools = all_tools();
    for (name, flag) in [
        ("cfgd_apply", "plan"),
        ("cfgd_backup_restore", "to"),
        ("cfgd_module_push", "key"),
        ("cfgd_generate", "home"),
    ] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        let schema = &tool.input_schema["properties"]["flags"]["properties"][flag];
        assert_eq!(schema["format"], "path", "{name} --{flag}: {schema}");
    }
}

#[test]
fn plan_and_apply_are_distinguishable() {
    let tools = all_tools();
    let hint = |name: &str| {
        tools
            .iter()
            .find(|t| t.name.as_ref() == name)
            .unwrap_or_else(|| panic!("expected tool {name}"))
            .annotations
            .clone()
            .unwrap_or_else(|| panic!("{name} must carry annotations"))
    };

    assert_eq!(
        hint("cfgd_plan").destructive_hint,
        Some(false),
        "plan replaces nothing"
    );
    assert_eq!(
        hint("cfgd_apply").read_only_hint,
        Some(false),
        "apply changes the machine"
    );
    assert_eq!(
        hint("cfgd_apply").destructive_hint,
        Some(true),
        "apply can replace files and restart services"
    );
}

#[test]
fn host_verbs_carry_the_hints_alias_verbs_carry() {
    let tools = all_tools();
    let hint = |name: &str| {
        tools
            .iter()
            .find(|t| t.name.as_ref() == name)
            .unwrap_or_else(|| panic!("expected tool {name}"))
            .annotations
            .clone()
            .unwrap_or_else(|| panic!("{name} must carry annotations"))
    };
    for (host, alias) in [
        ("cfgd_host_list", "cfgd_alias_list"),
        ("cfgd_host_show", "cfgd_alias_show"),
        ("cfgd_host_set", "cfgd_alias_set"),
        ("cfgd_host_delete", "cfgd_alias_delete"),
    ] {
        let (h, a) = (hint(host), hint(alias));
        assert_eq!(h.read_only_hint, a.read_only_hint, "{host} vs {alias}");
        assert_eq!(h.destructive_hint, a.destructive_hint, "{host} vs {alias}");
    }
    for writer in ["cfgd_host_bind", "cfgd_host_unbind"] {
        assert_eq!(hint(writer).read_only_hint, Some(false), "{writer} writes");
        assert_eq!(
            hint(writer).destructive_hint,
            Some(false),
            "{writer} records a binding and removes nothing"
        );
    }
}

#[test]
fn backup_run_is_annotated_destructive_and_non_idempotent() {
    // Retention pruning deletes superseded snapshots, the hooks stop and start
    // services, and a second identical call snapshots and prunes again — the
    // ADDITIVE table's "creates or updates without removing anything, safe to
    // repeat" contract is false for it, and a client trusting that would call
    // it without prompting.
    let tools = all_tools();
    let annotations = tools
        .iter()
        .find(|t| t.name.as_ref() == "cfgd_backup_run")
        .expect("expected tool cfgd_backup_run")
        .annotations
        .clone()
        .expect("cfgd_backup_run must carry annotations");

    assert_eq!(annotations.read_only_hint, Some(false));
    assert_eq!(
        annotations.destructive_hint,
        Some(true),
        "retention pruning removes snapshots and the hooks restart services"
    );
    assert_eq!(
        annotations.idempotent_hint,
        Some(false),
        "a second call takes another snapshot and prunes again"
    );
}

#[test]
fn hangs_and_nested_servers_are_not_tools() {
    let names = tool_names();
    for hidden in [
        // A tool that starts a second MCP server inside this one.
        "cfgd_mcp-server",
        // Runs in the foreground until killed.
        "cfgd_daemon_run",
        // Block on $EDITOR, which a tool call has no terminal for.
        "cfgd_config_edit",
        "cfgd_module_edit",
        "cfgd_profile_edit",
        "cfgd_secret_edit",
        "cfgd_source_edit",
        // Shell-prompt artifacts.
        "cfgd_man",
        "cfgd_completion",
    ] {
        assert!(
            !names.iter().any(|n| n == hidden),
            "{hidden} must stay out of the tool list"
        );
    }
}

#[test]
fn groups_slice_the_surface_into_usable_servers() {
    let cfg = mcp::config();
    let full = tool_names().len();

    for group in [
        "core",
        "sources",
        "modules",
        "profiles",
        "secrets",
        "authoring",
        "fleet",
        "image",
    ] {
        let tools = brontes::generate_tools(&Cli::command(), &cfg.clone().expose_group(group))
            .unwrap_or_else(|e| panic!("group {group} must resolve to a tool list: {e}"));
        assert!(
            !tools.is_empty(),
            "group {group} must select at least one tool"
        );
        assert!(
            tools.len() < full,
            "group {group} selected all {full} tools, which defeats the point of grouping"
        );
    }

    let core = brontes::generate_tools(&Cli::command(), &cfg.expose_group("core"))
        .expect("core group must resolve");
    let names: Vec<&str> = core.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        names.contains(&"cfgd_apply") && names.contains(&"cfgd_plan"),
        "the core group must carry the reconcile commands, got: {names:?}"
    );
}

#[test]
fn a_server_started_with_no_flags_serves_the_core_group() {
    // The whole surface is more list than a client's context should spend on
    // one server, so the default is a slice. Which slice is a promise to
    // anyone who registered cfgd without selection flags.
    let shipped = shipped_tool_names();
    let core = brontes::generate_tools(&Cli::command(), &mcp::config().expose_group("core"))
        .expect("core group must resolve")
        .iter()
        .map(|t| t.name.to_string())
        .collect::<Vec<_>>();

    assert_eq!(shipped, core, "the shipped default must be the core group");
    assert!(
        shipped.len() < tool_names().len(),
        "the default must actually trim the surface"
    );
    assert!(
        shipped.contains(&"cfgd_apply".to_string()),
        "reconciling a machine is what cfgd is for: {shipped:?}"
    );
}

type Declared = (String, Option<String>);

/// The dispatch arms of the CLI: each command path with the calls its
/// arm makes, spelled as the call graph's callee matcher reads them.
#[derive(Default)]
struct Dispatch {
    path: Vec<String>,
    arms: BTreeMap<String, String>,
}

/// The command variant a pattern names, `Some(None)` for the bare parent.
fn command_variant(pat: &syn::Pat) -> Option<Option<String>> {
    let path = match pat {
        syn::Pat::Struct(p) => &p.path,
        syn::Pat::Path(p) => &p.path,
        syn::Pat::TupleStruct(p) if p.path.is_ident("Some") => {
            return p.elems.first().and_then(command_variant);
        }
        syn::Pat::TupleStruct(p) => &p.path,
        syn::Pat::Ident(p) if p.ident == "None" => return Some(None),
        _ => return None,
    };
    let owner = path.segments.iter().rev().nth(1)?.ident.to_string();
    owner.ends_with("Command").then(|| {
        Some(
            path.segments
                .last()
                .unwrap()
                .ident
                .to_string()
                .to_lowercase(),
        )
    })
}

/// Whether `m` matches on a command, which a leaf's own `match` does not.
fn dispatches(m: &syn::ExprMatch) -> bool {
    m.arms
        .iter()
        .any(|a| matches!(command_variant(&a.pat), Some(Some(_))))
}

impl<'ast> syn::visit::Visit<'ast> for Dispatch {
    fn visit_expr_match(&mut self, m: &'ast syn::ExprMatch) {
        if !dispatches(m) {
            return syn::visit::visit_expr_match(self, m);
        }
        for arm in &m.arms {
            let Some(variant) = command_variant(&arm.pat) else {
                continue;
            };
            let named = variant.is_some();
            self.path.extend(variant);
            self.arms.entry(self.path.join("_")).or_default();
            syn::visit::visit_expr(self, &arm.body);
            if named {
                self.path.pop();
            }
        }
    }
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(f) = &*call.func
            && let Some(code) = self.arms.get_mut(&self.path.join("_"))
        {
            let segments: Vec<String> = f
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            code.push_str(&segments.join("::"));
            code.push_str("( ");
        }
        syn::visit::visit_expr_call(self, call);
    }
}

/// Every served tool, with whether its command's code can reach a remote,
/// from the one constructor of each kind of outbound call.
fn tools_reaching_a_remote() -> BTreeMap<String, bool> {
    tools_reaching(&[
        // Every HTTP client: registries, the gateway, releases, model APIs.
        "http_agent(",
        // git against a remote, by CLI and by libgit2.
        "git_cmd_safe(",
        "RemoteCallbacks",
        // Package managers: a tool install, and a version from an index.
        "provision_tool(",
        ".available_version(",
        ".available_version_memoized(",
        // A command the config supplies.
        "execute_script(",
        // The cluster's API server.
        "Client::try_default(",
        // A secret backend: `sops` asks the KMS a `.sops.yaml` names. The calls
        // go through the trait, so the fold starts at them.
        ".encrypt_file(",
        ".decrypt_file(",
        // A secret provider: its CLI asks a vault.
        "provider.resolve(",
    ])
}

/// Every served tool, with whether its command's code can print a secret in
/// the clear, from the one producer of each kind of value that may hold one.
fn tools_reaching_a_secret() -> BTreeMap<String, bool> {
    tools_reaching(&[
        // The plaintext of an encrypted file.
        ".decrypt_file(",
        // Whether a declared env value renders whole: `--show-values` and
        // `--mask-env-values` both answer yes, and `-o json` never masks.
        "EnvValueMasking::of(",
        // The line a managed env file holds beside the one it should.
        ".display_values(",
        // A system setting's two values, an `environment` variable's included,
        // and the stored snapshots holding them.
        "system_checks_from_diffs(",
        ".get_compliance_snapshot(",
        // What a script printed during an apply, stored as it was captured.
        "entry.script_output",
        // The config document's own values. A subscription's `overrides.env`
        // declares a variable there, and this prints it unmasked.
        "printed_value(",
    ])
}

/// Every served tool, with whether its command's code can reach one of
/// `primitives`: the fold climbs from them to the function each dispatch arm
/// calls.
fn tools_reaching(primitives: &[&str]) -> BTreeMap<String, bool> {
    use cfgd_core::test_helpers::{
        WORKSPACE_CRATES, callers_reaching, reaches_fn, walked_file_body, workspace_declarations,
        workspace_root,
    };
    let declared = workspace_declarations(WORKSPACE_CRATES);
    // Above the handlers sits only the dispatch every command shares.
    let rows: Vec<_> = declared
        .rows
        .iter()
        .filter(|(name, _, _)| name != "execute" && name != "main")
        .collect();
    let mut seeds: Vec<Declared> = Vec::new();
    for primitive in primitives {
        let before = seeds.len();
        seeds.extend(
            rows.iter()
                .filter(|(_, _, code)| code.contains(primitive))
                .map(|(name, owner, _)| (name.clone(), owner.clone())),
        );
        assert!(seeds.len() > before, "nothing calls `{primitive}` any more");
    }
    let reaching = callers_reaching(&rows, &seeds);

    let mut dispatch = Dispatch::default();
    // `cmd_daemon` hands its own subcommands on.
    for (file, function, under) in [
        ("mod.rs", "execute", None),
        ("daemon.rs", "cmd_daemon", Some("daemon")),
    ] {
        let path = workspace_root().join("crates/cfgd/src/cli").join(file);
        let source = walked_file_body(&path);
        let parsed = syn::parse_file(&source).expect("the dispatch source parses");
        let dispatcher = parsed
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Fn(f) if f.sig.ident == function => Some(f),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{file} declares {function}"));
        dispatch.path = under.map(str::to_string).into_iter().collect();
        syn::visit::Visit::visit_item_fn(&mut dispatch, dispatcher);
    }

    tool_names()
        .into_iter()
        .filter(|name| name != "cfgd")
        .map(|name| {
            // clap writes `MachineConfig` as `machineconfig` or with a hyphen,
            // by the variant.
            let mut path = name.trim_start_matches("cfgd_").replace('-', "");
            // A subcommand its parent's handler reads for itself, such as
            // `generate module`, is judged by that handler.
            let arm = loop {
                match (dispatch.arms.get(&path), path.rfind('_')) {
                    (Some(arm), _) => break arm,
                    (None, Some(parent)) => path.truncate(parent),
                    (None, None) => panic!("no dispatch arm names {name}"),
                }
            };
            assert!(!arm.is_empty(), "the arm dispatching {name} calls nothing");
            let reaches = reaching
                .iter()
                .any(|(f, owner)| reaches_fn(arm, f, owner.as_deref()));
            (name, reaches)
        })
        .collect()
}

#[test]
fn every_open_world_hint_is_what_the_call_graph_says() {
    // The fold cannot read an argument, so a caller that switches the network
    // off with one is named here with that argument.
    const OFFLINE_BY_ARGUMENT: &[&str] = &[
        // Composes with `refresh = false`, which reads the source cache.
        "cfgd_backup_list",
        // Applies an empty profile and no module, which plans env files alone.
        "cfgd_module_delete",
    ];
    // The two secret tools start `sops` with the age key and the `.sops.yaml`
    // that `secret init` writes, and `sops` asks a remote only when the user has
    // put a KMS in that file.
    const LOCAL_KEY: &[&str] = &["cfgd_secret_encrypt", "cfgd_secret_decrypt"];
    // Starts the reconcile loop through the service manager, which the fold
    // cannot see into. The loop itself is `cfgd_daemon`.
    const THROUGH_THE_SERVICE_MANAGER: &[&str] = &["cfgd_daemon_install"];
    let reach = tools_reaching_a_remote();
    let hinted_closed = [OFFLINE_BY_ARGUMENT, LOCAL_KEY].concat();
    for name in &hinted_closed {
        assert!(reach[*name], "{name} needs no exception any more");
    }
    for name in THROUGH_THE_SERVICE_MANAGER {
        assert!(!reach[*name], "{name} needs no exception any more");
    }
    let wrong: Vec<String> = all_tools()
        .iter()
        .filter(|t| t.name != "cfgd")
        .filter_map(|t| {
            let name = t.name.to_string();
            let want = (reach[&name] && !hinted_closed.contains(&name.as_str()))
                || THROUGH_THE_SERVICE_MANAGER.contains(&name.as_str());
            let hint = t.annotations.as_ref().and_then(|a| a.open_world_hint);
            (hint != Some(want)).then(|| format!("{name}: hinted {hint:?}, the code says {want}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "correct OPEN_WORLD in cfgd::mcp::brontes:\n{}",
        wrong.join("\n")
    );
}

/// The one effect the table gives a tool.
fn effect_of(tool: &brontes::Tool) -> mcp::Effect {
    let command = match tool.name.strip_prefix("cfgd_") {
        Some(path) => path.replace('_', " "),
        None => tool.name.to_string(),
    };
    let effects: Vec<mcp::Effect> = mcp::EFFECTS
        .iter()
        .flat_map(|(effect, paths)| paths.iter().map(move |path| (*effect, *path)))
        .filter(|(_, path)| *path == command)
        .map(|(effect, _)| effect)
        .collect();
    assert_eq!(
        effects.len(),
        1,
        "`{command}` stands in one list of cfgd::mcp::brontes::EFFECTS: {effects:?}"
    );
    effects[0]
}

#[test]
fn every_tool_is_read_only_or_writes_or_discloses_secrets() {
    for tool in all_tools() {
        let hints = tool.annotations.clone().unwrap_or_default();
        let hinted = (hints.read_only_hint, hints.destructive_hint);
        let want = match effect_of(&tool) {
            mcp::Effect::ReadOnly => (Some(true), None),
            mcp::Effect::DisclosesSecrets => (Some(false), Some(false)),
            mcp::Effect::Writes { destructive, .. } => (Some(false), Some(destructive)),
        };
        assert_eq!(hinted, want, "{}", tool.name);
    }
}

#[test]
fn no_tool_that_can_print_a_secret_is_hinted_read_only() {
    // Shares the body of `config get`, and the key it builds names one entry of
    // `spec.aliases`, which holds a command line and no variable.
    const ONE_ALIAS_BY_KEY: &str = "cfgd_alias_show";
    let reach = tools_reaching_a_secret();
    assert!(
        reach[ONE_ALIAS_BY_KEY],
        "{ONE_ALIAS_BY_KEY} needs no exception any more"
    );
    let wrong: Vec<String> = all_tools()
        .iter()
        .filter(|t| t.name != "cfgd")
        .filter_map(|t| {
            let reaches = reach[t.name.as_ref()] && t.name != ONE_ALIAS_BY_KEY;
            match effect_of(t) {
                mcp::Effect::ReadOnly if reaches => Some(format!("{} can print one", t.name)),
                mcp::Effect::DisclosesSecrets if !reaches => {
                    Some(format!("{} prints none any more", t.name))
                }
                _ => None,
            }
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "a client runs a read-only tool without asking; correct DISCLOSES_SECRETS in \
         cfgd::mcp::brontes:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn secret_decrypt_asks_first_and_is_not_called_destructive() {
    let tools = all_tools();
    let decrypt = tools
        .iter()
        .find(|t| t.name == "cfgd_secret_decrypt")
        .and_then(|t| t.annotations.as_ref())
        .expect("cfgd_secret_decrypt carries annotations");
    assert_eq!(decrypt.read_only_hint, Some(false));
    assert_eq!(decrypt.destructive_hint, Some(false));
}

#[test]
fn a_tool_that_writes_nothing_takes_no_argument_nobody_judged() {
    // `doctor` was hinted read-only until its `--fix` installed a package.
    // Every argument of a read-only tool, and of one that discloses secrets, is
    // listed here once somebody has checked that it makes the command write
    // nothing.
    const JUDGED: &[&str] = &[
        "cfgd_secret_decrypt file",
        "cfgd_status module",
        "cfgd_status scan",
        "cfgd_status exit_code",
        "cfgd_status show_values",
        "cfgd_status show_scripts",
        "cfgd_status show_all",
        "cfgd_diff module",
        "cfgd_diff exit_code",
        "cfgd_log limit",
        "cfgd_log show_output",
        "cfgd_profile_show name",
        "cfgd_profile_show resolved",
        "cfgd_profile_show show_values",
        "cfgd_profile_validate source",
        "cfgd_verify module",
        "cfgd_verify exit_code",
        "cfgd_module_show name",
        "cfgd_module_show resolved",
        "cfgd_module_show show_values",
        "cfgd_module_show show_scripts",
        "cfgd_module_show show_all",
        "cfgd_module_search query",
        "cfgd_module_keys_list dir",
        "cfgd_module_validate source",
        "cfgd_source_show name",
        "cfgd_source_show show_values",
        "cfgd_source_validate source",
        "cfgd_backup_list name",
        "cfgd_backup_list snapshots",
        "cfgd_explain resource",
        "cfgd_explain recursive",
        "cfgd_machineconfig_validate source",
        "cfgd_configpolicy_validate source",
        "cfgd_clusterconfigpolicy_validate source",
        "cfgd_skill_list global",
        "cfgd_config_show resolved",
        "cfgd_config_get key",
        "cfgd_alias_show name",
        "cfgd_host_show resolved",
        "cfgd_compliance_history since",
        "cfgd_compliance_diff base_id",
        "cfgd_compliance_diff target_id",
    ];
    let mut root = Cli::command();
    root.build();
    let mut unjudged = Vec::new();
    for tool in all_tools() {
        if matches!(effect_of(&tool), mcp::Effect::Writes { .. }) {
            continue;
        }
        let mut cmd = &root;
        for part in tool.name.split('_').skip(1) {
            cmd = cmd.find_subcommand(part).expect("a tool names a command");
        }
        for arg in cmd.get_arguments() {
            let id = arg.get_id().as_str();
            if arg.is_global_set() || matches!(id, "help" | "version") {
                continue;
            }
            let row = format!("{} {id}", tool.name);
            if !JUDGED.contains(&row.as_str()) {
                unjudged.push(row);
            }
        }
    }
    assert!(
        unjudged.is_empty(),
        "check that each argument writes nothing, then list it, or list the command as one that \
         writes:\n{}",
        unjudged.join("\n")
    );
}

#[test]
fn no_tool_hinted_as_keeping_state_can_replace_or_delete_it() {
    // Every tool that writes under `destructiveHint: false`, with each of its
    // arguments, is listed here once somebody has checked that no value of any of them
    // makes the command delete something or overwrite a file the user may have
    // written. A setter that stores the value the call names is no replacement,
    // and neither is `secret encrypt`, which `secret decrypt` undoes.
    const JUDGED: &[(&str, &[&str])] = &[
        ("cfgd_alias_set", &["name", "command"]),
        ("cfgd_checkin", &["server_url", "api_key", "device_id"]),
        ("cfgd_compliance_export", &[]),
        ("cfgd_config_migrate", &["write"]),
        ("cfgd_config_set", &["key", "value"]),
        ("cfgd_decide", &["action", "resource", "source", "all"]),
        ("cfgd_doctor", &["fix"]),
        (
            "cfgd_enroll",
            &["server_url", "token", "ssh_key", "gpg_key", "username"],
        ),
        ("cfgd_host_bind", &["name"]),
        ("cfgd_host_set", &["name", "entry_profile"]),
        ("cfgd_host_unbind", &[]),
        (
            "cfgd_image_pack",
            &[
                "dir",
                "artifact",
                "platform",
                "entrypoint",
                "cmd",
                "env",
                "working_dir",
                "user",
                "label",
                "annotation",
                "sign",
                "key",
                "attest",
                "base",
                "lock",
            ],
        ),
        (
            "cfgd_module_build",
            &["dir", "target", "base_image", "artifact", "sign", "key"],
        ),
        ("cfgd_module_keys_generate", &["dir"]),
        ("cfgd_module_registry_add", &["url", "name"]),
        ("cfgd_module_registry_rename", &["name", "new_name"]),
        ("cfgd_module_upgrade", &["name", "ref_", "allow_unsigned"]),
        (
            "cfgd_plan",
            &[
                "from",
                "phase",
                "skip",
                "only",
                "module",
                "with_profile",
                "skip_scripts",
                "context",
            ],
        ),
        ("cfgd_profile_migrate", &["name", "all", "dry_run"]),
        ("cfgd_profile_switch", &["name"]),
        ("cfgd_pull", &[]),
        ("cfgd_secret_encrypt", &["file"]),
        ("cfgd_secret_init", &[]),
        (
            "cfgd_source_add",
            &[
                "url",
                "name",
                "branch",
                "source_profile",
                "accept_recommended",
                "priority",
                "opt_in",
                "sync_interval",
                "auto_apply",
                "pin_version",
                "require_signed_commits",
                "allow_scripts",
            ],
        ),
        ("cfgd_source_create", &["name", "description"]),
        (
            "cfgd_source_override",
            &["source", "action", "path", "value"],
        ),
        ("cfgd_source_priority", &["name", "value"]),
        (
            "cfgd_source_update",
            &[
                "name",
                "require_signed_commits",
                "no_require_signed_commits",
                "allow_scripts",
                "no_allow_scripts",
            ],
        ),
        ("cfgd_sync", &[]),
        ("cfgd_upgrade", &["check", "require_cosign"]),
    ];
    let mut root = Cli::command();
    root.build();
    let judged: BTreeMap<&str, &[&str]> = JUDGED.iter().copied().collect();
    let mut wrong = Vec::new();
    let mut keeping = Vec::new();
    for tool in all_tools() {
        let mcp::Effect::Writes {
            destructive: false, ..
        } = effect_of(&tool)
        else {
            continue;
        };
        keeping.push(tool.name.to_string());
        let Some(listed) = judged.get(tool.name.as_ref()) else {
            wrong.push(format!("{} is not judged", tool.name));
            continue;
        };
        let mut cmd = &root;
        for part in tool.name.split('_').skip(1) {
            cmd = cmd.find_subcommand(part).expect("a tool names a command");
        }
        let taken: Vec<&str> = cmd
            .get_arguments()
            .filter(|arg| !arg.is_global_set())
            .map(|arg| arg.get_id().as_str())
            .filter(|id| !matches!(*id, "help" | "version"))
            .collect();
        for id in taken.iter().filter(|id| !listed.contains(id)) {
            wrong.push(format!("{} {id} is not judged", tool.name));
        }
        for id in listed.iter().filter(|id| !taken.contains(id)) {
            wrong.push(format!("{} takes no {id} any more", tool.name));
        }
    }
    for name in judged.keys() {
        if !keeping.iter().any(|kept| kept == name) {
            wrong.push(format!("{name} is listed and not hinted as keeping state"));
        }
    }
    assert!(
        wrong.is_empty(),
        "check that nothing is deleted or overwritten, then list it, or hint the tool \
         destructive:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_flag_that_writes_takes_the_read_only_hint_away() {
    let tools = all_tools();
    let hints = |name: &str| {
        tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.annotations.clone())
            .unwrap_or_else(|| panic!("{name} must carry annotations"))
    };
    for writer in ["cfgd_plan", "cfgd_doctor", "cfgd_daemon", "cfgd_generate"] {
        assert_eq!(hints(writer).read_only_hint, Some(false), "{writer}");
    }
}

#[test]
fn every_tool_hinted_destructive_says_what_a_call_destroys() {
    const DESTROYS: &[(&str, &str)] = &[
        ("cfgd_alias_delete", "removes the alias"),
        ("cfgd_apply", "replaces files and uninstalls packages"),
        ("cfgd_backup_gc", "deletes stranded snapshots"),
        ("cfgd_backup_restore", "overwrites the live path"),
        ("cfgd_backup_rollback", "overwrites the live path"),
        ("cfgd_backup_run", "deletes the snapshots retention drops"),
        ("cfgd_config_unset", "removes the stored value"),
        ("cfgd_daemon", "runs the loop that applies"),
        ("cfgd_daemon_install", "starts the loop that applies"),
        ("cfgd_daemon_uninstall", "removes the service definition"),
        ("cfgd_generate", "writes over the files it generates"),
        ("cfgd_generate_module", "writes over the module's files"),
        ("cfgd_generate_profile", "writes over the profile's file"),
        ("cfgd_host_delete", "removes the host entry"),
        (
            "cfgd_init",
            "`apply` replaces files and uninstalls packages",
        ),
        ("cfgd_module_create", "`apply` applies the module"),
        ("cfgd_module_delete", "deletes the module's directory"),
        ("cfgd_module_export", "writes over an earlier export"),
        ("cfgd_module_keys_rotate", "replaces the signing key pair"),
        ("cfgd_module_pull", "writes over the output directory"),
        ("cfgd_module_push", "`apply` replaces the cluster's Module"),
        ("cfgd_module_registry_remove", "removes the registry entry"),
        (
            "cfgd_module_update",
            "deletes a removed entry's source file",
        ),
        (
            "cfgd_profile_create",
            "`files` puts a link where each file was",
        ),
        ("cfgd_profile_delete", "deletes the profile's file"),
        (
            "cfgd_profile_update",
            "deletes a removed entry's source file",
        ),
        ("cfgd_rollback", "overwrites files with earlier content"),
        ("cfgd_skill_install", "writes over a skill of that name"),
        ("cfgd_skill_remove", "deletes the skill's files"),
        ("cfgd_skill_update", "writes over the installed skill"),
        (
            "cfgd_source_remove",
            "removes the source's files and packages",
        ),
        (
            "cfgd_source_replace",
            "removes what only the old source declared",
        ),
        (
            "cfgd_workflow_generate",
            "`force` writes over the workflow file",
        ),
    ];
    let hinted: BTreeSet<String> = all_tools()
        .iter()
        .filter(|tool| {
            let hints = tool.annotations.as_ref();
            hints.and_then(|h| h.destructive_hint) == Some(true)
        })
        .map(|tool| tool.name.to_string())
        .collect();
    let listed: BTreeSet<String> = DESTROYS
        .iter()
        .map(|(tool, destroyed)| {
            assert!(!destroyed.trim().is_empty(), "{tool} names nothing");
            tool.to_string()
        })
        .collect();
    assert_eq!(
        hinted, listed,
        "a destructive hint and what the call destroys are stated together"
    );
}

/// `--state-dir` is the flag's one spelling, so a client writing the id of the
/// argument is told, and the command does not run without the value.
#[test]
fn a_flag_spelled_with_underscores_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let answer = call_tool(
        cfgd_binary::cfgd_bin().expect("the binary under test"),
        "cfgd_paths",
        serde_json::json!({"state_dir": dir.path(), "output": "json"}),
    );
    let refused = !answer["error"].is_null() || answer["result"]["isError"] == true;
    assert!(refused, "{answer}");
    assert!(answer.to_string().contains("state_dir"), "{answer}");
}

/// The answer of a real `cfgd mcp start`, serving `sources` beside the default
/// group, to one `tools/call`.
fn call_tool(
    mut server: std::process::Command,
    tool: &str,
    flags: serde_json::Value,
) -> serde_json::Value {
    let mut child = server
        .args(["mcp", "start", "--group", "sources"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the server starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    for request in [
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "t", "version": "1"},
        }}),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": tool, "arguments": {"flags": flags},
        }}),
    ] {
        writeln!(stdin, "{request}").expect("the server reads its requests");
    }
    let answer = std::io::BufReader::new(child.stdout.take().expect("stdout is piped"))
        .lines()
        .map(|line| line.expect("the server's answer reads"))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .find(|message| message["id"] == 2)
        .expect("the call is answered");
    drop(stdin);
    child.wait().expect("the server ends with its input");
    answer
}

#[test]
fn a_tool_call_makes_no_release_check_and_aligns_no_config() {
    let mut releases = mockito::Server::new();
    let asked = releases
        .mock("GET", mockito::Matcher::Any)
        .with_body("[]")
        .expect(0)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfgd.yaml");
    let behind = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  migrationPolicy: Update\n";
    std::fs::write(&config, behind).unwrap();
    let api = releases.url();
    let cfgd = || {
        let mut cmd = cfgd_binary::cfgd_bin().expect("the binary under test");
        cmd.env_remove(cfgd_core::CFGD_NO_UPDATE_CHECK_ENV)
            .env(cfgd_core::CFGD_GITHUB_API_BASE_ENV, &api)
            .env(cfgd_core::CFGD_CONFIG_ENV, &config);
        cmd
    };

    let answer = call_tool(cfgd(), "cfgd_paths", serde_json::json!({"yes": true}));
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    asked.assert();
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        behind,
        "a tool call leaves the config as it found it"
    );
    let served = cfgd()
        .env(cfgd_core::CFGD_MIGRATION_POLICY_ENV, "ignore")
        .arg("mcp-server")
        .stdin(Stdio::null())
        .output()
        .expect("cfgd mcp-server runs");
    assert!(served.status.success(), "{served:?}");
    asked.assert();

    // The same command outside a tool call does both, so the call above had
    // something to withhold.
    asked.remove();
    let asked = releases
        .mock("GET", mockito::Matcher::Any)
        .with_body("[]")
        .expect(1)
        .create();
    let ran = cfgd().arg("paths").output().expect("cfgd paths runs");
    assert!(ran.status.success(), "{ran:?}");
    asked.assert();
    assert_ne!(std::fs::read_to_string(&config).unwrap(), behind);
}

/// A tool names each flag as `--help` spells it, so a flag of several words reaches
/// the command.
#[test]
fn a_flag_of_several_words_reaches_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("elsewhere");
    let answer = call_tool(
        cfgd_binary::cfgd_bin().expect("the binary under test"),
        "cfgd_paths",
        serde_json::json!({"state-dir": state, "output": "json"}),
    );
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let said = answer["result"].to_string();
    assert!(said.contains("elsewhere"), "{answer}");

    let clap_ids: Vec<String> = all_tools()
        .iter()
        .flat_map(|tool| {
            let flags = &tool.input_schema["properties"]["flags"]["properties"];
            flags
                .as_object()
                .into_iter()
                .flat_map(serde_json::Map::keys)
                .filter(|key| key.contains('_'))
                .map(|key| format!("{} {key}", tool.name))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(clap_ids.is_empty(), "{clap_ids:?}");
}

#[test]
fn sync_is_described_by_what_it_does() {
    let sync = all_tools()
        .into_iter()
        .find(|t| t.name == "cfgd_sync")
        .expect("sync is served");
    let said = sync.description.expect("sync is described");
    assert!(
        said.contains("Nothing on the machine changes until `cfgd apply` runs"),
        "sync fetches and changes nothing: {said}"
    );
}

/// `sync` brings the config in and `apply` puts it on the machine, over MCP as
/// on the command line.
#[test]
fn a_synced_file_is_deployed_by_apply_and_left_alone_by_sync() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("deployed.txt");
    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n";
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: declared.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target)
    );
    let hub = cfgd_core::test_helpers::BareGitRepo::builder()
        .commit(
            "seed",
            &[("cfgd.yaml", config), ("profiles/base.yaml", &profile)],
        )
        .build();
    let work = dir.path().join("work");
    git2::Repository::clone(&hub.url(), &work).unwrap();
    hub.publish_commit("add the file", &[("declared.txt", "from the remote\n")]);
    let call = |tool: &str, flags: serde_json::Value| {
        let mut cfgd = cfgd_binary::cfgd_bin().expect("the binary under test");
        cfgd.env(cfgd_core::CFGD_CONFIG_ENV, work.join("cfgd.yaml"))
            .env(cfgd_core::CFGD_STATE_DIR_ENV, dir.path().join("state"));
        let answer = call_tool(cfgd, tool, flags);
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        answer
    };

    let synced = call("cfgd_sync", serde_json::json!({}));
    assert!(work.join("declared.txt").exists(), "{synced}");
    assert!(!target.exists(), "{synced}");

    let applied = call("cfgd_apply", serde_json::json!({"yes": true}));
    let deployed = std::fs::read_to_string(&target)
        .unwrap_or_else(|e| panic!("the file is not deployed ({e}): {applied}"));
    assert_eq!(
        cfgd_core::normalize_line_endings(&deployed),
        "from the remote\n"
    );
}
