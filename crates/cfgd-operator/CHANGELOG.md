# Changelog — cfgd-operator

## [Unreleased]

## [0.11.4] - 2027-01-01

### Bug Fixes

* 9018b0f28996 exit 3 as a config error for any path with no home, skill verbs and synced sources too ([@tj-smith47](https://github.com/tj-smith47))
* 5f5882662308 compare ssh hosts up to the first /; keep the tag after an IPv6 address with a zone ([@tj-smith47](https://github.com/tj-smith47))
* 0ec9f443859c Module system and MachineConfig and policy settings keep the values below each key ([@tj-smith47](https://github.com/tj-smith47))
* 687e7362e263 an upgrade loses no write, starts on a full disk and keeps renewing the leader lease ([@tj-smith47](https://github.com/tj-smith47))
* 48222e27bc20 erase old URL credentials from the gateway database file; secure_delete stays on ([@tj-smith47](https://github.com/tj-smith47))
* fb970a137bb8 hide URL credentials in the drift and compliance reports older agents send ([@tj-smith47](https://github.com/tj-smith47))
* f9053ea49e47 keep drift settings apart by name; clean stored reports, alerts and pushed configs ([@tj-smith47](https://github.com/tj-smith47))

## [0.11.3] - 2026-12-20

### Bug Fixes

* cdb3b9a6dc11 update the cargo group, with rustls 0.23.49 and an explicit ring provider ([@tj-smith47](https://github.com/tj-smith47))

## [0.11.2] - 2026-12-12

### Bug Fixes

* 7ace2a3347c5 update rusqlite to 0.43.0 and r2d2_sqlite to 0.38 ([@tj-smith47](https://github.com/tj-smith47))

## [0.11.1] - 2026-12-08

### Bug Fixes

* cf293f59bd7b clear 18 cargo audit advisories, move to kube 5.2 and raise the minimum Rust to 1.95 ([@tj-smith47](https://github.com/tj-smith47))

## [0.11.0] - 2026-10-15

### Bug Fixes

* ff69591a15eb a homeless run leaves the state store and migration answer as found, script ~ slots too ([@tj-smith47](https://github.com/tj-smith47))
* 4a7a71544e76 a homeless run refuses its ~ work before the state store opens, and doctor creates none ([@tj-smith47](https://github.com/tj-smith47))
* c2590bce1635 Modules on one tag share its last read; a cooling signature check rewrites no status ([@tj-smith47](https://github.com/tj-smith47))
* 43f8c64f88e1 a signature check cools per key or identity; a stale failure count restarts at 5s ([@tj-smith47](https://github.com/tj-smith47))
* 5c57c4b9b992 give up a leader lease release the API server does not answer within 3s ([@tj-smith47](https://github.com/tj-smith47))
* 047825f92c77 publish the registry retry constants the RegistryBackoff docs link to ([@tj-smith47](https://github.com/tj-smith47))
* 653ca70e177c retry a failed registry visit after 5s doubling to 60s, re-read tag facts each 60s ([@tj-smith47](https://github.com/tj-smith47))
* 05f2adc37fbc route device gateway traffic to the lease holder and keep the standby webhook-ready ([@tj-smith47](https://github.com/tj-smith47))
* 421d6a346605 say which free leases the lease acquire forces ([@tj-smith47](https://github.com/tj-smith47))
* 8078dcc583b6 stop serving at the renew deadline and release the lease on shutdown ([@tj-smith47](https://github.com/tj-smith47))
* 8970b290e2d1 stop the gateway before clearing its label when the lease is lost or a signal arrives ([@tj-smith47](https://github.com/tj-smith47))
* 956ed4f55e8c mark OperatorError non-exhaustive so a new variant stays additive #minor ([@tj-smith47](https://github.com/tj-smith47))

## [0.10.0] - 2026-10-06

### Features

* b9c7b6cece3e report each failing compliance check to the gateway ([@tj-smith47](https://github.com/tj-smith47))
* c346061a2f50 ComplianceStatus::ordinal indexes its ALL list ([@tj-smith47](https://github.com/tj-smith47))
* 0346357ce37b read the driver name from CSI_DRIVER_NAME, defaulting to csi.cfgd.io ([@tj-smith47](https://github.com/tj-smith47))
* c5437c9a71bc reconcile only the objects WATCH_LABEL_SELECTOR names ([@tj-smith47](https://github.com/tj-smith47))

---
### Bug Fixes

* cf01448655a5 the operator takes a registry login through extraVolumes and the e2e PR install sets one ([@tj-smith47](https://github.com/tj-smith47))
* 352c73653760 a check-in lists at most 200 failing checks, but its counts still cover every one ([@tj-smith47](https://github.com/tj-smith47))
* 032606472df2 the daemon and cfgd checkin build one check-in the same way ([@tj-smith47](https://github.com/tj-smith47))
* 3e59b5bbdce6 the alias pass, installed units and the gateway database path expand a leading ~ ([@tj-smith47](https://github.com/tj-smith47))
* c30a8600c3e0 every CFGD_* environment name Cli binds is one constant the whole workspace reads ([@tj-smith47](https://github.com/tj-smith47))
* 9c8b3ccca42c read every CFGD_* env var name from one constant ([@tj-smith47](https://github.com/tj-smith47))
* ab9385126612 update-check, gateway CORS and CSI allow-list env names join the one CFGD_* name module ([@tj-smith47](https://github.com/tj-smith47))
* dc272fb8a8cc document CSI_DRIVER_NAME and read it only when a pod carries modules ([@tj-smith47](https://github.com/tj-smith47))
* 48699cd69365 bump brontes to 0.7.3 and opentelemetry to 0.33 with tracing-opentelemetry 0.34 ([@tj-smith47](https://github.com/tj-smith47))
* d84bf9a0a2e7 a check-in with an unreadable compliance report is still accepted ([@tj-smith47](https://github.com/tj-smith47))
* 9930c0bfec6c a check-in without a compliance report keeps the report the device last sent ([@tj-smith47](https://github.com/tj-smith47))
* 0c477c0feb82 the fleet dashboard truncates a long compliance line and shows it in full on hover ([@tj-smith47](https://github.com/tj-smith47))
* 9d9101563057 a blank WATCH_LABEL_SELECTOR means unset, and every cfgd.io watch uses it ([@tj-smith47](https://github.com/tj-smith47))
* 9c62c5e16ecc a deleted ConfigPolicy resets every machine its verdict reached, read live ([@tj-smith47](https://github.com/tj-smith47))
* 477908ba28e4 a deleted MachineConfig takes its DriftAlerts and an unjudged machine reads Unknown ([@tj-smith47](https://github.com/tj-smith47))
* fffb84b472f0 a policy, module, machine or namespace change re-runs the reconciles that read it ([@tj-smith47](https://github.com/tj-smith47))
* a63c195cfab7 a standby whose admission webhook is serving reports ready ([@tj-smith47](https://github.com/tj-smith47))
* 888fc85fcb97 a watch re-runs only the reconciles its change moves; a deleting policy binds nothing ([@tj-smith47](https://github.com/tj-smith47))
* 96b525f96af6 keep a device value's comma inside its own drift clause ([@tj-smith47](https://github.com/tj-smith47))
* 6e919cda781f policies sharing a machine write one Compliant verdict and every watch is gated ([@tj-smith47](https://github.com/tj-smith47))
* 321bbde736c0 the chart and OLM bundle pass POD_NAME with leader election off ([@tj-smith47](https://github.com/tj-smith47))
* 3eecced0b782 with the device gateway enabled, readiness waits for its listener to bind ([@tj-smith47](https://github.com/tj-smith47))
* c90ced00760c register counters without a _total suffix so samples render it once ([@tj-smith47](https://github.com/tj-smith47))
* 77745f2b616a a `~` directory override with no home fails naming the unset home and creates nothing ([@tj-smith47](https://github.com/tj-smith47))
* c2faae78c0ae opening the state store or the gateway database waits while another process creates it ([@tj-smith47](https://github.com/tj-smith47))
* b8403504c459 rows stamped in the same second list in one order, in the state store and the gateway ([@tj-smith47](https://github.com/tj-smith47))

## [0.9.0] - 2026-09-16

### Features

* adb6be582758 add the BackupPolicy kind — a namespaced, selector-matched fleet backup schedule that overrides a named unit's cadence and never defines the unit itself ([@tj-smith47](https://github.com/tj-smith47))
* ef83f0e8d0f8 carry every local module field on the Module CRD — per-file strategy, patch, encryption and permissions, package minVersion and prefer, module platforms, aliases, system and the full hook set — and fold the rendered schema into a structural one ([@tj-smith47](https://github.com/tj-smith47))
* d89de00d4753 widen the Module CRD to the local kind — a package entry carries its per-manager `aliases`, its `deny` list and its own platform gates, every platform tag is validated by the rule the local parser refuses one by, and `spec.files` refuses an empty or duplicated server-side-apply key before the API server rejects the whole resource naming neither entry ([@tj-smith47](https://github.com/tj-smith47))
* e840ed29cca4 carry a device's package versions and backup schedule owners onto its MachineConfig status at check-in, and answer with the BackupPolicy schedules the cluster owns so a fleet cadence reaches the machine ([@tj-smith47](https://github.com/tj-smith47))
* 5b99bd406701 reconcile BackupPolicy — project a fleet schedule onto every selected machine and report, rather than silently override, a unit the machine pins locally ([@tj-smith47](https://github.com/tj-smith47))
* f6f90df295eb honour a module's own platforms list when injecting it into a pod, skipping the whole module before its CSI volume and naming it on the pod's skipped-modules annotation ([@tj-smith47](https://github.com/tj-smith47))

---
### Bug Fixes

* cf041959f2e6 say the cluster projected a unit's cadence on every surface that names it, keep each listing helper under its own rustdoc, floor every source walk per file, and resolve only the two crates the sweep bumped ([@tj-smith47](https://github.com/tj-smith47))
* 6f63e9b9ca0d refuse a package name a Windows shim would read as a second command ([@tj-smith47](https://github.com/tj-smith47))
* 2f66239ab88d honour the wait a rate-limited gateway advised, and measure the fallback ladder against the quota that refused the request ([@tj-smith47](https://github.com/tj-smith47))
* 88780e29d7e2 refuse a socket path whose ancestors another account can swap, roster the dispatcher installer wrapper so its callers are demanded the group, and name the chmod walk roots ([@tj-smith47](https://github.com/tj-smith47))
* 5f9797430198 start every child process through the one retry ladder, however the caller asks for it ([@tj-smith47](https://github.com/tj-smith47))
* 7ed3ea6ce96f declare every rendered map's merge type so a module push and a policy selector are applied whole like the device-reported status maps, and settle the user-authored settings maps as granular by declaration ([@tj-smith47](https://github.com/tj-smith47))
* 6086bc80185b declare the device-reported MachineConfig status maps atomic so a check-in applied by the gateway replaces each map whole and retires a key an earlier operator or a manual patch left behind ([@tj-smith47](https://github.com/tj-smith47))
* ab6d25e549b1 name both claimants when two module file entries share a target, and word each refusal with the one subject its parser uses ([@tj-smith47](https://github.com/tj-smith47))
* 83aae4f105c0 refuse a blank postApply command on a Module, and make the pod webhook read blank as absent ([@tj-smith47](https://github.com/tj-smith47))
* 4c20ba8c166a require spec.units on a BackupPolicy in the schema itself, so the API server refuses a policy that schedules nothing before any webhook sees it ([@tj-smith47](https://github.com/tj-smith47))
* 97818ebfa541 validate a BackupPolicy unit's schedule and name by the grammar the machine parses, hoisted into cfgd-schema beside the local parser, and make the CRD completeness guard read every roster a kind must join ([@tj-smith47](https://github.com/tj-smith47))
* 45c5c5d28289 withhold a device's package versions from the cluster when any manager holding a declared package could not be listed, so a broken manager never retires the versions the cluster already holds, and pin the check-in that records and re-arms the fleet backup cadence ([@tj-smith47](https://github.com/tj-smith47))
* 7a53c9530c8c apply each device-reported status map under its own field manager so a check-in that observed one never retires the other, answer with no projection rather than an empty one when the cluster could not be read, and pin the timer re-arm and the credential-less check-in ([@tj-smith47](https://github.com/tj-smith47))
* 55460404c7df let a check-in retire what the device stopped reporting by applying its status maps server-side, keep a lost gateway from wiping the cluster cadences, re-arm the daemon's backup timers when the projection changes, judge a version pin against every copy a machine holds, and send the daemon's periodic check-in as the device it is ([@tj-smith47](https://github.com/tj-smith47))
* f93e63f943b0 chmod the per-key gpg homedir through the no-follow descriptor, and walk the whole crate for a site that never says why it may follow a link ([@tj-smith47](https://github.com/tj-smith47))
* 8c18e1a561bc inject a module into a pod on any Linux-family platform tag ([@tj-smith47](https://github.com/tj-smith47))
* 44f0633a91ee name a label selector by the matchLabels and matchExpressions the CRD spells, judge a rendered cap as the number it states, and list BackupPolicy among the kinds the operator ships ([@tj-smith47](https://github.com/tj-smith47))
* 550f8a49964d read a machine's schedule-owner pin through the one parser and never apply on an unreadable word, count the Applied condition by distinct units and machines, refuse a BackupPolicy that schedules nothing, and drop the accessor nothing calls ([@tj-smith47](https://github.com/tj-smith47))
* 5c59d4f54c29 register the BackupPolicy validating webhook in the OLM bundle and prove every kind's admission path is both declared and served ([@tj-smith47](https://github.com/tj-smith47))
* ec433d91ef21 report a pod injection by the complement of what it skipped, and build an init container only for a module the pod actually mounts ([@tj-smith47](https://github.com/tj-smith47))

---
### Performance

* 514efc352971 answer a device check-in from the BackupPolicy watch cache the controllers already keep, instead of listing the namespace once per check-in ([@tj-smith47](https://github.com/tj-smith47))

## [0.8.0] - 2026-09-07

### Features

* 85d1fca9b11a gate an env var or alias to named platforms with the same platforms: list a module and a package take, and concatenate the PATH declarations that survive on a host instead of keeping only the last ([@tj-smith47](https://github.com/tj-smith47))
* 4b8857cdc476 verify a Module artifact with cosign before reporting it verified, add operator.extraEnv and agent.extraEnv to the chart, and stop re-reading a registry that answered nothing on every reconcile ([@tj-smith47](https://github.com/tj-smith47))

---
### Bug Fixes

* 6c9a58101035 scan test code for session-narrative comments, mint declared_modules_dir, and widen the themed-arrow walk ([@tj-smith47](https://github.com/tj-smith47))
* af9dd3475ddf hold module push, pull, build and image pack under their own title section, report a Module signature as one word in a SIGNATURE column, open kubectl cfgd status with its context and namespace and measure the pods carrying modules, fill a Module PLATFORMS column from the artifact it names, and prove the exec bit survives push and CSI unpack ([@tj-smith47](https://github.com/tj-smith47))
* 9cf2f0f1a79d mint every system drift identity through the one composer and floor the fleet-field pin's reader walk ([@tj-smith47](https://github.com/tj-smith47))
* f222241b9aab price a --phase plan footer over the phases it lists, report kubectl's own failure instead of a broken pipe when it exits before reading its manifest, and settle backup and restore rows through one classifier ([@tj-smith47](https://github.com/tj-smith47))
* 1becbd6fa298 qualify a fleet drift row's field with its configurator so two configurators sharing a key stop colliding into one DriftAlert row ([@tj-smith47](https://github.com/tj-smith47))
* 410cf6bfe936 say nothing to apply with the pending count instead of up to date while a decision is withheld, annotate a decision item a higher layer outranks, close every result line in one sentence shape, count pending decisions in the section title, spell the decide hint once with backticked commands, retire a successful clone silently, name the Sources section and source owner one way, humanize Last Sync, add Last Sync and Signed columns to source list, and record a Module artifact attestation types beside its platforms ([@tj-smith47](https://github.com/tj-smith47))
* e465f6bb0e0e state each surface's real drift coverage so the gateway, doctor and compliance reports stop implying checks they never ran ([@tj-smith47](https://github.com/tj-smith47))
* 222939af17f7 walk the whole fleet drift surface in its pin and state the dashboard cards' system-only coverage ([@tj-smith47](https://github.com/tj-smith47))
* ffb8749be2aa resolve every intra-doc link the published crates render, so a rustdoc page no longer drops a pointer to a private helper or swallows a placeholder as an HTML tag ([@tj-smith47](https://github.com/tj-smith47))
* 7a349cb1d2fb resolve rustdoc link and cfg-visibility findings from the --all-features doc gate ([@tj-smith47](https://github.com/tj-smith47))
* f2723523fac1 reshape a device-supplied id into the Kubernetes name and labels a DriftAlert becomes ([@tj-smith47](https://github.com/tj-smith47))
* 1c6a2c73b07c rule out request-side serialization before the DriftAlert retry loop so an in-loop SerdeError is provably a response ([@tj-smith47](https://github.com/tj-smith47))
* 4a1f12acd614 treat a DriftAlert create whose 2xx body cannot be parsed as the success it is, instead of retrying into a 409 ([@tj-smith47](https://github.com/tj-smith47))
* 59fad17f13f4 a deleted ConfigPolicy stops exporting its devices_compliant series and clears its verdict from machines relabelled out of its selector, resetting each from a live read ([@tj-smith47](https://github.com/tj-smith47))
* 09f47ee217c9 apply the leader lease under the operator's own field manager ([@tj-smith47](https://github.com/tj-smith47))
* 7dcea16a4ebb count a no-op MachineConfig reconcile as a success so the liveness metric keeps advancing on a steady machine ([@tj-smith47](https://github.com/tj-smith47))
* 214d35703951 count deletion passes on the reconciliation liveness metrics so a deletion-heavy period does not read as a dead controller ([@tj-smith47](https://github.com/tj-smith47))
* 87e4f48ca05e drop the unreachable unsigned-policy gate from Module availability, and prove the withheld verdict under a verifier that would have accepted the artifact ([@tj-smith47](https://github.com/tj-smith47))
* 0837fe28b90e finalize ClusterConfigPolicy so devices_compliant never leaks a series ([@tj-smith47](https://github.com/tj-smith47))
* 32210c2b1d9a leave the Module PLATFORMS column empty instead of printing [] when no platform is known, and stamp status.observedGeneration so a verdict names the spec it describes ([@tj-smith47](https://github.com/tj-smith47))
* 46e89a6c604c pin the observed lease version on a forced takeover and treat a create conflict as not-acquired ([@tj-smith47](https://github.com/tj-smith47))
* f3db20529c36 replace the gateway reader-vs-writer timing test with a deterministic held-transaction observable so CI cannot flake on a loaded runner ([@tj-smith47](https://github.com/tj-smith47))
* aad37f3c26b2 report the exact ClusterConfigPolicy violator count instead of the capped one, so a fleet-wide violation is not understated ([@tj-smith47](https://github.com/tj-smith47))
* c1d876dabaa8 reset the Compliant verdict on a deleted ConfigPolicy's machines instead of leaving a judgement no policy makes ([@tj-smith47](https://github.com/tj-smith47))
* a35ebc3a43f2 stop a DriftAlert status patch from deleting the machine Reconciled, ModulesResolved and Compliant conditions ([@tj-smith47](https://github.com/tj-smith47))
* d05da1488b40 stop the MachineConfig controller republishing a Compliant verdict it did not reach, which had it and the policy controller rewriting each other at watch speed ([@tj-smith47](https://github.com/tj-smith47))
* fdb725647e37 fold every tracing event before it reaches a terminal ([@tj-smith47](https://github.com/tj-smith47))
* 56752544339b remove a stale hash-refresh walk's backward blind spot, extend the "we"/self-citation sweep repo-wide with an audit.sh gate, and pin every module-cache hand-join and themed-arrow-into-json seam ([@tj-smith47](https://github.com/tj-smith47))
* adee01e580c0 read an env default and await a shutdown request through one shared helper each, and widen the duplicate-function audit to generic and pub(crate) definitions ([@tj-smith47](https://github.com/tj-smith47))
* c441c6a95b62 add and remove a finalizer through one shared pair, so three controllers stop carrying their own copy of the same patch ([@tj-smith47](https://github.com/tj-smith47))

---
### Performance

* d03bb1ad40ac serve every cross-resource read from a reflector store, and write status only when it changes ([@tj-smith47](https://github.com/tj-smith47))
* d208be38e393 write MachineConfig status only when the reconcile observed a change, watch namespaces by metadata alone, and thread the compliance verdict instead of recomputing it ([@tj-smith47](https://github.com/tj-smith47))

## [0.7.0] - 2026-08-16

### Features

* f88d99604c8a phase-first apply tree with kind:name owner groups, concurrent per-manager installs, and live rows that settle in place (#105) ([@tj-smith47](https://github.com/tj-smith47))

## [0.5.1] - 2026-07-20

### Bug Fixes

* 00e9d4409128 force rustls ring backend so the FreeBSD release binary builds ([@tj-smith47](https://github.com/tj-smith47))

---
### Others

* f1c282a0d707 revert stranded v0.6.0 stamp for clean re-cut ([@tj-smith47](https://github.com/tj-smith47))

## [0.5.0] - 2026-06-17

### Features

* cd48345c10e4 clap argv root — --version/--help answer instantly, reject unknown args ([@tj-smith47](https://github.com/tj-smith47))
* 54d227ec9272 observable desired-config pushes — generation + lastPushedAt ([@tj-smith47](https://github.com/tj-smith47))
* 1ea5c9deb8d7 CRD validation via shared cfgd-crd fns (CLI+webhook converged) ([@tj-smith47](https://github.com/tj-smith47))

---
### Bug Fixes

* 82cdbafea745 emit SLSA v1 predicate body for cosign attest, not a full statement ([@tj-smith47](https://github.com/tj-smith47))
* 5897a0d70043 config-push size limit returns the actionable 400, not a generic 413 ([@tj-smith47](https://github.com/tj-smith47))
* 33e596af8a82 gateway fresh-bootstrap migration logs dup column at DEBUG, not WARN ([@tj-smith47](https://github.com/tj-smith47))
* 6387aabc2808 standalone device-gateway mode (DEVICE_GATEWAY_STANDALONE), no cluster required ([@tj-smith47](https://github.com/tj-smith47))

---
### Others

* 213f0db8b468 per-crate changelogs via anodizer tag; retire git-cliff ([@tj-smith47](https://github.com/tj-smith47))
* ac2efacbcbc3 extract cfgd-crd crate (types + validate) from operator ([@tj-smith47](https://github.com/tj-smith47))
* d7d3bf6bc720 gen_crds render_all + file-writing, sourced from cfgd-crd ([@tj-smith47](https://github.com/tj-smith47))

[Unreleased]: https://github.com/tj-smith47/cfgd/compare/operator-v0.11.4...HEAD
[0.11.4]: https://github.com/tj-smith47/cfgd/compare/operator-v0.11.3...operator-v0.11.4
[0.11.3]: https://github.com/tj-smith47/cfgd/compare/operator-v0.11.2...operator-v0.11.3
[0.11.2]: https://github.com/tj-smith47/cfgd/compare/operator-v0.11.1...operator-v0.11.2
[0.11.1]: https://github.com/tj-smith47/cfgd/compare/operator-v0.11.0...operator-v0.11.1
[0.11.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.10.0...operator-v0.11.0
[0.10.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.9.0...operator-v0.10.0
[0.9.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.8.0...operator-v0.9.0
[0.8.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.7.0...operator-v0.8.0
[0.7.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.5.1...operator-v0.7.0
[0.5.1]: https://github.com/tj-smith47/cfgd/compare/operator-v0.5.0...operator-v0.5.1
[0.5.0]: https://github.com/tj-smith47/cfgd/compare/operator-v0.4.0...operator-v0.5.0
