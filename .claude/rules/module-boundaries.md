---
paths: ["crates/**/*.rs"]
---
# cfgd Module Boundaries — `std::process::Command` allow-list

If you need to shell out, it must go through a controlled execution layer; shell-outs scattered across the codebase are not allowed.

`std::process::Command` is permitted **only** in:

| Module | Purpose |
|---|---|
| `cli/` | spawns `$EDITOR` for resource editing commands |
| `packages/` | `PackageManager` trait implementations |
| `secrets/` | `sops`, `op`, `bw`, `vault` external CLIs |
| `system/` | `SystemConfigurator` trait implementations |
| `reconciler/` | pre/post-reconcile script execution |
| `platform/` | OS detection (`sw_vers`, `freebsd-version`) |
| `gateway/` | `ssh-keygen`, `gpg` for enrollment signature verification |
| `output/` | `Printer::run_with_output` — the controlled execution layer for buffered progress display |
| `generate/` | tool inspection (`--version` checks), system settings scanning |
| `oci/` | Docker credential helpers (`docker-credential-*`) |
| `daemon/` | `sc.exe` for Windows Service lifecycle, built through `sc_cmd()` |
| `crates/cfgd-csi/` | `mount`/`umount` fallback for bind mount operations |
| `cfgd-core/src/util/git.rs::git_cmd_safe` / `try_git_cmd` | shared git-command factory with safe-env hardening for REMOTE-touching git operations (clone, fetch, ls-remote). Re-exported as `cfgd_core::git_cmd_safe` / `cfgd_core::try_git_cmd` |
| `cfgd-core/src/util/git.rs::git_cmd_local` | shared git-command factory for LOCAL-only git operations (`config` get/set, `tag -v`, `add`, `commit`, `rev-parse`, `log`); sets `GIT_TERMINAL_PROMPT=0` and skips `GIT_SSH_COMMAND`. Required for every local git invocation in `cli/` and `system/` — no module is permitted to construct `Command::new("git")` directly. Re-exported as `cfgd_core::git_cmd_local` |
| `cfgd-core/src/util/git.rs::cosign_cmd` | shared cosign-command factory for Sigstore signature / attestation work; consumed from `oci.rs`, `cli/module.rs`, and `upgrade.rs` — the controlled layer for every cosign shell-out in the workspace. Re-exported as `cfgd_core::cosign_cmd` |
| `cfgd-core/src/util/process.rs::spawn_child` / `spawn_tree` / `spawn_sharing_terminal` / `command_output_with_timeout` / `command_tree_output_with_timeout_outcome` | spawning and timeout-bounded execution; consumers pass a built `Command` (no direct construction in this layer). `spawn_tree` starts the child as a process tree a timeout kill ends as a whole, `spawn_sharing_terminal` keeps a child that may prompt in cfgd's terminal group on Unix. Re-exported under the same names from `cfgd_core` |
| `cfgd-core/src/util/process.rs::tool_cmd` / `systemctl_cmd` | the seam-honouring `Command` factories. A seam is read through `tool_override`, which reads only in a test build, so a release cfgd always spawns the tool by its default name. `tool_cmd(env_var, default)` is the generic one; `systemctl_cmd()` is the named `systemctl` case, because call sites in both binary-bearing crates spawn it and a test can only redirect them all through one spelling of `CFGD_SYSTEMCTL_BIN`. Every `systemctl` invocation in the workspace goes through it — `system/systemd_unit.rs`, `system/node/{kubelet,containerd}.rs`, `generate/scan`, `daemon/service/systemd.rs`, `util/env_session.rs` — and each pairs it with `command_output_with_timeout`. `reg_cmd()` is the same named case for `reg`, shared by `util/env_session.rs` and `system/windows_registry.rs` through `CFGD_REG_BIN`. `sc_cmd()` is the named case for `sc.exe`, which `daemon/service/windows.rs`, `system/windows_service` and `generate/scan` drive through `CFGD_SC_BIN`. `launchctl_job_cmd()` is the named case for a `launchctl` that loads, starts or unloads a job (`daemon/service/launchd.rs`, the LaunchDaemon unload in `system/environment`, the agent load and unload in `system/launch_agent.rs`), through `CFGD_LAUNCHCTL_BIN`; under test it refuses to build with no stand-in set, and `launchctl_available()` is its availability probe. Re-exported as `cfgd_core::tool_cmd` / `cfgd_core::systemctl_cmd` / `cfgd_core::reg_cmd` / `cfgd_core::sc_cmd` / `cfgd_core::launchctl_job_cmd` |
| `cfgd-core/src/providers/mod.rs` | **signature only** — `SystemContext::run_silent` names `&mut std::process::Command` and forwards to `output/`. A `SystemConfigurator` builds the `Command` in `system/` and hands it here; nothing is constructed or spawned in this file |
| `cfgd-core/src/util/env_session.rs` | controlled layer for **user-session live environment refresh** — `launchctl setenv` (macOS), `systemctl --user set-environment` (Linux), `setx` (Windows), plus their read-back getters. The single home for these shell-outs, consumed by `reconciler::apply_env_action` (user-scope `spec.env`) and `system/environment` (system configurator). Re-exported as `cfgd_core::launchctl_setenv` / `cfgd_core::windows_setx` / `cfgd_core::refresh_session_env` |

All other modules that need to invoke external commands must call through one of the above layers.

See Hard Rule #6 in `hard-rules.md`.
