---
paths:
  - ".github/**"
---

# cfgd GitHub Actions conventions — `.github/**`

The universal step-shape rule (every step leads with `name:`, blank line
between steps, naming style) lives in the user-level
`~/.claude/rules/github-actions.md` and is enforced by the
`post-edit-workflow.sh` hook. This file covers only cfgd-specific
single-source-of-truth wiring.

## SSOT map (keep intact)

| Pin | Single source | Consumers |
|---|---|---|
| anodizer version | repo variable `ANODIZER_VERSION` (`gh variable set`) | release, ci, nightly, determinism-shards (all via `env: ${{ vars.ANODIZER_VERSION }}`) |
| release publisher skip (operator override, empty default) | repo variable `RELEASE_SKIP_PUBLISHERS` | release.yml publish-trio → publish-crate.yml `skip:` input (appended to the mandatory `cargo` skip) — set to skip publishers a prior partial run already submitted; clear it once the release completes |
| protoc version | `.github/actions/setup-protoc` input default | setup-rust composite, release/nightly/determinism-shards (call bare, no `version:`) |
| crossplane version + sha256 | `.github/actions/setup-crossplane` input defaults | release (function/push jobs), e2e-setup; `tests/e2e/setup-cluster.sh` fallback mirrors it for local runs |
| cosign version | `COSIGN_VERSION` env in e2e.yml | both cosign-installer steps |
| shellcheck version + sha256 | `.github/actions/setup-shellcheck` input defaults | ci.yml `audit` job (ahead of `task shellcheck`) and `snapshot` job (ahead of `task installer:shellcheck`); both tasks read the version default and refuse any other local version (the runner image's own shellcheck is older and reports different findings) |
| shfmt version + sha256 | `.github/actions/setup-shfmt` input defaults | ci.yml `audit` job, ahead of `task e2e:tags:check`, whose operator item-read scan reads the syntax tree `shfmt --to-json` prints; `_shfmt:pin` reads the version default and refuses any other local version |
| yq version + sha256 | `YQ_VERSION` / `YQ_SHA256` env on the ci.yml `audit` job's `Install yq` step | `task e2e:tags:check` in that job; `test-pr-install.sh` refuses any yq but mikefarah v4. The runner image ships a mikefarah v4 of its own that moves on the image's schedule; the pin makes the check's yq change only with this line |
| MSRV | `rust-version` in root Cargo.toml | ci.yml msrv job reads it with sed |
| FreeBSD guest packages, `safe.directory` trust, synced `.git` | ci.yml `test-freebsd` vmactions `prepare:` | Taskfile `test:freebsd` (`npm` is CI-only: only `test:freebsd:npm-prefix` reads it); compared by `the_local_freebsd_leg_prepares_the_guest_ci_prepares` |

## Job wiring invariants

- Every job that is not a `uses:` call declares `timeout-minutes`, at most 120, set to
  about three times the job's measured duration (CI tests 60, release publish legs 20 to
  60, determinism shards 90, nightly 60). GitHub's own limit is six hours, and a step that
  pins every core until then reads to GitHub as mining: the 2026-10-16 nightly ran
  `upx --brute` to its 60-minute kill and Actions was disabled for the whole account
  afterwards. For the same reason no upx block in `.anodizer.yaml` sets `brute: true`.
  The audit gate "Runaway steps" in `.claude/scripts/audit.sh` holds both.
- crates.io publishing for ALL crates runs once, in the dispatched
  `publish-oidc.yml` (`--publishers cargo`, topo-ordered — see the OIDC bullet
  below); the schema/crd/core libraries have no other publish target, so they have no
  `publish-crate.yml` leg at all. The binary trio's `publish-crate.yml` calls
  are a matrix (`--skip cargo`, rollback left false) covering only their
  binary distribution — and they run FIRST, ahead of `dispatch-oidc`:
  `publish-trio`'s `github-release` publisher creates the release + binary
  assets that cargo's verify-release gate requires for a binary crate (its
  binstall `pkg_url` must resolve with no 404), and crates.io is append-only
  while the release + tags are deletable, so the irreversible cargo leg goes
  LAST. `publish-trio` needs only `[tag, determinism-check]`; `dispatch-oidc`
  needs `[tag, determinism-check, publish-trio]` and gates on `publish-trio`
  not-failed (a SKIPPED trio — library-only release — still publishes the
  libraries, which have no gate). `dispatch-oidc` rolls the tags + the trio's
  GitHub releases back on cargo failure; trio failures go to the `rollback-trio`
  job. The two rollbacks are mutually exclusive: a trio failure skips
  `dispatch-oidc`, and `dispatch-oidc`'s in-job rollback runs only after every
  trio leg has settled, so neither races the other. helm/crossplane/olm gate on
  BOTH `publish-trio` and `dispatch-oidc` success (cargo is no longer transitive
  via trio). crates.io dep ordering (`cfgd-schema → cfgd-crd → cfgd-core →
  trio`) is required, and anodizer's workspace topo-sort enforces it; the
  job graph plays no part.
- Determinism lanes come from the tag job's `det_matrix` output: trio
  crates shard across all three OSes, library crates linux-only (via
  determinism-shards' `os-labels` input). Publish legs restore their
  crate's `dist-<crate>-*` artifact — there is no inline preserve-dist.
- Trio rollback is the dedicated `rollback-trio` job; no leg carries its own
  rollback step (fail-fast off means legs run concurrently).
- `permissions:` read-only at workflow level; publish jobs elevate to the
  full write set, image-push jobs to `packages: write` only. The preflight
  job also carries `id-token: write` — not to publish, but because the
  runtime only injects `ACTIONS_ID_TOKEN_REQUEST_URL/TOKEN` into jobs that
  can mint OIDC tokens, and anodizer's secret preflight validates those on
  behalf of the MCP-registry publisher.
- Every job that runs anodizer against the tree checks out with
  `fetch-depth: 0`, the preflight job included. anodizer plans the versions
  the run cuts from the tags on HEAD's history and probes each registry for
  those versions; at depth 1 there are no tags, it plans from "(none)" and
  probes the first crate at its Cargo.toml version, which crates.io already
  holds with older content. Run 37383248541 failed its preflight that way
  (`cfgd-schema-0.5.0 diverged`) while the tree was about to cut 0.6.0; the
  same `anodizer preflight` in a full clone of the same commit probed 0.6.0
  and reported clean.
- Every job that compiles the workspace installs protoc first
  (`./.github/actions/setup-protoc`, or `setup-rust` with `protoc: 'true'`):
  cfgd-csi's build script runs prost-build, and ubuntu-latest carries no
  `protoc`. The preflight job compiles too, through anodizer's
  `cargo publish --dry-run` simulation; run 37405761600 failed there once the
  registry probe above passed. `every_job_that_compiles_the_workspace_installs_protoc`
  classifies every job running anodizer or cargo and fails on one it has not met.
- crates.io Trusted Publishing (`.anodizer.yaml` cargo `auth: oidc`) runs in a
  DEDICATED `publish-oidc.yml` (`on: workflow_dispatch`); `release.yml` and
  the reusable `publish-crate.yml` cannot host it: crates.io TP rejects the `workflow_run`
  event those fire on ("does not support the workflow_run event trigger" — the
  OIDC `event_name` claim is fixed per trigger and checked before any
  workflow-filename match), and `workflow_dispatch` is on its accepted list.
  `release.yml`'s `dispatch-oidc` job fires `publish-oidc.yml` via the
  `dispatch-and-wait` composite (a reusable `workflow_call` can't be used — it
  would re-inherit the caller's `workflow_run` event and re-taint the claim),
  polls it to a verdict, and rolls the tags + the trio's GitHub releases back on
  cargo failure. anodizer topo-sorts the workspace, so one `--publishers cargo`
  call publishes all six crates in `cfgd-schema → cfgd-crd → cfgd-core →
  trio` dependency order — the trio's `publish-crate.yml` legs run
  `--skip cargo` (the exact complement). The
  Trusted-Publisher configs on crates.io therefore name `publish-oidc.yml` (the
  file that runs cargo publish), NOT `release.yml`.
- Atomic release topology: the tag step runs `tag --changelog --push`, which
  pushes the bump commit and the tags to master through ONE atomic refspec
  push, so neither an orphan tag nor a bump commit stranded off master is
  representable; a push racing master is rejected before anything is
  published. Never `--push-tags-only`, and never an `advance-master` job
  (the post-publish fast-forward it did is the window the 2026-07-28 422
  race lived in). The tag job's checkout and action step both take GH_PAT:
  master protection grants the push bypass to the repository admin alone.
  The pre-tag guard (highest `vX.Y.Z` release tag, prereleases excluded,
  must be an ancestor of master, else fail with the
  `git push origin <tag-sha>:refs/heads/master` reconcile command) stays
  before the anodizer tag step: it now catches only a tag pushed outside
  the workflow.
- Preflight's bump-message guard breaks the tag-push→CI→Release
  self-retrigger loop (GH_PAT pushes DO retrigger CI — deliberately, for
  master-badge health); don't loosen it.
- Nightly is sharded per-OS via anodizer split/merge (`partial.by: os` in
  `.anodizer.yaml`): three `build` shards (ubuntu/macos/windows, same runner
  labels as determinism-shards, `auto-install: 'true'`, fail-fast off) each
  run `release --nightly --split` and upload
  `nightly-dist-<shard>` with `include-hidden-files: true`; the ubuntu
  `publish` leg downloads all shards (`merge-multiple: true`) and runs
  `release --nightly --merge`. Publish/sign secrets
  (gpg/apk keys, CLOUDSMITH/SMTP/SNAPCRAFT/GPG_FINGERPRINT) live ONLY on the
  merge leg; split legs get GH_PAT alone. Never collapse nightly back to a
  single ubuntu job — darwin targets cannot zig-link without a macOS SDK.
- The `test-freebsd` job in ci.yml is a `vmactions/freebsd-vm` guest (no
  GitHub-hosted FreeBSD runner exists), pinned to the same release as the
  acceptance VM. It runs `task test:ci` like every other test leg — the
  FreeBSD scope decision lives in the Taskfile, and the workflow holds none: `test:ci`
  detects FreeBSD via `uname -s` (no `RUNNER_OS` inside the guest) and scopes
  to `-p cfgd-core -p cfgd`, because cfgd-csi/cfgd-operator are k8s
  server-side with no FreeBSD surface (same rationale as the Windows branch).
  The toolchain is `rustup-init` not pkg `rust` (guarantees `>= MSRV`, mirrors
  the VM); `task`/`nextest`/`npm`/`bash` come from pkg (`bash` because the
  demo-script fixture tests run the real bash scripts and FreeBSD base ships
  none), and `prepare` sets `git config --global --add safe.directory '*'`
  because the synced workspace keeps the runner's uid while the tests run as
  root, and git refuses to read a repository another uid owns (the demo pin
  runs `git ls-files` on the workspace); no protoc (neither in-scope
  crate compiles protos). The `run:` block opens on `set -e`: it holds several
  commands, the guest script takes the action's shell flags (GitHub's
  `bash -e` default does not apply there), and without the abort a failing `task test:ci` is followed by a
  passing build and the leg reports green on red tests.
- Every test leg (the ubuntu/macos/windows `test` matrix and the FreeBSD
  guest) runs `task installer:test` after `task test:ci`:
  `scripts/tests/test-install-dir.sh` lifts `resolve_install_dir` and `resolve_version` out of
  `scripts/install.sh.tpl` and runs it under that OS's own `sh`, the shell a
  `curl | sh` install runs there. `task ci` and `task test:freebsd` run it
  too. `every_host_script_proof_is_reachable_from_ci` fails when a script
  under `tests/real-host/`, `scripts/tests/` or `chart/cfgd/tests/`, or a
  `tests/e2e/common/test-*.sh`, has no Taskfile target a workflow runs.
- After `task test:ci` that same guest builds `--bin cfgd` and runs
  `task test:freebsd:npm-prefix`, the real-host proof of the unprivileged npm
  global-prefix fallback documented in `docs/packages.md`: the unit pins
  inject both elevation and the write-probe, so only a real non-root user
  against the real `www/npm` (configured prefix `/usr/local`, root-owned) can
  observe cfgd fall back to `$HOME/.npm-global` and pass `--prefix`.
  **That step runs as root and mutates the guest**: it installs `www/npm`,
  and it creates and `pw userdel -r`s the `cfgdnpm` user, home included. It
  belongs only on a disposable guest, which is why the FreeBSD-only decision
  is a Taskfile `uname -s` branch like `test:ci`'s and never a leg of
  `task ci`; the script refuses a non-root caller, a non-FreeBSD host, and a
  target user whose uid or home says it is somebody real. `npm` is installed
  in `prepare`; the guest script cannot install it because `IGNORE_OSVERSION` is not
  exported into the `run:` shell. The guest gets `mem: 10240`: rustc compiling cfgd-core's
  test crate was SIGKILLed on the default allotment (run 34063783806), and
  the 16 GB runner can spare it. `task test:freebsd` runs the same leg
  locally against the accept VM (start-if-stopped, poll, sync, `task test:ci`).
  The guest also carries `copyback: "false"`. The action's default copies
  `/home/runner/work/` back to the runner when the run ends, which means the
  guest's whole `target/` tree: the transfer died 3.3 GB in and failed the job
  on work that had already passed (run 34556958882). No later step reads a
  guest file, so there is nothing to bring home. A step that needs one turns
  the copy back on and says which file it reads.
- The `demo-sync` job in ci.yml runs `demo/scripts/check-sync.sh` (the same
  script `task demo:check` runs) on every PR and master push, with no Rust
  toolchain: it only diffs each GIF's stamped commit in `demo/recorded.txt`
  against HEAD, which is why its checkout carries `fetch-depth: 0`. The stamp is
  the commit the take was recorded at (`record.sh` writes it beside the frames,
  `stamp.sh` copies it), and the check also fails a GIF not committed after its
  stamp, so a hand-written stamp is refused. The inputs are one list for every
  tape: all of `crates/` minus test code, changelogs and the test-fixtures crate
  (embedded fixtures count), `demo/scripts/` minus the checker and `stamp.sh`
  (both run after a take), the root manifests, `chart/`, the release
  Dockerfiles and `.dockerignore`, so every dependency or chart change flags
  all eight GIFs. The release bump commit (subject `chore(release): bump`, the
  prefix release.yml skips on) is passed over: a path counts only when it
  differs from the stamp and a non-bump commit touched it, since the demo
  builds every binary and image from source and the bump moves no render.
  Otherwise every release would leave master CI red until a re-record. A flag
  is cleared only by re-recording the GIF; there is no allow-list. A stamped commit rewritten by a rebase, a reword, a
  rebase-merge or a squash-merge is unreachable and fails the job until the GIF
  is re-recorded. `every_demo_gif_is_stamped_and_checked` parses the workflow
  and fails if the job loses its bare `pull_request` trigger, gains `needs`,
  `if` or `continue-on-error` on the job or the step, or runs anything but the
  script, or when the script's `BUMP_SUBJECT` is not the prefix release.yml
  skips on; it also fails when a file a crate embeds is not an input.
- The `test-thread-model` job in ci.yml runs `task test:threads` — plain
  `cargo test --test-threads=16`, without nextest. It is not redundant with the
  `test` job: nextest runs one process per test, so each test gets its own
  `environ` and its own copy of every `static`, and a race on process-global
  state shared BETWEEN tests (PATH mutation vs `command_path` resolution, the
  `console` crate's global colour flags) cannot be observed there at all.
  ubuntu-only is deliberate — the race class is not OS-specific, so a matrix
  buys nothing.
- The `audit` job in ci.yml ends with `anodizer check version-files`, the
  same check `task ci` runs as `version-files:check`. It exists because a
  release that fails AFTER `anodizer tag` never lands its bump on master, and
  every later old→new `version_files` sweep then finds nothing to replace —
  the literal freezes (v0.8.0 left `chart/cfgd/Chart.yaml` and four docs at
  0.7.0 through two more releases). Keep it in the audit job and out of the
  release workflow: the point is to fail a PR, before anything is tagged.
  Its sibling, right after it in the same job, is `task chart:tags:check`,
  which renders the chart with every first-party image enabled and holds
  each `cfgd*` tag to the release contract — the chart's three components
  version independently (agent = `appVersion`, operator/csi = their own
  crate versions), so literals agreeing with each other prove nothing, and
  the published 0.9.0 chart resolved an operator tag nobody had pushed. The
  agent pin is swept by anodizer's `version_files` at tag time, so it must
  name the released version and exist on ghcr. The operator and CSI pins are
  swept at tag time too, by anchored `version_files` entries whose `match`
  scopes each rewrite to its own crate's line, so each must equal its crate's
  current version and exist on ghcr. A pin the release cut from the checked
  commit publishes is asked of ghcr first and forgiven an absence while that
  release is still building: either `anodizer tag --dry-run` predicts the
  version (the commit is about to be tagged), or the crate's own release tag,
  composed from its `tag_template` in `.anodizer.yaml`, exists and its tagged
  commit is under two hours old (anodizer's bump commit, or a commit pushed
  while that release still builds; runs 35131202311 and 35136058425 failed
  all three pins as MISSING on those two shapes, minutes before the release
  pushed the images). The window is what keeps ghcr the authority afterwards:
  a tag survives a cancelled or failed image push (rollback carries
  `!cancelled()`, and run 35130988198 left all six tags standing), so a tag
  alone can never vouch for an image. The guard keeps its hand-maintained
  branch for a pin no crate enrolls: on a release branch such a pin must
  equal the predicted version, which is why the guard as an existence check
  could never pass a pin bump (run 34063783806); off a release branch it may
  run ahead of the released version, which the release branch's own run then
  checks exactly. Both guards ask registry/anodizer questions and
  no Rust ones; they sit in the one job that holds the tools they need (`task`,
  anodizer on PATH from the action step, docker, helm, yq, jq), and that job
  checks out with `fetch-depth: 0` because the prediction walks the tags.
  The third chart step in that job is `task chart:test`, which renders the
  chart per case in `chart/cfgd/tests/render.sh` and compares the operator
  Deployment's update strategy and readiness probe, and the cluster-scoped
  objects with their webhook selectors, the CSI plugin paths and the env that
  names the CSI driver and scopes the operator, with
  `chart/cfgd/tests/golden/`. It needs only helm and yq, and it sits beside the
  other chart guards so every chart check runs in one place.
  After it, `task e2e:tags:check` runs `tests/e2e/common/test-image-tags.sh`:
  it needs no cluster, resolves the e2e image tag map (`IMAGE_TAG` plus one
  override per image) for every override, and fails when any script under
  `tests/e2e/` composes a first-party image reference outside
  `common/helpers.sh`. The same task then runs
  `tests/e2e/common/test-port-forward.sh`, which drives `port_forward`,
  `stop_port_forward`, `http_get_to_file` and `http_evidence` against a
  stand-in kubectl and fails when any script under `tests/e2e/` starts a
  `kubectl port-forward` outside `common/helpers.sh`, or when a `run-all.sh`
  sources a setup that starts one before installing its EXIT trap.
  Its `tests/e2e/common/test-pr-install.sh` takes kubectl (an offline
  `annotate --local` call that reads the CRD fixtures' YAML) and jq from the
  ubuntu-latest image, with no install step and no cluster, and reports one
  FAIL when either is missing.
- The `audit` job also runs `task shellcheck`, after `task audit:test`: the
  lint gate over every tracked `*.sh` (`git ls-files '*.sh'`, the same
  population `task lint` and `task ci` check). It sits in this job because it
  needs no Rust toolchain, only `task` and the pinned shellcheck that
  `./.github/actions/setup-shellcheck` puts first on PATH. The `snapshot`
  job ends with `task installer:shellcheck`, which lints `dist/install.sh`
  as POSIX sh: the task renders that file from `scripts/install.sh.tpl` with
  `task installer:render` (a real snapshot run, because an anodizer dry run
  writes nothing into `dist/`), and the template does not parse as shell. That
  render compiles cfgd for the gnu target, so the job runs `setup-rust` (toolchain,
  sccache, go-task) and installs the pinned shellcheck.
- The `rustdoc` job runs `task doc` (`cargo doc --workspace --no-deps
  --document-private-items --all-features` under `RUSTDOCFLAGS="-D warnings"`,
  the flag spelled once as the Taskfile's `RUSTDOC_DENY_WARNINGS` var) as its
  only step, in the first wave beside `fmt` and `clippy`: it is the longest
  single step in the workflow, and inside the `clippy` job it queued the
  schema/CRD/chart drift guards behind it. Its checkout+toolchain setup is
  paid twice on purpose; the doc leg's `--all-features` pulls in
  `test-helpers`, which `cargo clippy --workspace --all-targets` does not
  build, so the two legs never shared a build cache even in one job.
  `--all-features` is required:
  `cfgd-core` is the only crate in the workspace with a non-default feature (`test-helpers`),
  and without it the gate never compiles `test_helpers.rs` or the
  `EnvHostProbeOverride` seam at all, so a broken link inside either one
  passes clean locally and in CI alike. Denying warnings turns every rustdoc
  lint (broken intra-doc link, private-item link from a public item, bare
  URL, unclosed HTML tag, redundant explicit link target) into a build
  failure; the fix is to correct the reference. Neither `#[allow(rustdoc::…)]`
  nor a `///` demoted to `//` is an accepted fix. The one standing exception is a clap-derive `///` whose
  placeholder syntax is user-facing help text (`cli/mod.rs`'s four
  `<manager>`-style arg docs on `ProfileCreateArgs`/`ProfileUpdateArgs`/
  `ModuleCreateArgs`/`ModuleUpdateArgs`, rendered verbatim in `cfgd --help`):
  escaping there would leak backslashes into help output, so those four carry
  `#[allow(rustdoc::invalid_html_tags)]`. Everywhere else, prefer a backtick
  code span over a backslash escape for a literal that looks like an HTML
  tag — it resolves the same lint and reads cleaner in the source. The gate
  lives in this job and in `task push`, which runs it ahead of the push and
  blocks on a failure; no other local target (`task ci`, `task check`, `task
  lint`, the `task commit` chain) chains to `task doc`, and the task itself
  refuses to start with under 3 GB available (`_check:mem-headroom`). Each
  rustdoc peaks near 1.2 GB (measured 2026-12-07, Linux and macOS, one crate
  at a time). The 41 OOM kills between 2026-09-04 and 2026-09-09 were rustdoc
  beside rust-analyzer and other sessions on the 12 GB dev host; the 10 GB
  floor set then exceeded what that host can ever report available, so
  `task push` could not run there until it was corrected. A broken link blocks the merge and does not block
  a commit — CI refuses it before it lands.
- **Every e2e job that cargo-builds carries the compile-cache layering, under its
  own key.** Five e2e jobs compile on the runner and do not ride the
  setup job's images: `setup` (e2e-setup.yml, building the three images),
  `operator-tests` (`test-oci.sh` → `ensure_cfgd_binary`), `full-stack-tests`
  (`setup-fullstack-env.sh` → `ensure_cfgd_binary`), `gateway-tests`
  (`test-device-projection.sh` drives a real binary against the gateway) and
  `cli-tests` (the suite is native). Each carries
  four parts — `SCCACHE_GHA_ENABLED` + `RUSTC_WRAPPER: sccache` in its env,
  `mozilla-actions/sccache-action`, and `Swatinem/rust-cache` under a `key:` no
  sibling shares (`e2e-setup`, `e2e-operator`, `e2e-full-stack`,
  `e2e-gateway`, `e2e-cli`) — because two jobs on one key is one cache their
  different `target/` trees evict each other from. `node-tests`, `helm-tests`,
  `server-tests` and `crossplane-tests` (which checks the CRDs ArgoCD applied
  against the committed `schemas/crds.yaml`) compile nothing and carry no Rust
  toolchain at all. A new e2e job
  that builds joins the list with its own key. A cold build is what the per-job
  budget cannot absorb: raising the timeout hides a missing cache and leaves
  it missing.
- **What `.claude/scripts/audit.sh`'s "e2e compile-cache layering" gate judges.**
  Its population is the `.github/workflows/e2e*.yml` glob, and a glob matching
  nothing fails the gate, so an unwatched tree cannot pass. Inside each file it
  cuts the `jobs:` map at every two-space job key, a trailing `# comment` on that
  key included, and for every job carrying a `dtolnay/rust-toolchain` step it
  demands all four parts plus a `key:`; the key map is judged over every scanned
  workflow at once, so two files cannot hand GitHub one key either. The toolchain
  step is the whole of the tell, and that is the gate's ceiling: the real build is
  three indirections away (job → task target → `run-all.sh` → `ensure_cfgd_binary`),
  so a job that compiles inside a container already shipping `rustc`, or through an
  action that installs its own toolchain, carries no tell and is NOT caught. Such a
  job layers the cache by hand and says so in a comment beside its `env:`.
- Outside e2e.yml, the layering rides `./.github/actions/setup-rust` (toolchain +
  sccache + rust-cache + protoc + go-task, each gated by an input), which every
  compiling ci.yml job uses; `msrv` layers by hand because it installs a pinned
  older toolchain. `fmt` passes `cache: 'false'`, so it gets no sccache either,
  and that is correct: rustfmt parses the sources itself and never invokes
  rustc, so the workflow-level `RUSTC_WRAPPER` is never spawned for it. The
  `snapshot` job compiles nothing and runs no `cargo` step, and `test-freebsd`
  builds inside a vmactions guest a runner-side cache cannot reach. The `audit`
  and `cargo-audit` jobs compile nothing either, yet each installs
  `mozilla-actions/sccache-action` on its own and no `rust-cache`: the
  workflow-level `RUSTC_WRAPPER: sccache` applies to every job, so a cargo
  subcommand that only reads metadata still cannot start without the wrapper
  binary on PATH (`task audit`'s `cargo tree -p cfgd-csi` failed exactly that
  way in run 34556958882). The question a new job answers is whether sccache is
  on PATH at all, and two shapes answer no: a job with no `setup-rust` step,
  and a job passing `cache: 'false'`, which skips the action's own sccache
  step. Either one installs sccache itself the moment it runs a cargo
  subcommand that resolves dependencies or compiles (`cargo tree`, `cargo
  audit`, any build or test run). `cargo fmt` on its own is the one exemption,
  for the rustfmt reason above. release.yml, nightly.yml,
  determinism-shards.yml and the two publish workflows run no `cargo` step at
  all: anodizer-action owns those builds, and a determinism rebuild must start
  from a clean `target/` by definition.
- e2e.yml's `e2e-teardown` job runs `bash tests/e2e/pr-install-down.sh`
  with no go-task step, as e2e-setup.yml runs `setup-cluster.sh`: a tool
  install that times out there leaves the PR install on the cluster, and the
  next run's setup refuses it until its heartbeat is stale. The suite jobs keep
  `task e2e:<suite>`: a failed go-task install there fails that suite and
  leaves nothing behind. The teardown job's `timeout-minutes` (15) covers the
  script's worst case of 660s (four `--timeout=90s` deletes, the 180s
  `RUN_NS_TIMEOUT` wait and `helm uninstall --timeout=120s`) plus checkout and
  reads: a job killed mid-teardown leaks the install. A change to one of those
  waits rechecks the budget.
- A job in e2e.yml whose suite deletes operator pods runs after every job
  whose suite talks to the PR install's device gateway, through its `needs:`
  directly or through another job. The gateway runs in the operator leader
  pod, so OP-LC-03's leader delete would otherwise break a gateway case
  running beside it. `operator-tests` therefore needs `gateway-tests`,
  `full-stack-tests`, `node-tests`, `server-tests` and `helm-tests`, and runs
  whatever they concluded (`!cancelled()` with a successful setup).
  `tests/e2e/common/test-pr-install.sh` (`task e2e:tags:check`) reads the job
  graph with `tests/e2e/common/job-graph.awk`, follows each job's `task e2e:*`
  target to its scripts, and fails on a deleting job that does not wait for a
  gateway job.
- Self-hosted runner labels for actionlint live in `.github/actionlint.yaml`.
- Any job that `uses: ./.github/actions/...` MUST have a checkout step
  before it (the local action file only exists on the runner after
  checkout), and the checkout must precede any `download-artifact` step
  (checkout's git-clean deletes files already in the workspace).
- Reruns of a failed run execute the workflow file FROZEN at its original
  dispatch — a workflow fix never reaches an existing run. If a push-leg
  defect strands built artifacts, recover with a temporary dispatch
  workflow that downloads the run's artifacts and republishes them (the
  v0.5.0 recipe, `backfill-xpkg.yml`, lives in git history — added and
  removed around the v0.5.0 crossplane backfill), then delete it: a
  standing copy of push steps drifts from release.yml.
