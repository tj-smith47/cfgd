---
paths: ["crates/cfgd/src/cli/**/*.rs"]
---

# cfgd Structured-Output Coverage (`cmd_*` → `has_data_payload`?)

Every `cmd_*` function in `crates/cfgd/src/cli/` must appear in this
table. The audit greps for `cmd_*` declarations and fails if any are
missing from the table. The third column is a RATIONALE (why the payload
exists, who reads it). It lists no keys: a key list here is a
second copy of the `with_data` shape, and it drifted (`debug` listed three
keys while carrying six). The keys live in the builder and its golden.

| Command                      | has_data_payload? | Why / Why not                                      |
|------------------------------|-------------------|----------------------------------------------------|
| alias_list                   | yes               | alias inventory                                    |
| alias_show                   | yes               | dispatched into `config_get_as`, the body behind `cmd_config_get`; the payload is that key/value |
| apply                        | yes               | apply-result records consumed by CI                |
| backup_gc                    | yes               | what a destination change orphaned, and what collecting it did |
| backup_list                  | yes               | backup inventory / snapshot list queried by scripts |
| backup_restore               | yes               | restore result records                             |
| backup_rollback              | yes               | rollback result records, and the copies a rollback could put back |
| backup_run                   | yes               | backup-run result records                          |
| checkin                      | yes               | machine identity exposed to gateway                |
| clusterconfigpolicy_validate | yes               | validation result consumed by scripts/CI           |
| compliance_diff              | yes               | drift reporting                                    |
| compliance_export            | yes               | compliance data exported to scripts                |
| compliance_history           | yes               | drift history queried by scripts                   |
| compliance_snapshot          | yes               | snapshot consumed by scripts                       |
| config_edit                  | yes               | post-edit validation verdict (path + valid flag), the shape `source_edit` already puts on the wire |
| config_get                   | yes               | key/value queried by scripts                       |
| config_migrate               | yes               | what the document is behind by, and whether this run wrote it |
| configpolicy_validate        | yes               | validation result consumed by scripts/CI           |
| config_set                   | yes               | mutation records                                   |
| config_show                  | yes               | inspector consumed by scripts; `--resolved` adds the run's selectedProfile and profileReason |
| config_unset                 | yes               | mutation records                                   |
| daemon                       | no                | dispatcher only                                    |
| daemon_install               | yes               | the installed service's platform, name, unit path, whether it runs the new definition, whether the previous one still runs, and whether the manager refused the start |
| daemon_service               | no                | internal service registration; no scripting consumer |
| daemon_status                | yes               | daemon health queried by scripts                   |
| daemon_uninstall             | yes               | the service a teardown removed, whether it was there to remove, and whether the teardown stopped it |
| debug                        | yes               | ephemeral-container facts consumed by debug tooling |
| decide                       | yes               | pending-decision listing + resolution records      |
| deploy                       | yes               | image-volume pin rewrites consumed by CI           |
| diff                         | yes               | drift reporting                                    |
| diff_module                  | yes               | per-module drift reporting                         |
| doctor                       | yes               | the health verdict and every check's row, read by CI; under `--fix` the rows state the machine the repair left |
| enroll                       | yes               | machine identity exposed to gateway                |
| exec                         | yes               | the target a wrapper script ran a command against  |
| explain                      | yes               | the schema an editor plugin or doc generator reads, so neither has to scrape the rendered tree |
| generate                     | yes               | generated module metadata                          |
| generate_scan_only           | yes               | scan results consumed by scripts                   |
| host_bind                    | yes               | the entry this machine is now bound to, and the one it was bound to before |
| host_delete                  | yes               | mutation records, through the same body as `config_unset` |
| host_list                    | yes               | hostProfiles inventory, with which entry this machine is bound to and since when |
| host_set                     | yes               | mutation records, through the same body as `config_set` |
| host_show                    | yes               | the entry this machine runs; under `--resolved`, the selected profile, its reason and the machine facts |
| host_unbind                  | yes               | the entry this machine was bound to before the unbind |
| image_pack                   | yes               | packed-image artifact + digest records             |
| init                         | yes               | the directory the scaffold wrote and the hostProfiles entry this machine runs, read by whatever chains the next command |
| inject                       | yes               | patch result records consumed by CI                |
| log                          | yes               | apply history queried by scripts; the human surface is a table over the same entries |
| log_show_output              | yes               | one apply's captured script output, read by CI when the history rows are not enough |
| machineconfig_validate       | yes               | validation result consumed by scripts/CI           |
| module_add_from_registry     | yes               | add-result records                                 |
| module_add_remote            | yes               | add-result records                                 |
| module_build                 | yes               | build artifact records                             |
| module_create                | yes               | new module metadata                                |
| module_delete                | yes               | deletion records                                   |
| module_edit                  | yes               | post-edit validation verdict (path + valid flag) |
| module_export                | yes               | export artifact metadata, and what the export left out with a reason per entry |
| module_keys_generate         | yes               | key pair paths                                     |
| module_keys_list             | yes               | key inventory                                      |
| module_keys_rotate           | yes               | rotation records                                   |
| module_list                  | yes               | module inventory                                   |
| module_pull                  | yes               | pull result records                                |
| module_push                  | yes               | push artifact records                              |
| module_registry_add          | yes               | registry configuration records                     |
| module_registry_list         | yes               | registry inventory                                 |
| module_registry_remove       | yes               | removal records                                    |
| module_registry_rename       | yes               | rename records                                     |
| module_search                | yes               | search results consumed by scripts                 |
| module_show                  | yes               | introspection                                      |
| module_update_local          | yes               | update records                                     |
| module_upgrade               | yes               | upgrade result records                             |
| module_validate              | yes               | validation result consumed by scripts/CI           |
| paths                        | yes               | resolved directory roots consumed by scripts       |
| plan                         | yes               | plan output consumed by CI                         |
| profile_create               | yes               | new profile metadata                               |
| profile_delete               | yes               | deletion records                                   |
| profile_edit                 | yes               | post-edit validation verdict (path + valid flag) |
| profile_list                 | yes               | profile inventory                                  |
| profile_migrate              | yes               | migration records consumed by scripts              |
| profile_show                 | yes               | introspection                                      |
| profile_switch               | yes               | switch records                                     |
| profile_update               | yes               | update records                                     |
| profile_validate             | yes               | validation result consumed by scripts/CI           |
| pull                         | yes               | pull result records                                |
| rollback                     | yes               | rollback result records                            |
| secret_decrypt               | yes               | plaintext, delivered in the payload under a structured format so it does not also reach raw stdout |
| secret_edit                  | yes               | post-edit validation verdict (path + valid flag) |
| secret_encrypt               | yes               | encryption result records                          |
| secret_init                  | yes               | backend configuration records                      |
| skill_install                | yes               | install-result records (paths written per provider) |
| skill_list                   | yes               | installed-skill inventory                          |
| skill_remove                 | yes               | removal records                                    |
| skill_update                 | yes               | update-result records                              |
| source_add                   | yes               | add-result records                                 |
| source_create                | yes               | new source metadata                                |
| source_edit                  | yes               | post-edit validation verdict (path + valid flag)   |
| source_list                  | yes               | source inventory queried by scripts; instants stay ISO 8601 where the human table ages them |
| source_override              | yes               | override records                                   |
| source_priority              | yes               | priority change records                            |
| source_remove                | yes               | removal records                                    |
| source_replace               | yes               | replacement records                                |
| source_show                  | yes               | introspection                                      |
| source_update                | yes               | update result records                              |
| source_validate              | yes               | validation result consumed by scripts/CI           |
| status                       | yes               | drift + last-apply queried by scripts; the kubectl plugin's `cmd_status` shares the name and carries the fleet view a script pages |
| status_module                | yes               | per-module status queried by scripts               |
| sync                         | yes               | sync result records                                |
| upgrade                      | yes               | upgrade result records                             |
| verify                       | yes               | per-resource pass/fail + standing rows queried by scripts |
| version                      | yes               | version info queried by scripts                    |
| workflow_generate            | yes               | generated workflow metadata                        |

Error-path `Doc`s also carry `with_data` with a `{"error": "...", "name": "...", ...}` payload so structured consumers see a consistent shape on failure. `name` is present only when the failure has a subject; `error` is always a real kind (a `CfgdError` variant's name, or `internal` for a genuinely untyped failure) — never the empty string or the literal placeholder `"error"`. See `docs/cli-reference.md`'s "Error output" section.
