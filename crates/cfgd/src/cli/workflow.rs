use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;

use anyhow::Context;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Printer, Role};

use super::*;

pub fn cmd_workflow_generate(cli: &Cli, printer: &Printer, force: bool) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);
    let workflow_dir = config_dir.join(".github").join("workflows");
    let workflow_path = workflow_dir.join("cfgd-release.yml");

    // Scan for profiles and modules
    let profile_names = scan_profile_names(&config_dir.join("profiles"), printer)?;
    let module_names = scan_module_names(&cfgd_core::declared_modules_dir(&config_dir), printer)?;

    let default_branch =
        cfgd_core::detect_default_branch(&config_dir).unwrap_or_else(|| "master".to_string());

    if profile_names.is_empty() && module_names.is_empty() {
        printer.emit(
            Doc::new()
                .status(
                    Role::Warn,
                    "No profiles or modules found — nothing to generate",
                )
                .with_data(serde_json::json!({
                    "path": cfgd_core::to_posix_string(&workflow_path),
                    "profiles": Vec::<String>::new(),
                    "modules": Vec::<String>::new(),
                    "skipped": true,
                })),
        );
        return Ok(());
    }

    // Check for existing file
    if workflow_path.exists()
        && !force
        && !printer
            .prompt_confirm(&format!(
                "Workflow already exists at {} — overwrite?",
                cfgd_core::fold_home_in_text(&workflow_path.posix().to_string())
            ))
            .unwrap_or(false)
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Skipped workflow generation")
                .with_data(serde_json::json!({
                    "path": cfgd_core::to_posix_string(&workflow_path),
                    "skipped": true,
                    "profiles": &profile_names,
                    "modules": &module_names,
                })),
        );
        return Ok(());
    }

    let links = scan_link_targets(&config_dir, &module_names, &profile_names)?;
    links.warn_untracked(printer);
    let yaml =
        generate_release_workflow_yaml(&module_names, &profile_names, &links, &default_branch)?;

    std::fs::create_dir_all(&workflow_dir).map_err(|e| {
        crate::cli::cli_error(
            cfgd_core::to_posix_string(&workflow_path),
            "write_failed",
            format!("failed to create workflow directory: {}", e),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&workflow_path) }),
        )
    })?;
    cfgd_core::atomic_write_str(&workflow_path, &yaml).map_err(|e| {
        crate::cli::cli_error(
            cfgd_core::to_posix_string(&workflow_path),
            "write_failed",
            format!("failed to write workflow file: {}", e),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&workflow_path) }),
        )
    })?;

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!(
                    "Generated release workflow at {}",
                    cfgd_core::fold_home_in_text(&workflow_path.display_posix())
                ),
            )
            // modules-row-ok: a COUNT of what the generated workflow covers, naming no module
            .kv("Modules", module_names.len().to_string())
            .kv("Profiles", profile_names.len().to_string())
            .with_data(serde_json::json!({
                "path": cfgd_core::to_posix_string(&workflow_path),
                "profiles": &profile_names,
                "modules": &module_names,
                "untrackedLinks": links
                    .untracked
                    .iter()
                    .map(|(link, reason)| serde_json::json!({ "link": link, "reason": reason }))
                    .collect::<Vec<_>>(),
            })),
    );

    Ok(())
}

/// Paths, relative to the repository root, that a module's or profile's
/// symlinks lead to. Git lists a change under a link's target at the target's
/// own path, so the generated workflow has to name that path as well.
#[derive(Default)]
pub(in crate::cli) struct LinkTargets {
    modules: BTreeMap<String, BTreeSet<LinkTarget>>,
    profiles: BTreeMap<String, BTreeSet<LinkTarget>>,
    /// Link path to the reason a change to its target is not seen.
    untracked: BTreeMap<String, &'static str>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct LinkTarget {
    /// Empty for the repository root.
    path: String,
    is_dir: bool,
}

impl LinkTargets {
    #[cfg(test)]
    pub(in crate::cli) fn for_test(modules: &[(&str, &str, bool)]) -> Self {
        let mut links = Self::default();
        for (module, path, is_dir) in modules {
            links
                .modules
                .entry(module.to_string())
                .or_default()
                .insert(LinkTarget {
                    path: path.to_string(),
                    is_dir: *is_dir,
                });
        }
        links
    }

    #[cfg(test)]
    pub(in crate::cli) fn untracked_links(&self) -> Vec<&str> {
        self.untracked.keys().map(String::as_str).collect()
    }

    pub(in crate::cli) fn warn_untracked(&self, printer: &Printer) {
        for (link, reason) in &self.untracked {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Changes to the target of link '{}' will not tag a release: {}",
                    cfgd_core::output::collapse_to_subject_line(link),
                    reason
                ),
            );
        }
    }
}

/// Follow every symlink that `modules` and `profiles` are reached through or
/// contain, and record where each one leads.
pub(in crate::cli) fn scan_link_targets(
    config_dir: &Path,
    modules: &[String],
    profiles: &[String],
) -> anyhow::Result<LinkTargets> {
    let root = config_dir
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", config_dir.posix()))?;
    let mut links = LinkTargets::default();
    for m in modules {
        let own = format!("modules/{m}");
        let mut scan = LinkScan::new(&root, own.clone(), &mut links.untracked);
        scan.enter(&root.join(own))?;
        links.modules.insert(m.clone(), scan.targets);
    }
    for p in profiles {
        let own = format!("profiles/{p}");
        let mut scan = LinkScan::new(&root, own.clone(), &mut links.untracked);
        for form in [own.clone(), format!("{own}.yaml"), format!("{own}.yml")] {
            let path = root.join(form);
            if path.exists() {
                scan.enter(&path)?;
            }
        }
        links.profiles.insert(p.clone(), scan.targets);
    }
    // A dangling link is no module or profile, so no scan above reached it.
    for dir in ["modules", "profiles"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_symlink() && !path.exists() {
                LinkScan::new(&root, String::new(), &mut links.untracked).enter(&path)?;
            }
        }
    }
    Ok(links)
}

struct LinkScan<'a> {
    root: &'a Path,
    /// The module's or profile's own path, whose changes are matched already.
    own: String,
    targets: BTreeSet<LinkTarget>,
    visited: BTreeSet<PathBuf>,
    untracked: &'a mut BTreeMap<String, &'static str>,
}

impl<'a> LinkScan<'a> {
    fn new(root: &'a Path, own: String, untracked: &'a mut BTreeMap<String, &'static str>) -> Self {
        Self {
            root,
            own,
            targets: BTreeSet::new(),
            visited: BTreeSet::new(),
            untracked,
        }
    }

    /// Record what `path` leads to when a link is involved, then scan it.
    fn enter(&mut self, path: &Path) -> anyhow::Result<()> {
        let Ok(real) = path.canonicalize() else {
            self.untrack(path, "the target does not exist");
            return Ok(());
        };
        let Ok(relative) = real.strip_prefix(self.root) else {
            self.untrack(path, "the target is outside this repository");
            return Ok(());
        };
        if real != path {
            // A change to a link on the way moves the target too.
            let mut leads_to = links_on_the_way(path);
            leads_to.retain(|link| link != path && link.starts_with(self.root));
            leads_to.push(real.clone());
            for step in &leads_to {
                let relative = step.strip_prefix(self.root).unwrap_or(relative);
                let Some(name) = workflow_literal(relative) else {
                    self.untrack(path, "a workflow file cannot spell the target's name");
                    continue;
                };
                if !Path::new(&name).starts_with(&self.own) {
                    self.targets.insert(LinkTarget {
                        path: name,
                        is_dir: !step.is_symlink() && step.is_dir(),
                    });
                }
            }
        }
        if real.is_dir() {
            self.scan_dir(real)?;
        }
        Ok(())
    }

    fn scan_dir(&mut self, dir: PathBuf) -> anyhow::Result<()> {
        if !self.visited.insert(dir.clone()) {
            return Ok(());
        }
        let context = || format!("cannot read {}", dir.posix());
        for entry in std::fs::read_dir(&dir).with_context(context)? {
            let entry = entry.with_context(context)?;
            let file_type = entry.file_type().with_context(context)?;
            if file_type.is_symlink() {
                self.enter(&entry.path())?;
            } else if file_type.is_dir() && entry.file_name() != ".git" {
                self.scan_dir(entry.path())?;
            }
        }
        Ok(())
    }

    fn untrack(&mut self, link: &Path, reason: &'static str) {
        let link = link.strip_prefix(self.root).unwrap_or(link);
        self.untracked
            .insert(cfgd_core::to_posix_string(link), reason);
    }
}

/// Every symlink crossed while resolving `path`, which must resolve.
fn links_on_the_way(path: &Path) -> Vec<PathBuf> {
    let split =
        |p: &Path| -> Vec<OsString> { p.components().map(|c| c.as_os_str().to_owned()).collect() };
    let mut links = Vec::new();
    let mut pending = VecDeque::from(split(path));
    let mut at = PathBuf::new();
    while let Some(component) = pending.pop_front() {
        if component == ".." {
            at.pop();
            continue;
        }
        at.push(component);
        if let Ok(target) = std::fs::read_link(&at) {
            links.push(at.clone());
            at.pop();
            for component in split(&target).into_iter().rev() {
                pending.push_front(component);
            }
        }
    }
    links
}

/// `path` with `/` separators, or `None` when its name would break the
/// generated file: a line break, a byte that is not UTF-8, or the `${{` GitHub
/// expands inside a script.
fn workflow_literal(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path.iter().map(|part| part.to_str()).collect();
    let joined = parts?.join("/");
    (!joined.contains(char::is_control) && !joined.contains("${{")).then_some(joined)
}

/// `path` as a literal inside a single-quoted entry of `on.push.paths`, where
/// GitHub reads `*?+[]!` as glob syntax.
fn escape_path_filter(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '*' | '?' | '+' | '[' | ']' | '!' | '\\' => out.extend(['\\', c]),
            '\'' => out.push_str("''"),
            _ => out.push(c),
        }
    }
    out
}

/// The further alternatives a leg's grep needs to match its links' targets.
fn target_alternatives(targets: Option<&BTreeSet<LinkTarget>>) -> String {
    targets
        .into_iter()
        .flatten()
        .map(|target| {
            if target.path.is_empty() {
                return "\\|^".to_string();
            }
            let literal = escape_bre_literal(&target.path).replace('\'', "'\\''");
            format!("\\|^{literal}\\(/\\|$\\)")
        })
        .collect()
}

/// Fold a resource name into a shell/expression-safe job-output key:
/// `-` and `.` become `_` so the key stays referenceable inside
/// `${{ steps.changes.outputs.<key> }}` (a literal `.` would parse as a
/// property accessor in the expression).
fn output_key(name: &str) -> String {
    name.replace(['-', '.'], "_")
}

/// Escape basic-regex metacharacters so a resource name interpolates into
/// the generated `grep` patterns as a literal. Validated names only permit
/// `.` among the specials, but escape the full BRE set for robustness.
/// `(`/`)` stay bare: in BRE a BACKSLASHED paren is a group.
///
/// The composed patterns target GNU BRE specifically (`\|` alternation and
/// an anchoring `$` inside a group are GNU extensions, not POSIX): the
/// generated workflow pins `runs-on: ubuntu-latest`, so GNU grep is
/// guaranteed. The lines are not portable to BSD/macOS grep as-is.
fn escape_bre_literal(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '.' | '[' | ']' | '*' | '^' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn generate_release_workflow_yaml(
    modules: &[String],
    profiles: &[String],
    links: &LinkTargets,
    default_branch: &str,
) -> anyhow::Result<String> {
    // Distinct names can fold to the same output key (`web.app` / `web-app` /
    // `web_app` → `web_app`), which would emit duplicate YAML mapping keys
    // GitHub rejects at load. Fail here naming the sources — silently
    // suffixing would change which paths wire to which tag job. GitHub reads
    // output names case-insensitively, so `Web` and `web` collide too.
    let mut folded: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for m in modules {
        folded
            .entry(format!("module_{}", output_key(m).to_ascii_lowercase()))
            .or_default()
            .push(format!("module '{m}'"));
    }
    for p in profiles {
        folded
            .entry(format!("profile_{}", output_key(p).to_ascii_lowercase()))
            .or_default()
            .push(format!("profile '{p}'"));
    }
    let collisions: Vec<String> = folded
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(key, sources)| format!("{} from {}", key, sources.join(", ")))
        .collect();
    if !collisions.is_empty() {
        return Err(crate::cli::cli_error(
            "workflow",
            "validation_failed",
            format!(
                "cannot generate workflow: resource names fold to the same job-output key ({}); rename one name in each colliding set so they stay distinct after '-'/'.' fold to '_' and letter case is ignored",
                collisions.join("; ")
            ),
            serde_json::json!({ "collisions": collisions }),
        ));
    }

    let mut yaml = String::new();
    let has_targets = !modules.is_empty() || !profiles.is_empty();

    // Header
    yaml.push_str(&format!(
        "# Auto-generated by cfgd — manages release tagging for modules and profiles.\n\
         # Regenerate with: cfgd workflow generate --force\n\
         name: cfgd Release\n\
         \n\
         on:\n\
         \x20 push:\n\
         \x20   branches: [{}]\n",
        default_branch,
    ));

    if has_targets {
        yaml.push_str("    paths:\n");
        // The bare directory path is what git lists when that directory is a
        // symlink, and `<name>/**` does not match it.
        for m in modules {
            yaml.push_str(&format!("      - 'modules/{}'\n", m));
            yaml.push_str(&format!("      - 'modules/{}/**'\n", m));
        }
        for p in profiles {
            // Flat form (legacy) plus the canonical bundle form emitted by
            // `cfgd profile migrate` — `profiles/<name>/**` covers the bundle
            // manifest AND its files/ payload. Both are kept for the dual-read
            // support window so edits to either layout still trigger a release.
            yaml.push_str(&format!("      - 'profiles/{}.yaml'\n", p));
            yaml.push_str(&format!("      - 'profiles/{}.yml'\n", p));
            yaml.push_str(&format!("      - 'profiles/{}'\n", p));
            yaml.push_str(&format!("      - 'profiles/{}/**'\n", p));
        }
        let targets: BTreeSet<&LinkTarget> = links
            .modules
            .values()
            .chain(links.profiles.values())
            .flatten()
            .collect();
        for target in targets {
            let path = escape_path_filter(&target.path);
            if path.is_empty() {
                yaml.push_str("      - '**'\n");
                continue;
            }
            yaml.push_str(&format!("      - '{path}'\n"));
            if target.is_dir {
                yaml.push_str(&format!("      - '{path}/**'\n"));
            }
        }
    } else {
        yaml.push_str(
            "    # paths: (auto-populated when modules/profiles are created)\n\
             \x20   #   - 'modules/<name>'\n\
             \x20   #   - 'modules/<name>/**'\n\
             \x20   #   - 'profiles/<name>.yaml'\n\
             \x20   #   - 'profiles/<name>'\n\
             \x20   #   - 'profiles/<name>/**'\n",
        );
    }

    yaml.push_str(
        "\n\
         permissions:\n\
         \x20 contents: write\n\
         \n\
         jobs:\n",
    );

    if !has_targets {
        yaml.push_str(
            "  # Jobs are auto-generated when modules or profiles are created.\n\
             \x20 # Run `cfgd workflow generate --force` to regenerate manually.\n\
             \x20 placeholder:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   steps:\n\
             \x20     - run: echo \"No modules or profiles to tag yet.\"\n",
        );
        return Ok(yaml);
    }

    // Detect changes job
    yaml.push_str(
        "\x20 detect-changes:\n\
         \x20   runs-on: ubuntu-latest\n\
         \x20   outputs:\n",
    );
    for m in modules {
        let safe = output_key(m);
        yaml.push_str(&format!(
            "      module_{}: ${{{{ steps.changes.outputs.module_{} }}}}\n",
            safe, safe
        ));
    }
    for p in profiles {
        let safe = output_key(p);
        yaml.push_str(&format!(
            "      profile_{}: ${{{{ steps.changes.outputs.profile_{} }}}}\n",
            safe, safe
        ));
    }

    // A push delivers every commit after `github.event.before`. That commit is
    // unknown when the push created the branch (GitHub sends all zeros) or a
    // force push removed it, and `git cat-file -e` fails for both; nothing is
    // then known to be unchanged, so every path at HEAD counts. The list is
    // NUL-separated because git quotes an unusual path (non-ASCII, `"`, `\`, a
    // newline) in its line-based output, and a quoted path misses the
    // `^`-anchored patterns below. It goes through a file because a shell
    // variable cannot hold a NUL. `--no-renames` lists both paths of a moved
    // file, so the module that lost it counts as changed;
    // `--ignore-submodules=none` lists a submodule whose `.gitmodules` entry
    // says `ignore = all`.
    yaml.push_str(
        "\x20   steps:\n\
         \x20     - uses: actions/checkout@v4\n\
         \x20       with:\n\
         \x20         fetch-depth: 0\n\
         \x20     - id: changes\n\
         \x20       env:\n\
         \x20         BEFORE: ${{ github.event.before }}\n\
         \x20       run: |\n\
         \x20         CHANGED=\"$RUNNER_TEMP/cfgd-changed-paths\"\n\
         \x20         if git cat-file -e \"$BEFORE^{commit}\" 2>/dev/null; then\n\
         \x20           git diff --no-renames --ignore-submodules=none --name-only -z \"$BEFORE\" HEAD > \"$CHANGED\"\n\
         \x20         else\n\
         \x20           git ls-tree -r --name-only -z HEAD > \"$CHANGED\"\n\
         \x20         fi\n",
    );

    for m in modules {
        let safe = output_key(m);
        yaml.push_str(&format!(
            "          if grep -qz '^modules/{}\\(/\\|$\\){}' \"$CHANGED\"; then\n\
             \x20           echo \"module_{}=true\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         else\n\
             \x20           echo \"module_{}=false\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         fi\n",
            escape_bre_literal(m),
            target_alternatives(links.modules.get(m)),
            safe,
            safe
        ));
    }
    for p in profiles {
        let safe = output_key(p);
        // BRE alternation covering BOTH manifest forms while rejecting
        // sibling prefixes: the flat file must be exactly
        // `profiles/<name>.yaml|yml` (anchored, so `profiles/<name>.app.yaml`
        // does not match) and the bundle form requires the `/` separator, or
        // the end of the path for a symlinked bundle (so
        // `profiles/<name>-other/...` does not match).
        yaml.push_str(&format!(
            "          if grep -qz '^profiles/{}\\(\\.\\(yaml\\|yml\\)$\\|/\\|$\\){}' \"$CHANGED\"; then\n\
             \x20           echo \"profile_{}=true\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         else\n\
             \x20           echo \"profile_{}=false\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         fi\n",
            escape_bre_literal(p),
            target_alternatives(links.profiles.get(p)),
            safe,
            safe
        ));
    }

    // Tag modules job
    //
    // `fail-fast: false` in both tag jobs: a leg fails whenever its tag already
    // exists, and by default GitHub then cancels the legs still running. The
    // next push would not flag those modules again.
    if !modules.is_empty() {
        // Pin the cfgd the job installs to the version that generated the file.
        // An older cfgd has no `metadata.version` in its `module show` payload
        // and returns an empty jsonpath match, which would surface as "declares
        // no metadata.version" against an author who did declare one.
        yaml.push_str(&format!(
            "\n\
             \x20 tag-modules:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   needs: detect-changes\n\
             \x20   env:\n\
             \x20     CFGD_VERSION: v{}\n\
             \x20   strategy:\n\
             \x20     fail-fast: false\n\
             \x20     matrix:\n\
             \x20       include:\n",
            env!("CARGO_PKG_VERSION")
        ));
        for m in modules {
            let safe = output_key(m);
            yaml.push_str(&format!(
                "          - name: {}\n\
                 \x20           changed: ${{{{ needs.detect-changes.outputs.module_{} }}}}\n",
                m, safe
            ));
        }
        yaml.push_str(
            "\x20   steps:\n\
             \x20     - uses: actions/checkout@v4\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       with:\n\
             \x20         fetch-depth: 0\n\
             \x20     - name: Install cfgd\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       run: |\n\
             \x20         set -o pipefail\n\
             \x20         mkdir -p \"$RUNNER_TEMP/bin\"\n\
             \x20         curl -fsSL \"https://github.com/tj-smith47/cfgd/releases/download/$CFGD_VERSION/install.sh\" \\\n\
             \x20           | CFGD_INSTALL_DIR=\"$RUNNER_TEMP/bin\" sh\n\
             \x20         echo \"$RUNNER_TEMP/bin\" >> \"$GITHUB_PATH\"\n\
             \x20     - name: Read module version\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       id: version\n\
             \x20       env:\n\
             \x20         MODULE: ${{ matrix.name }}\n\
             \x20       run: |\n\
             \x20         VERSION=$(cfgd module show \"$MODULE\" \\\n\
             \x20           --config-dir \"$GITHUB_WORKSPACE\" \\\n\
             \x20           -o jsonpath='{.metadata.version}')\n\
             \x20         if [ -z \"$VERSION\" ]; then\n\
             \x20           echo \"::error::module '$MODULE' declares no metadata.version — add 'version: <semver>' under metadata in modules/$MODULE/module.yaml\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         echo \"version=$VERSION\" >> \"$GITHUB_OUTPUT\"\n\
             \x20     - name: Tag module release\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       env:\n\
             \x20         MODULE: ${{ matrix.name }}\n\
             \x20         VERSION: ${{ steps.version.outputs.version }}\n\
             \x20       run: |\n\
             \x20         TAG=\"$MODULE/v$VERSION\"\n\
             \x20         if git ls-remote --exit-code --tags origin \"refs/tags/$TAG\" >/dev/null 2>&1; then\n\
             \x20           echo \"::error::tag '$TAG' already exists — bump metadata.version in modules/$MODULE/module.yaml; published tags are never rewritten\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         git tag \"$TAG\"\n\
             \x20         git push origin \"$TAG\"\n",
        );
    }

    // Tag profiles job
    if !profiles.is_empty() {
        yaml.push_str(
            "\n\
             \x20 tag-profiles:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   needs: detect-changes\n\
             \x20   strategy:\n\
             \x20     fail-fast: false\n\
             \x20     matrix:\n\
             \x20       include:\n",
        );
        for p in profiles {
            let safe = output_key(p);
            yaml.push_str(&format!(
                "          - name: {}\n\
                 \x20           changed: ${{{{ needs.detect-changes.outputs.profile_{} }}}}\n",
                p, safe
            ));
        }
        // Second granularity (cfgd's own `BACKUP_TIMESTAMP_FORMAT` shape), not
        // date: a day-stamped tag makes the second legitimate profile change of
        // the day unshippable, since a profile has no version field to bump.
        yaml.push_str(
            "\x20   steps:\n\
             \x20     - uses: actions/checkout@v4\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       with:\n\
             \x20         fetch-depth: 0\n\
             \x20     - name: Tag profile release\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       env:\n\
             \x20         PROFILE: ${{ matrix.name }}\n\
             \x20       run: |\n\
             \x20         STAMP=$(date -u +%Y%m%dT%H%M%SZ)\n\
             \x20         TAG=\"profile/$PROFILE/$STAMP\"\n\
             \x20         if git ls-remote --exit-code --tags origin \"refs/tags/$TAG\" >/dev/null 2>&1; then\n\
             \x20           echo \"::error::tag '$TAG' already exists — published tags are never rewritten; re-run the job to stamp a new release\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         git tag \"$TAG\"\n\
             \x20         git push origin \"$TAG\"\n",
        );
    }

    Ok(yaml)
}

pub(super) fn maybe_update_workflow(
    cli: &Cli,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);
    init::regenerate_workflow(&config_dir, printer)?;
    Ok(())
}
