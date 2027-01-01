use super::*;
use crate::test_helpers::test_printer;
use serial_test::serial;

/// libgit2's local transport rejects a shallow fetch, so the depth=1 the remote
/// path wants must not be requested for a `file://` or filesystem-path URL —
/// otherwise the libgit2 fallback can never clone a local repo, and `init --from`
/// fails outright whenever the git CLI is unavailable or loses a PATH race.
#[test]
fn local_git_urls_are_recognized_so_shallow_depth_is_skipped() {
    assert!(is_local_git_url("file:///tmp/upstream.git"));
    assert!(is_local_git_url("/tmp/upstream.git"));
    assert!(is_local_git_url("./relative/repo.git"));

    assert!(!is_local_git_url("https://github.com/tj-smith47/cfgd.git"));
    assert!(!is_local_git_url(
        "ssh://git@github.com/tj-smith47/cfgd.git"
    ));
    assert!(!is_local_git_url("git@github.com:tj-smith47/cfgd.git"));
}

#[test]
fn normalize_tilde_pin() {
    // ~N -> ^N.0.0 (any version N.x.x)
    assert_eq!(normalize_semver_pin("~2"), "^2.0.0");
    // ~N.M -> ~N.M.0 (any version N.M.x)
    assert_eq!(normalize_semver_pin("~2.1"), "~2.1.0");
    // Full version passed through
    assert_eq!(normalize_semver_pin("~2.1.0"), "~2.1.0");
}

#[test]
fn normalize_caret_pin() {
    assert_eq!(normalize_semver_pin("^3"), "^3.0.0");
    assert_eq!(normalize_semver_pin("^3.1"), "^3.1.0");
    assert_eq!(normalize_semver_pin("^3.1.2"), "^3.1.2");
}

#[test]
fn normalize_exact_pin() {
    assert_eq!(normalize_semver_pin("=1.2.3"), "=1.2.3");
    assert_eq!(normalize_semver_pin("1.2.3"), "1.2.3");
}

#[test]
fn version_pin_matching() {
    let pin = normalize_semver_pin("~2");
    let req = VersionReq::parse(&pin).unwrap();
    assert!(req.matches(&Version::new(2, 0, 0)));
    assert!(req.matches(&Version::new(2, 5, 0)));
    assert!(!req.matches(&Version::new(3, 0, 0)));
    assert!(!req.matches(&Version::new(1, 9, 0)));
}

#[test]
fn source_manager_creates_cache_dir() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());
    assert!(mgr.all_sources().is_empty());
}

#[test]
fn build_source_spec_with_defaults() {
    let spec =
        SourceManager::build_source_spec("acme", "git@github.com:acme/config.git", Some("backend"));
    assert_eq!(spec.name, "acme");
    assert_eq!(spec.subscription.priority, 500);
    assert_eq!(spec.subscription.profile.as_deref(), Some("backend"));
    assert_eq!(spec.sync.interval, "1h");
}

#[test]
fn build_source_spec_no_profile() {
    let spec = SourceManager::build_source_spec("test", "https://example.com/config.git", None);
    assert!(spec.subscription.profile.is_none());
}

#[test]
fn remove_nonexistent_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let err = mgr
        .remove_source("nonexistent", &test_printer())
        .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "expected 'not found' error, got: {err}"
    );
}

#[test]
fn get_nonexistent_source() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());
    assert!(mgr.get("nonexistent").is_none());
}

#[test]
fn detect_source_manifest_found() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: test-source
spec:
  provides:
    profiles:
      - base
  policy: {}
"#,
    )
    .unwrap();

    let result = detect_source_manifest(dir.path()).unwrap();
    assert!(result.is_some());
    assert_eq!(result.unwrap().metadata.name, "test-source");
}

#[test]
fn detect_source_manifest_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let result = detect_source_manifest(dir.path()).unwrap();
    assert!(result.is_none());
}

#[test]
fn detect_source_manifest_invalid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(SOURCE_MANIFEST_FILE), "not: valid: yaml: [").unwrap();
    let err = detect_source_manifest(dir.path()).unwrap_err();
    assert!(
        err.to_string().contains("invalid") || err.to_string().contains("ConfigSource"),
        "expected manifest parse error, got: {err}"
    );
}

#[test]
fn parse_manifest_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());
    let result = mgr.parse_manifest("test", dir.path());
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not found"));
}

#[test]
fn parse_manifest_valid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: test-source
  version: "1.0.0"
spec:
  provides:
    profiles:
      - base
  policy:
    required:
      packages:
        brew:
          formulae:
            - git-secrets
    constraints:
      noScripts: true
"#,
    )
    .unwrap();

    let mgr = SourceManager::new(dir.path());
    let manifest = mgr.parse_manifest("test", dir.path()).unwrap();
    assert_eq!(manifest.metadata.name, "test-source");
    assert_eq!(manifest.spec.provides.profiles, vec!["base"]);
}

/// Build an in-memory `v1.0.0 / v2.0.0 / v2.1.0` tag list with synthetic SHAs.
fn sample_tags() -> Vec<RemoteTag> {
    vec![
        RemoteTag {
            sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            name: "v1.0.0".into(),
        },
        RemoteTag {
            sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            name: "v2.0.0".into(),
        },
        RemoteTag {
            sha: "cccccccccccccccccccccccccccccccccccccccc".into(),
            name: "v2.1.0".into(),
        },
    ]
}

#[test]
fn resolve_ref_range_selects_highest_in_major() {
    // ~2 -> highest v2.x.x == v2.1.0
    let r = resolve_ref_from_tags("s", "~2", &sample_tags()).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "v2.1.0".into(),
            version: Version::new(2, 1, 0),
        }
    );
}

#[test]
fn resolve_ref_caret_one_selects_v1() {
    let r = resolve_ref_from_tags("s", "^1", &sample_tags()).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "v1.0.0".into(),
            version: Version::new(1, 0, 0),
        }
    );
}

#[test]
fn resolve_ref_exact_semver_picks_that_tag_not_higher() {
    // Bare 2.0.0 parses as a VersionReq matching exactly 2.0.0 — must NOT pick v2.1.0.
    let r = resolve_ref_from_tags("s", "2.0.0", &sample_tags()).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "v2.0.0".into(),
            version: Version::new(2, 0, 0),
        }
    );
}

#[test]
fn resolve_ref_exact_eq_pin_picks_that_tag() {
    let r = resolve_ref_from_tags("s", "=2.0.0", &sample_tags()).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "v2.0.0".into(),
            version: Version::new(2, 0, 0),
        }
    );
}

#[test]
fn resolve_ref_commit_sha_pin() {
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let r = resolve_ref_from_tags("s", sha, &sample_tags()).unwrap();
    assert_eq!(r, ResolvedRef::Commit(sha.to_string()));
}

#[test]
fn resolve_ref_no_match_errors_with_pin_and_available() {
    let err = resolve_ref_from_tags("mysource", "~9", &sample_tags()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("~9") && msg.contains("mysource"),
        "expected pin + name in error, got: {msg}"
    );
    assert!(
        msg.contains("v2.1.0"),
        "expected available-tags hint, got: {msg}"
    );
    assert!(
        matches!(
            err,
            crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
        ),
        "expected PinRefNotFound variant"
    );
}

#[test]
fn resolve_ref_rejects_dash_leading_pin() {
    // Argument-injection guard: a `-`-leading pin must never resolve, even if a
    // tag with that exact name exists in the remote.
    let tags = vec![RemoteTag {
        sha: "aaaaaaa".into(),
        name: "-x".into(),
    }];
    let err = resolve_ref_from_tags("s", "-x", &tags).unwrap_err();
    assert!(
        matches!(
            err,
            crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
        ),
        "expected PinRefNotFound for dash-leading pin, got: {err}"
    );
    // A `--output=...`-style pin is rejected the same way.
    assert!(resolve_ref_from_tags("s", "--output=/etc/x", &tags).is_err());
}

#[test]
fn resolve_ref_available_hint_sorted_newest_first() {
    // Hint lists tags semver-descending so a mis-pin error surfaces newest first.
    let err = resolve_ref_from_tags("s", "~9", &sample_tags()).unwrap_err();
    let msg = err.to_string();
    let pos_21 = msg.find("v2.1.0").expect("hint should list v2.1.0");
    let pos_20 = msg.find("v2.0.0").expect("hint should list v2.0.0");
    let pos_10 = msg.find("v1.0.0").expect("hint should list v1.0.0");
    assert!(
        pos_21 < pos_20 && pos_20 < pos_10,
        "expected newest-first tag order in hint, got: {msg}"
    );
}

#[test]
fn parse_ls_remote_tags_drops_peeled_lines() {
    let stdout = "aaaa\trefs/tags/v1.0.0\nbbbb\trefs/tags/v1.0.0^{}\ncccc\trefs/tags/v2.0.0\n";
    let tags = parse_ls_remote_tags(stdout);
    assert_eq!(tags.len(), 2);
    assert_eq!(tags[0].name, "v1.0.0");
    assert_eq!(tags[1].name, "v2.0.0");
}

#[test]
fn verify_signature_skipped_when_not_required() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let constraints = crate::config::SourceConstraints::default();
    assert!(
        !constraints.require_signed_commits,
        "default should be false"
    );
    // require_signed_commits defaults to false — should return Ok(()) without any repo
    let spec = source_spec_named("test");
    let result = mgr.verify_commit_signature(&spec, dir.path(), &constraints, &test_printer());
    assert_eq!(
        result.unwrap(),
        (),
        "expected Ok(()) when signatures not required"
    );
}

#[test]
fn verify_signature_skipped_when_allow_unsigned() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    mgr.set_allow_unsigned(true);
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: true,
        ..Default::default()
    };
    assert!(mgr.allow_unsigned, "allow_unsigned should be set");
    assert!(
        constraints.require_signed_commits,
        "require_signed_commits should be true"
    );
    // Even though require_signed_commits is true, allow_unsigned bypasses it
    let spec = source_spec_named("test");
    let result = mgr.verify_commit_signature(&spec, dir.path(), &constraints, &test_printer());
    assert_eq!(
        result.unwrap(),
        (),
        "expected Ok(()) when allow_unsigned bypasses verification"
    );
}

/// Every path that loads a source hands `load_source` a `Verbosity::Quiet`
/// printer, so a bypass announced with an ordinary `Role::Warn` status is
/// filtered away and the user is never told their own `requireSignedCommits`
/// was not honoured. The capture is taken at Quiet for exactly that reason.
#[test]
fn an_allow_unsigned_bypass_is_announced_even_at_quiet_and_is_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    mgr.set_allow_unsigned(true);
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: true,
        ..Default::default()
    };
    let spec = source_spec_named("bypassed");

    let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Quiet);
    mgr.verify_commit_signature(&spec, dir.path(), &constraints, &printer)
        .expect("allow_unsigned bypasses verification");

    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains("bypassed") && out.contains("--allow-unsigned"),
        "the bypass must reach the user at Quiet, got: {out:?}"
    );

    let remembered = mgr.take_advisories();
    assert_eq!(
        remembered.len(),
        1,
        "a holder caching this composition must be able to re-state the bypass, got: {remembered:?}"
    );
    assert!(
        out.contains(remembered[0].to_string().trim()),
        "the remembered sentence must be the one that was printed, got: {remembered:?}"
    );

    // The restatement carries the channel with it. A daemon tick that reuses a
    // cached composition runs at Quiet, where a Warn status is dropped — so a
    // restatement that picked its own channel would state the bypass once and
    // then let an unchanged machine go silent.
    let (again, again_buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Quiet);
    remembered[0].restate(&again);
    let restated = crate::test_helpers::captured_text(&again_buf);
    assert!(
        restated.contains("--allow-unsigned"),
        "a re-stated bypass must survive Quiet exactly as the first statement did, got: {restated:?}"
    );
}

#[test]
fn verify_signature_fails_on_unsigned_commit() {
    // Create a real git repo with an unsigned commit
    let dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "unsigned commit", &tree, &[])
        .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: true,
        ..Default::default()
    };

    let spec = source_spec_named("test-source");
    let result = mgr.verify_commit_signature(&spec, dir.path(), &constraints, &test_printer());
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not signed"),
        "expected 'not signed' in error, got: {}",
        err_msg
    );
}

#[test]
fn verify_signature_runs_when_only_the_subscriber_demands_it() {
    // The manifest is read from inside the cache, so an attacker who plants the
    // cache writes `requireSignedCommits: false`. The subscription flag is read
    // from the user's own config and still forces the check.
    let dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "unsigned commit", &tree, &[])
        .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: false,
        ..Default::default()
    };
    let mut spec = source_spec_named("planted");
    spec.subscription.require_signed_commits = true;

    let err = mgr
        .verify_commit_signature(&spec, dir.path(), &constraints, &test_printer())
        .expect_err("subscriber demand must force verification of an unsigned HEAD");
    assert!(
        err.to_string().contains("not signed"),
        "expected 'not signed' in error, got: {err}"
    );
}

#[test]
fn verify_signature_still_skipped_when_neither_side_demands_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: false,
        ..Default::default()
    };
    let spec = source_spec_named("quiet");
    assert!(!spec.subscription.require_signed_commits);
    mgr.verify_commit_signature(&spec, dir.path(), &constraints, &test_printer())
        .expect("no demand from either side leaves the repo untouched");
}

#[test]
fn set_allow_unsigned_works() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    assert!(!mgr.allow_unsigned);
    mgr.set_allow_unsigned(true);
    assert!(mgr.allow_unsigned);
}

/// The reporting reader and the enforcing one answer the same question about
/// the same checkout. `head_signature_accepted` exists so `source list` can
/// show a `Signed` column without re-deriving the verdict, and it earns that
/// only by routing through the classifier verification uses: an unsigned HEAD
/// is `Some(false)` (a real answer), a directory git cannot speak for is `None`
/// (no answer), and neither may be confused for the other.
#[test]
fn head_signature_accepted_agrees_with_verification_on_the_same_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| crate::test_helpers::fixture_git(&repo, args);
    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), b"one").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);

    assert_eq!(
        head_signature_accepted("unsigned", &repo),
        Some(false),
        "an unsigned HEAD is an ANSWER, not an absence"
    );
    assert!(
        verify_head_signature("unsigned", &repo).is_err(),
        "the column and the gate must read the same commit the same way"
    );

    let not_a_repo = dir.path().join("plain");
    std::fs::create_dir_all(&not_a_repo).unwrap();
    assert_eq!(
        head_signature_accepted("unreadable", &not_a_repo),
        None,
        "a checkout git cannot speak for is `-`, never `no`"
    );
}

#[test]
fn verify_head_signature_surfaces_git_log_failure_on_non_git_dir() {
    // verify_head_signature non-zero-exit arm (lines 571-579): pass a tempdir
    // that was NEVER `git init`'d → `git log -1 --format=%G?` exits non-zero
    // → SourceError::SignatureVerificationFailed with the "git log failed"
    // message + stderr-trimmed body. Pins the contract: the git
    // error context surfaces, not just a generic "not signed" rejection.
    let tmp = tempfile::tempdir().unwrap();
    let result = verify_head_signature("non-git-source", tmp.path());
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("git log failed") || err_msg.contains("not a git repository"),
        "expected git-log-failed error, got: {}",
        err_msg
    );
}

#[test]
fn verify_head_signature_fails_on_unsigned_repo() {
    // Create a git repo with an unsigned commit using git2 directly
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let repo = git2::Repository::init(&repo_dir).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();

    // Create a file and commit it
    std::fs::write(repo_dir.join("README"), "test\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("README")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "unsigned commit", &tree, &[])
        .unwrap();

    // The public function verify_head_signature should fail on unsigned commits
    let result = verify_head_signature("test-source", &repo_dir);
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not signed") || err_msg.contains("signature"),
        "expected signature-related error, got: {}",
        err_msg
    );
}

#[test]
fn source_profiles_dir_nonexistent_source() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let result = mgr.source_profiles_dir("nonexistent");
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not found"),
        "expected 'not found' error, got: {}",
        err_msg
    );
}

#[test]
fn cached_profiles_dir_derives_path_without_loading() {
    // The offline-scan accessor must yield the deterministic cache-layout path
    // for a source that was NEVER loaded into the in-memory map (unlike
    // source_profiles_dir, which errors NotFound), and never touch the network.
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let path = mgr.cached_profiles_dir("acme-corp");
    assert_eq!(path, dir.path().join("acme-corp").join("profiles"));
}

#[test]
fn source_files_dir_nonexistent_source() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let result = mgr.source_files_dir("nonexistent");
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not found"),
        "expected 'not found' error, got: {}",
        err_msg
    );
}

#[test]
fn normalize_semver_pin_whitespace() {
    assert_eq!(normalize_semver_pin("  ~2  "), "^2.0.0");
    assert_eq!(normalize_semver_pin(" ^3.1 "), "^3.1.0");
}

#[test]
fn normalize_semver_pin_plain_version() {
    // No prefix — passed through as-is
    assert_eq!(normalize_semver_pin("2.1.0"), "2.1.0");
    assert_eq!(normalize_semver_pin(">=1.0.0"), ">=1.0.0");
}

#[test]
fn resolve_ref_exact_tag_name_pin() {
    // An exact tag name that is not a parseable VersionReq resolves verbatim.
    let tags = vec![RemoteTag {
        sha: "aaaaaaa".into(),
        name: "release-2024".into(),
    }];
    let r = resolve_ref_from_tags("s", "release-2024", &tags).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "release-2024".into(),
            version: Version::new(0, 0, 0),
        }
    );
}

#[test]
fn resolve_ref_unknown_tag_name_errors() {
    let tags = vec![RemoteTag {
        sha: "aaaaaaa".into(),
        name: "release-2024".into(),
    }];
    let err = resolve_ref_from_tags("s", "release-9999", &tags).unwrap_err();
    assert!(
        err.to_string().contains("release-9999"),
        "expected pin in error, got: {err}"
    );
}

#[test]
fn resolve_ref_no_tags_gives_no_available_hint() {
    let err = resolve_ref_from_tags("s", "~2", &[]).unwrap_err();
    let msg = err.to_string();
    // Empty tag set must NOT render an "(available tags: )" suffix.
    assert!(
        !msg.contains("available tags"),
        "empty tag set should omit the available hint, got: {msg}"
    );
}

#[test]
fn read_manifest_empty_provides_is_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: empty-source
spec:
  provides:
    profiles: []
  policy: {}
"#,
    )
    .unwrap();

    let result = read_manifest("empty-source", dir.path());
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("provides neither profiles nor modules") || err.contains("EmptyProvides"),
        "expected empty-provides error, got: {err}"
    );
}

#[test]
fn detect_source_manifest_empty_provides_is_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: empty-profiles
spec:
  provides:
    profiles: []
  policy: {}
"#,
    )
    .unwrap();

    // detect_source_manifest delegates to read_manifest which should fail
    let err = detect_source_manifest(dir.path()).unwrap_err();
    assert!(
        err.to_string()
            .contains("provides neither profiles nor modules")
            || err.to_string().contains("EmptyProvides"),
        "expected empty-provides error, got: {err}"
    );
}

#[test]
fn load_source_profile_nonexistent_source() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let result = mgr.load_source_profile("nonexistent", "default");
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "expected 'not found' error, got: {err}"
    );
}

// `default_cache_dir` reads the process-global `CFGD_CACHE_DIR` above the
// `with_test_home_guard` thread-local, so a concurrent setter hands this test
// another test's tempdir.
#[test]
#[serial_test::serial]
fn default_cache_dir_returns_path() {
    // This test may fail in environments without a home directory,
    // but in normal test environments it should work.
    let result = SourceManager::default_cache_dir();
    assert!(result.is_ok());
    let path = result.unwrap();
    assert!(path.to_string_lossy().contains("cfgd"));
    assert!(path.to_string_lossy().contains("sources"));
}

#[test]
fn read_manifest_modules_only_is_accepted() {
    // A source that delivers only module bodies (provides.modules non-empty, no profiles)
    // must be a valid "module library" source — not an error.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: module-library
spec:
  provides:
    profiles: []
    modules: [corp-vpn, corp-certs]
  policy: {}
"#,
    )
    .unwrap();

    let result = read_manifest("module-library", dir.path());
    assert!(
        result.is_ok(),
        "modules-only source must be accepted; got: {}",
        result.unwrap_err()
    );
}

#[test]
fn detect_source_manifest_modules_only_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: module-library
spec:
  provides:
    profiles: []
    modules: [corp-vpn]
  policy: {}
"#,
    )
    .unwrap();

    let result = detect_source_manifest(dir.path());
    assert!(
        result.is_ok(),
        "detect_source_manifest must accept modules-only source"
    );
    assert!(
        result.unwrap().is_some(),
        "modules-only source must be Some"
    );
}

#[test]
fn build_source_spec_defaults() {
    let spec = SourceManager::build_source_spec("test", "https://example.com/config.git", None);
    assert_eq!(spec.origin.branch, "master");
    assert_eq!(spec.origin.url, "https://example.com/config.git");
    assert!(spec.origin.auth.is_none());
    assert!(spec.subscription.profile.is_none());
    // Default sync interval
    assert_eq!(spec.sync.interval, "1h");
    assert!(spec.sync.pin_version.is_none());
}

#[test]
fn subscription_config_from_spec() {
    let spec = crate::config::SourceSpec {
        name: "test".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.com".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: crate::config::SubscriptionSpec {
            profile: Some("backend".into()),
            priority: 500,
            accept_recommended: true,
            opt_in: vec!["extra".into()],
            allow_scripts: false,
            require_signed_commits: false,
            overrides: serde_yaml::Value::Null,
            reject: serde_yaml::Value::Null,
        },
        sync: Default::default(),
    };

    let config = crate::composition::SubscriptionConfig::from_spec(&spec);
    assert!(config.accept_recommended);
    assert_eq!(config.opt_in, vec!["extra".to_string()]);
}

#[test]
fn version_pin_tilde_two_part() {
    // ~2.1 should match 2.1.x but not 2.2.0
    let pin = normalize_semver_pin("~2.1");
    let req = VersionReq::parse(&pin).unwrap();
    assert!(req.matches(&Version::new(2, 1, 0)));
    assert!(req.matches(&Version::new(2, 1, 9)));
    assert!(!req.matches(&Version::new(2, 2, 0)));
}

#[test]
fn version_pin_caret_matches_minor_bumps() {
    let pin = normalize_semver_pin("^3");
    let req = VersionReq::parse(&pin).unwrap();
    assert!(req.matches(&Version::new(3, 0, 0)));
    assert!(req.matches(&Version::new(3, 9, 0)));
    assert!(!req.matches(&Version::new(4, 0, 0)));
}

#[test]
fn load_source_rejects_traversal_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let spec = crate::config::SourceSpec {
        name: "../evil".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.com/config.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };

    let result = mgr.load_source(&spec, &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("invalid source name") || err.contains("traversal"),
        "expected traversal error, got: {err}"
    );
}

#[test]
fn load_source_rejects_dash_leading_url() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let spec = crate::config::SourceSpec {
        name: "evil".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "--upload-pack=touch /tmp/pwned".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };

    let result = mgr.load_source(&spec, &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("must not begin with '-'"),
        "expected dash-leading URL rejection, got: {err}"
    );
}

#[test]
#[serial]
fn load_source_names_a_dash_leading_url_as_injection_even_where_local_origins_are_allowed() {
    use crate::test_helpers::with_test_env_var;
    // A dash-leading origin carries no scheme and no `host:`, so the
    // local-origin guard would happily claim it — and answer an injection
    // attempt with "that is a local path". The dash check runs first, and it
    // runs whether or not local origins are permitted.
    for allow in [Some("1"), None] {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, allow, || {
            let dir = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(dir.path());
            let printer = test_printer();
            let spec = crate::config::SourceSpec {
                name: "evil".into(),
                origin: crate::config::OriginSpec {
                    origin_type: OriginType::Git,
                    url: "--upload-pack=touch /tmp/pwned".into(),
                    branch: "main".into(),
                    auth: None,
                    ssh_strict_host_key_checking: Default::default(),
                },
                subscription: Default::default(),
                sync: Default::default(),
            };
            let err = mgr.load_source(&spec, &printer).unwrap_err().to_string();
            assert!(
                err.contains("must not begin with '-'"),
                "CFGD_ALLOW_LOCAL_SOURCES={allow:?} must not reclassify an injected git \
                 option as a local path, got: {err}"
            );
        });
    }
}

#[test]
fn remove_source_success() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());

    // Create a fake cached source directory on disk
    let source_path = dir.path().join("test-source");
    std::fs::create_dir_all(&source_path).unwrap();
    std::fs::write(source_path.join("marker.txt"), "exists").unwrap();
    assert!(source_path.exists());

    // Manually insert a CachedSource into the manager's internal map
    let cached = CachedSource {
        name: "test-source".to_string(),
        origin_url: "https://example.com/config.git".to_string(),
        origin_branch: "main".to_string(),
        local_path: source_path.clone(),
        manifest: crate::config::ConfigSourceDocument {
            api_version: crate::API_VERSION.into(),
            kind: "ConfigSource".into(),
            metadata: crate::config::ConfigSourceMetadata {
                name: "test-source".into(),
                version: Some("1.0.0".into()),
                description: None,
            },
            spec: crate::config::ConfigSourceSpec {
                provides: Default::default(),
                policy: Default::default(),
            },
        },
        last_commit: None,
        last_fetched: None,
        resolved_ref: None,
        head_signed: None,
    };
    mgr.sources.insert("test-source".to_string(), cached);

    // Verify the source is present
    assert!(mgr.get("test-source").is_some());

    // Remove the source
    mgr.remove_source("test-source", &test_printer())
        .expect("remove_source should succeed for existing cached source");

    // Verify it was removed from the map
    assert!(mgr.get("test-source").is_none());
    assert!(
        mgr.all_sources().is_empty(),
        "sources map should be empty after removal"
    );

    // Verify the directory and its contents were removed from disk
    assert!(!source_path.exists(), "source directory should be deleted");
    assert!(
        !source_path.join("marker.txt").exists(),
        "files within source directory should be deleted"
    );
}

/// Helper: insert a fake CachedSource into a SourceManager for testing
/// methods that operate on already-cached sources.
fn insert_fake_source(mgr: &mut SourceManager, name: &str, local_path: PathBuf) {
    let cached = CachedSource {
        name: name.to_string(),
        origin_url: "https://example.com/config.git".to_string(),
        origin_branch: "main".to_string(),
        local_path,
        manifest: crate::config::ConfigSourceDocument {
            api_version: crate::API_VERSION.into(),
            kind: "ConfigSource".into(),
            metadata: crate::config::ConfigSourceMetadata {
                name: name.into(),
                version: Some("1.0.0".into()),
                description: None,
            },
            spec: crate::config::ConfigSourceSpec {
                provides: Default::default(),
                policy: Default::default(),
            },
        },
        last_commit: None,
        last_fetched: None,
        resolved_ref: None,
        head_signed: None,
    };
    mgr.sources.insert(name.to_string(), cached);
}

#[test]
fn load_source_profile_success() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    std::fs::create_dir_all(source_path.join(PROFILES_DIR)).unwrap();

    // Write a valid profile YAML
    std::fs::write(
        source_path.join(PROFILES_DIR).join("default.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  packages:
    pipx:
      - ripgrep
"#,
    )
    .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    let result = mgr.load_source_profile("my-source", "default");
    assert!(
        result.is_ok(),
        "load_source_profile failed: {:?}",
        result.err()
    );
    let profile = result.unwrap();
    assert_eq!(profile.metadata.name, "default");
}

#[test]
fn load_source_profile_canonical_bundle_form() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    let bundle_dir = source_path.join(PROFILES_DIR).join("default");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("profile.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  packages:
    pipx:
      - ripgrep
"#,
    )
    .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    let result = mgr.load_source_profile("my-source", "default");
    assert!(
        result.is_ok(),
        "canonical-form profile in a source clone must load: {:?}",
        result.err()
    );
    assert_eq!(result.unwrap().metadata.name, "default");
}

#[test]
fn load_source_profile_legacy_yml_extension() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    std::fs::create_dir_all(source_path.join(PROFILES_DIR)).unwrap();
    std::fs::write(
        source_path.join(PROFILES_DIR).join("default.yml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    let result = mgr.load_source_profile("my-source", "default");
    assert!(
        result.is_ok(),
        ".yml legacy profile in a source clone must load: {:?}",
        result.err()
    );
}

#[test]
fn load_source_profile_mixed_forms_both_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    let profiles = source_path.join(PROFILES_DIR);
    std::fs::create_dir_all(profiles.join("alpha")).unwrap();
    std::fs::write(
        profiles.join("alpha").join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: alpha\nspec: {}\n",
    )
    .unwrap();
    std::fs::write(
        profiles.join("beta.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: beta\nspec: {}\n",
    )
    .unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    assert_eq!(
        mgr.load_source_profile("my-source", "alpha")
            .expect("canonical profile in mixed repo")
            .metadata
            .name,
        "alpha"
    );
    assert_eq!(
        mgr.load_source_profile("my-source", "beta")
            .expect("flat profile in mixed repo")
            .metadata
            .name,
        "beta"
    );
}

#[test]
fn load_source_profile_ambiguous_forms_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    let profiles = source_path.join(PROFILES_DIR);
    std::fs::create_dir_all(profiles.join("default")).unwrap();
    let body =
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n";
    std::fs::write(profiles.join("default").join("profile.yaml"), body).unwrap();
    std::fs::write(profiles.join("default.yaml"), body).unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    let err = mgr
        .load_source_profile("my-source", "default")
        .expect_err("coexisting profile forms must fail closed")
        .to_string();
    assert!(
        err.to_lowercase().contains("ambiguous") || err.contains("multiple"),
        "expected ambiguity error, got: {err}"
    );
}

#[test]
fn load_source_profile_missing_profile_file() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-source");
    std::fs::create_dir_all(source_path.join(PROFILES_DIR)).unwrap();
    // No profile file written

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-source", source_path);

    let result = mgr.load_source_profile("my-source", "nonexistent");
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found") || err.contains("ProfileNotFound"),
        "expected profile not found error, got: {err}"
    );
}

#[test]
fn source_profiles_dir_returns_path_for_cached_source() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("src-1");
    std::fs::create_dir_all(&source_path).unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "src-1", source_path.clone());

    let result = mgr.source_profiles_dir("src-1");
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), source_path.join(PROFILES_DIR));
}

#[test]
fn source_files_dir_returns_path_for_cached_source() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("src-1");
    std::fs::create_dir_all(&source_path).unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "src-1", source_path.clone());

    let result = mgr.source_files_dir("src-1");
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), source_path.join("files"));
}

#[test]
fn head_commit_returns_oid_for_valid_repo() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");

    // Use a manually created repo
    let repo = git2::Repository::init(&repo_dir).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(repo_dir.join("file.txt"), "content\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("file.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let oid = repo
        .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
        .unwrap();

    let result = SourceManager::head_commit(&repo_dir);
    assert!(result.is_some());
    assert_eq!(result.unwrap(), oid.to_string());
}

#[test]
fn head_commit_returns_none_for_nonexistent_dir() {
    let result = SourceManager::head_commit(std::path::Path::new("/tmp/no-such-repo-xyz"));
    assert!(result.is_none());
}

#[test]
fn load_sources_fails_when_all_sources_fail() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    // Create specs that point to non-existent repos
    let specs = vec![
        crate::config::SourceSpec {
            name: "bad1".into(),
            origin: crate::config::OriginSpec {
                origin_type: OriginType::Git,
                url: "file:///nonexistent/repo1".into(),
                branch: "main".into(),
                auth: None,
                ssh_strict_host_key_checking: Default::default(),
            },
            subscription: Default::default(),
            sync: Default::default(),
        },
        crate::config::SourceSpec {
            name: "bad2".into(),
            origin: crate::config::OriginSpec {
                origin_type: OriginType::Git,
                url: "file:///nonexistent/repo2".into(),
                branch: "main".into(),
                auth: None,
                ssh_strict_host_key_checking: Default::default(),
            },
            subscription: Default::default(),
            sync: Default::default(),
        },
    ];

    let result = mgr.load_sources(&specs, &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("all sources failed"),
        "expected all sources failed error, got: {err}"
    );
}

#[test]
fn load_sources_succeeds_with_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    // Empty list should succeed and leave no sources loaded
    mgr.load_sources(&[], &printer)
        .expect("load_sources with empty list should succeed");
    assert!(
        mgr.all_sources().is_empty(),
        "no sources should be loaded from empty list"
    );
}

#[test]
fn load_sources_fails_when_required_source_fails() {
    // A `sync.required: true` source that cannot load is fatal even when other
    // sources succeed — fail-closed for security/team baselines.
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let mut required = crate::config::SourceSpec {
        name: "baseline".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "file:///nonexistent/required-repo".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };
    required.sync.required = true;

    let result = mgr.load_sources(&[required], &printer);
    assert!(
        result.is_err(),
        "a failing required source must make load_sources fatal"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("baseline"),
        "fatal error must name the required source, got: {err}"
    );
}

/// An empty local profile (no layers) — the smallest valid input for `compose`.
fn empty_local_profile() -> crate::config::ResolvedProfile {
    crate::config::ResolvedProfile {
        layers: Vec::new(),
        merged: crate::config::MergedProfile::default(),
    }
}

#[test]
fn compose_fails_when_required_source_not_loaded() {
    // The compose chokepoint is the authoritative fail-closed gate: a
    // `required:true` source that never loaded (cache miss / warn-skip on the
    // read path) must make compose fatal, not silently `continue` past it. This
    // covers ALL read paths (diff/status/verify/compliance/checkin) and the
    // daemon reconcile, which compose offline via load_sources_cached.
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let mut required = crate::config::SourceSpec {
        name: "baseline".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.test/baseline.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };
    required.sync.required = true;

    let local = empty_local_profile();
    let err = mgr
        .compose(
            &[required],
            &local,
            crate::composition::ConstraintMode::Enforce,
        )
        .expect_err("a required source absent from the loaded set must make compose fatal");
    assert!(
        matches!(
            err,
            crate::errors::CfgdError::Composition(ref e)
                if matches!(**e, crate::errors::CompositionError::RequiredSourceUnavailable { .. })
        ),
        "expected RequiredSourceUnavailable, got: {err}"
    );
    assert!(
        err.to_string().contains("baseline"),
        "fatal error must name the required source, got: {err}"
    );
    // It must map to the ConfigInvalid exit family (resolved config can't build).
    assert_eq!(
        crate::exit::exit_code_for_error(&err),
        crate::exit::ExitCode::ConfigInvalid,
        "a required-source-unavailable error must exit ConfigInvalid"
    );
}

#[test]
fn compose_succeeds_when_non_required_source_not_loaded() {
    // A non-required source absent from the loaded set is benign — compose
    // returns the local profile unchanged (today's best-effort read behaviour).
    let dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(dir.path());

    let optional = crate::config::SourceSpec {
        name: "optional".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.test/optional.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(), // required defaults to false
    };

    let local = empty_local_profile();
    mgr.compose(
        &[optional],
        &local,
        crate::composition::ConstraintMode::Enforce,
    )
    .expect("a non-required absent source must not make compose fatal");
}

#[test]
fn git_clone_with_fallback_local_repo() {
    let dir = tempfile::tempdir().unwrap();
    let origin_path = dir.path().join("origin");

    // Create a bare repo as the origin
    let repo = git2::Repository::init(&origin_path).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(origin_path.join("file.txt"), "hello\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("file.txt")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
        .unwrap();

    let clone_path = dir.path().join("clone");
    let printer = test_printer();
    git_clone_with_fallback(&origin_path.display().to_string(), &clone_path, &printer)
        .expect("clone of local repo should succeed");

    // Verify the cloned file exists with the correct content
    assert!(
        clone_path.join("file.txt").exists(),
        "cloned file should exist"
    );
    // Git for Windows checks out under core.autocrlf=true, so the clone's
    // line endings are the cloning user's git config.
    let content = crate::normalize_line_endings(
        &std::fs::read_to_string(clone_path.join("file.txt")).unwrap(),
    )
    .into_owned();
    assert_eq!(
        content, "hello\n",
        "cloned file should have original content"
    );

    // Verify it is a valid git repo
    assert!(
        clone_path.join(".git").exists(),
        "cloned directory should be a git repo"
    );
}

#[test]
fn git_clone_with_fallback_invalid_url() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("clone");
    std::fs::create_dir_all(&target).unwrap();

    let printer = test_printer();
    let err =
        git_clone_with_fallback("file:///nonexistent/path/repo", &target, &printer).unwrap_err();
    assert!(
        err.contains("Failed to clone") || err.contains("nonexistent"),
        "expected clone failure message, got: {err}"
    );
}

/// A wait whose failure is also RETURNED retires its bar silently.
///
/// The three clone/fetch bars in this module settle a `Fail` line for an error
/// they hand straight back to the caller, and every receiver words it: `source
/// add` printed the library's line, then its own title, then the same failure
/// again. `Role::Fail` survives `Verbosity::Quiet`, so no sink the caller picks
/// can suppress the first copy — the bar has to stay quiet itself.
#[test]
fn a_clone_that_returns_its_failure_settles_no_line_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("clone");
    std::fs::create_dir_all(&target).unwrap();

    let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
    let err =
        git_clone_with_fallback("file:///nonexistent/path/repo", &target, &printer).unwrap_err();
    assert!(!err.is_empty(), "the failure must reach the caller");
    let out = crate::test_helpers::captured_text(&buf);
    // The positive half keeps the negative one from passing on an empty
    // capture: the wait really did run and really did narrate.
    assert!(
        out.contains("Cloning file:///nonexistent/path/repo"),
        "the clone must announce the wait it is, got: {out:?}"
    );
    assert!(
        !out.contains("Failed to clone file:///nonexistent/path/repo (libgit2)"),
        "the caller words this failure, so the bar behind it settles no line of \
         its own, got: {out:?}"
    );
}

#[test]
fn git_clone_with_fallback_refuses_a_populated_destination_without_deleting_it() {
    // The cleanup between the CLI and libgit2 attempts is an unconditional
    // remove_dir_all. Cloning into a populated destination CANNOT succeed, so
    // the only thing the attempt could ever accomplish there is deleting the
    // content that made it fail — `cfgd init --from <repo>` re-run against an
    // already-initialized config dir wiped cfgd.yaml, profiles/, and files/.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("existing-config");
    std::fs::create_dir_all(target.join("profiles")).unwrap();
    let keeper = target.join("cfgd.yaml");
    let body = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: mine\nspec: {}\n";
    std::fs::write(&keeper, body).unwrap();

    let printer = test_printer();
    let err =
        git_clone_with_fallback("file:///nonexistent/path/repo", &target, &printer).unwrap_err();

    assert!(
        err.contains("not empty"),
        "refusal must name the non-empty destination as the cause, got: {err}"
    );
    // eol-exact-ok: the test wrote this file itself; the refused clone checked nothing out
    assert_eq!(
        std::fs::read_to_string(&keeper).unwrap(),
        body,
        "the pre-existing config must survive the refused clone byte-for-byte"
    );
    assert!(
        target.join("profiles").is_dir(),
        "sibling content of the destination must survive too"
    );
}

#[test]
fn remove_source_cleans_up_directory() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("removable");
    std::fs::create_dir_all(&source_path).unwrap();
    std::fs::write(source_path.join("data.txt"), "test").unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "removable", source_path.clone());

    // Pre-conditions: source exists on disk and in cache
    assert!(
        source_path.exists(),
        "source directory should exist before removal"
    );
    assert!(
        source_path.join("data.txt").exists(),
        "data file should exist before removal"
    );
    assert!(
        mgr.get("removable").is_some(),
        "source should be in cache before removal"
    );

    mgr.remove_source("removable", &test_printer())
        .expect("remove_source should succeed for existing cached source");

    // Post-conditions: both directory and cache entry are gone
    assert!(
        !source_path.exists(),
        "source directory should be deleted after removal"
    );
    assert!(
        mgr.get("removable").is_none(),
        "source should be removed from cache"
    );
    assert!(
        mgr.all_sources().is_empty(),
        "sources map should be empty after removal"
    );
}

#[test]
fn all_sources_returns_cached() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());

    let path1 = dir.path().join("src-a");
    let path2 = dir.path().join("src-b");
    std::fs::create_dir_all(&path1).unwrap();
    std::fs::create_dir_all(&path2).unwrap();

    insert_fake_source(&mut mgr, "src-a", path1);
    insert_fake_source(&mut mgr, "src-b", path2);

    let all = mgr.all_sources();
    assert_eq!(all.len(), 2);
    assert!(all.contains_key("src-a"));
    assert!(all.contains_key("src-b"));
}

// ─── build_source_spec — field verification ──────────────────

#[test]
fn build_source_spec_ssh_url() {
    let spec = SourceManager::build_source_spec("corp", "git@gitlab.com:corp/config.git", None);
    assert_eq!(spec.name, "corp");
    assert_eq!(spec.origin.url, "git@gitlab.com:corp/config.git");
    assert_eq!(spec.origin.branch, "master");
    assert!(matches!(spec.origin.origin_type, OriginType::Git));
    assert!(spec.origin.auth.is_none());
    assert!(spec.subscription.profile.is_none());
    assert!(!spec.subscription.accept_recommended);
    assert!(spec.subscription.opt_in.is_empty());
    assert!(!spec.sync.auto_apply);
    assert!(spec.sync.pin_version.is_none());
}

#[test]
fn build_source_spec_with_profile_sets_subscription() {
    let spec = SourceManager::build_source_spec(
        "team",
        "https://github.com/team/dotfiles.git",
        Some("devops"),
    );
    assert_eq!(spec.subscription.profile.as_deref(), Some("devops"));
    assert_eq!(spec.subscription.priority, 500);
    assert_eq!(spec.sync.interval, "1h");
}

#[test]
fn build_source_spec_preserves_url_verbatim() {
    let url = "ssh://git@internal.host:2222/repo.git";
    let spec = SourceManager::build_source_spec("internal", url, None);
    assert_eq!(spec.origin.url, url);
}

// ─── parse_manifest — profile_details support ────────────────

#[test]
fn parse_manifest_with_profile_details() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: detailed-source
  version: "2.0.0"
  description: "A source with profile details"
spec:
  provides:
    profiles: []
    profileDetails:
      - name: backend
        description: "Backend developer profile"
        inherits:
          - base
      - name: frontend
        description: "Frontend developer profile"
    modules:
      - docker
      - kubernetes
  policy: {}
"#,
    )
    .unwrap();

    let mgr = SourceManager::new(dir.path());
    let manifest = mgr.parse_manifest("detailed", dir.path()).unwrap();
    assert_eq!(manifest.metadata.name, "detailed-source");
    assert_eq!(manifest.metadata.version.as_deref(), Some("2.0.0"));
    assert_eq!(
        manifest.metadata.description.as_deref(),
        Some("A source with profile details")
    );
    assert_eq!(manifest.spec.provides.profile_details.len(), 2);
    assert_eq!(manifest.spec.provides.profile_details[0].name, "backend");
    assert_eq!(
        manifest.spec.provides.profile_details[0]
            .description
            .as_deref(),
        Some("Backend developer profile")
    );
    assert_eq!(
        manifest.spec.provides.profile_details[0].inherits,
        vec!["base"]
    );
    assert_eq!(manifest.spec.provides.profile_details[1].name, "frontend");
    assert_eq!(manifest.spec.provides.modules, vec!["docker", "kubernetes"]);
}

#[test]
fn parse_manifest_with_platform_profiles() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: platform-source
spec:
  provides:
    profiles:
      - base
    platformProfiles:
      macos: macos-base
      linux: linux-base
  policy: {}
"#,
    )
    .unwrap();

    let mgr = SourceManager::new(dir.path());
    let manifest = mgr.parse_manifest("plat", dir.path()).unwrap();
    assert_eq!(
        manifest.spec.provides.platform_profiles.get("macos"),
        Some(&"macos-base".to_string())
    );
    assert_eq!(
        manifest.spec.provides.platform_profiles.get("linux"),
        Some(&"linux-base".to_string())
    );
}

// ─── ConfigSourceDocument serialization roundtrip ─────────────

#[test]
fn config_source_document_serde_roundtrip() {
    let doc = ConfigSourceDocument {
        api_version: crate::API_VERSION.into(),
        kind: "ConfigSource".into(),
        metadata: crate::config::ConfigSourceMetadata {
            name: "roundtrip-test".into(),
            version: Some("1.2.3".into()),
            description: Some("Test description".into()),
        },
        spec: crate::config::ConfigSourceSpec {
            provides: crate::config::ConfigSourceProvides {
                profiles: vec!["base".into(), "dev".into()],
                profile_details: vec![crate::config::ConfigSourceProfileEntry {
                    name: "base".into(),
                    description: Some("Base profile".into()),
                    path: None,
                    inherits: vec![],
                }],
                platform_profiles: {
                    let mut m = HashMap::new();
                    m.insert("macos".into(), "macos-base".into());
                    m
                },
                modules: vec!["git".into()],
            },
            policy: Default::default(),
        },
    };

    let yaml = serde_yaml::to_string(&doc).expect("serialize should succeed");
    let parsed: ConfigSourceDocument =
        serde_yaml::from_str(&yaml).expect("deserialize should succeed");

    assert_eq!(parsed.metadata.name, "roundtrip-test");
    assert_eq!(parsed.metadata.version.as_deref(), Some("1.2.3"));
    assert_eq!(
        parsed.metadata.description.as_deref(),
        Some("Test description")
    );
    assert_eq!(parsed.spec.provides.profiles, vec!["base", "dev"]);
    assert_eq!(parsed.spec.provides.profile_details.len(), 1);
    assert_eq!(parsed.spec.provides.profile_details[0].name, "base");
    assert_eq!(
        parsed
            .spec
            .provides
            .platform_profiles
            .get("macos")
            .map(String::as_str),
        Some("macos-base")
    );
    assert_eq!(parsed.spec.provides.modules, vec!["git"]);
}

#[test]
fn config_source_document_deserialize_minimal() {
    let yaml = r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: minimal
spec:
  provides:
    profiles:
      - default
"#;
    let doc: ConfigSourceDocument =
        serde_yaml::from_str(yaml).expect("minimal manifest should parse");
    assert_eq!(doc.metadata.name, "minimal");
    assert!(doc.metadata.version.is_none());
    assert!(doc.metadata.description.is_none());
    assert_eq!(doc.spec.provides.profiles, vec!["default"]);
    assert!(doc.spec.provides.profile_details.is_empty());
    assert!(doc.spec.provides.platform_profiles.is_empty());
    assert!(doc.spec.provides.modules.is_empty());
    // Policy defaults
    assert!(!doc.spec.policy.constraints.require_signed_commits);
}

// ─── read_manifest — additional edge cases ───────────────────

#[test]
fn read_manifest_unreadable_yaml_content() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        "this is not yaml at all: [[[",
    )
    .unwrap();

    let err = read_manifest("bad-yaml", dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("bad-yaml") || msg.contains("invalid") || msg.contains("ConfigSource"),
        "expected manifest parse error mentioning the source name, got: {msg}"
    );
}

#[test]
fn read_manifest_wrong_kind_in_yaml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: wrong-kind
spec: {}
"#,
    )
    .unwrap();

    // parse_config_source validates the kind field — this should fail
    let result = read_manifest("wrong-kind", dir.path());
    assert!(
        result.is_err(),
        "wrong kind should be rejected by parse_config_source"
    );
}

#[test]
fn parse_manifest_with_policy_constraints() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: constrained-source
spec:
  provides:
    profiles:
      - secure
  policy:
    constraints:
      requireSignedCommits: true
      noScripts: true
      noSecretsRead: false
      allowSystemChanges: true
"#,
    )
    .unwrap();

    let mgr = SourceManager::new(dir.path());
    let manifest = mgr.parse_manifest("constrained", dir.path()).unwrap();
    assert!(manifest.spec.policy.constraints.require_signed_commits);
    assert!(manifest.spec.policy.constraints.no_scripts);
    assert!(!manifest.spec.policy.constraints.no_secrets_read);
    assert!(manifest.spec.policy.constraints.allow_system_changes);
}

// ─── CachedSource field verification ─────────────────────────

#[test]
fn cached_source_fields_via_get() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("my-src");
    std::fs::create_dir_all(&source_path).unwrap();

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "my-src", source_path.clone());

    let cached = mgr.get("my-src").expect("source should be cached");
    assert_eq!(cached.name, "my-src");
    assert_eq!(cached.origin_url, "https://example.com/config.git");
    assert_eq!(cached.origin_branch, "main");
    assert_eq!(cached.local_path, source_path);
    assert_eq!(cached.manifest.kind, "ConfigSource");
    assert!(cached.last_commit.is_none());
    assert!(cached.last_fetched.is_none());
}

// ─── normalize_semver_pin — more edge cases ──────────────────

#[test]
fn normalize_semver_pin_tilde_three_part() {
    // Full three-part tilde passed through unchanged
    assert_eq!(normalize_semver_pin("~1.2.3"), "~1.2.3");
}

#[test]
fn normalize_semver_pin_caret_three_part() {
    assert_eq!(normalize_semver_pin("^0.1.2"), "^0.1.2");
}

#[test]
fn normalize_semver_pin_comparison_operators() {
    // Operators other than ~ and ^ are passed through
    assert_eq!(normalize_semver_pin(">1.0.0"), ">1.0.0");
    assert_eq!(normalize_semver_pin("<=2.0.0"), "<=2.0.0");
    assert_eq!(normalize_semver_pin(">=1.5.0, <2.0.0"), ">=1.5.0, <2.0.0");
}

#[test]
fn normalize_semver_pin_wildcard() {
    assert_eq!(normalize_semver_pin("*"), "*");
}

// ─── SourceSpec serialization ────────────────────────────────

#[test]
fn source_spec_serde_roundtrip() {
    let spec = SourceManager::build_source_spec(
        "my-source",
        "https://github.com/org/config.git",
        Some("engineering"),
    );
    let yaml = serde_yaml::to_string(&spec).expect("serialize should succeed");
    let parsed: crate::config::SourceSpec =
        serde_yaml::from_str(&yaml).expect("deserialize should succeed");

    assert_eq!(parsed.name, "my-source");
    assert_eq!(parsed.origin.url, "https://github.com/org/config.git");
    assert_eq!(parsed.origin.branch, "master");
    assert_eq!(parsed.subscription.profile.as_deref(), Some("engineering"));
    assert_eq!(parsed.subscription.priority, 500);
    assert_eq!(parsed.sync.interval, "1h");
    assert!(!parsed.sync.auto_apply);
}

// ─── detect_source_manifest — with profile_details ───────────

#[test]
fn detect_source_manifest_with_profile_details_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SOURCE_MANIFEST_FILE),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: ConfigSource
metadata:
  name: details-only
spec:
  provides:
    profiles: []
    profileDetails:
      - name: dev
        description: "Developer profile"
  policy: {}
"#,
    )
    .unwrap();

    let result = detect_source_manifest(dir.path()).unwrap();
    assert!(
        result.is_some(),
        "should accept profile_details as valid profiles"
    );
    let doc = result.unwrap();
    assert_eq!(doc.metadata.name, "details-only");
    assert_eq!(doc.spec.provides.profile_details.len(), 1);
}

// --- load_source: local file URL rejection ---

// `#[serial]` here so these run sequentially with `local_source_fixture`
// tests below; the fixture mutates `CFGD_ALLOW_LOCAL_SOURCES` process-wide
// and would otherwise race with the rejection assertions.
#[test]
#[serial]
fn load_source_rejects_file_url() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let spec = crate::config::SourceSpec {
        name: "local-bad".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "file:///etc/shadow".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };

    let result = mgr.load_source(&spec, &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("local file://") || err.contains("not allowed"),
        "expected file:// rejection, got: {err}"
    );
}

#[test]
#[serial]
fn load_source_rejects_absolute_path_url() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let spec = crate::config::SourceSpec {
        name: "abs-bad".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "/tmp/local-repo".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };

    let result = mgr.load_source(&spec, &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not allowed") || err.contains("absolute path"),
        "expected absolute path rejection, got: {err}"
    );
}

#[test]
#[serial]
fn load_source_rejects_file_url_case_insensitive() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    let printer = test_printer();

    let spec = crate::config::SourceSpec {
        name: "case-bad".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "FILE:///etc/passwd".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };

    let result = mgr.load_source(&spec, &printer);
    assert!(result.is_err(), "FILE:// should also be rejected");
}

// --- remove_source: already-deleted directory ---

#[test]
fn remove_source_missing_directory_still_removes_cache_entry() {
    let dir = tempfile::tempdir().unwrap();
    let missing_path = dir.path().join("already-gone");
    // Do NOT create the directory — simulate it being deleted externally

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "already-gone", missing_path.clone());

    // Should succeed even though directory doesn't exist
    mgr.remove_source("already-gone", &test_printer())
        .expect("remove should succeed when directory is already gone");
    assert!(mgr.get("already-gone").is_none());
}

// --- resolve_ref_from_tags: exact tag resolution ---

#[test]
fn resolve_ref_exact_tag_match_via_range() {
    // =1.2.3 is a VersionReq matching exactly the v1.2.3 tag.
    let tags = vec![
        RemoteTag {
            sha: "aaaaaaa".into(),
            name: "v1.2.3".into(),
        },
        RemoteTag {
            sha: "bbbbbbb".into(),
            name: "v2.0.0".into(),
        },
    ];
    let r = resolve_ref_from_tags("test", "=1.2.3", &tags).unwrap();
    assert_eq!(
        r,
        ResolvedRef::Tag {
            tag: "v1.2.3".into(),
            version: Version::new(1, 2, 3),
        }
    );
}

#[test]
fn resolve_ref_exact_range_no_match_errors() {
    let tags = vec![RemoteTag {
        sha: "aaaaaaa".into(),
        name: "v1.2.3".into(),
    }];
    let result = resolve_ref_from_tags("test", "=2.0.0", &tags);
    assert!(result.is_err());
}

// --- verify_commit_signature: constraints control ---

#[test]
fn verify_signature_required_but_allow_unsigned_skips() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());
    mgr.set_allow_unsigned(true);

    let constraints = crate::config::SourceConstraints {
        require_signed_commits: true,
        ..Default::default()
    };

    // Even though require_signed_commits is true, allow_unsigned bypasses it
    // This should succeed without even checking the repo
    let spec = source_spec_named("test");
    let result = mgr.verify_commit_signature(&spec, dir.path(), &constraints, &test_printer());
    assert!(result.is_ok());
}

// --- head_commit: empty repo ---

#[test]
fn head_commit_empty_repo_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("empty-repo");
    git2::Repository::init(&repo_dir).unwrap();
    // No commits yet
    let result = SourceManager::head_commit(&repo_dir);
    assert!(
        result.is_none(),
        "empty repo with no commits should return None"
    );
}

// --- SourceManager: multiple operations ---

#[test]
fn source_manager_get_and_all_sources_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(dir.path());

    assert!(mgr.all_sources().is_empty());
    assert!(mgr.get("nonexistent").is_none());

    let path = dir.path().join("src");
    std::fs::create_dir_all(&path).unwrap();
    insert_fake_source(&mut mgr, "src", path);

    assert_eq!(mgr.all_sources().len(), 1);
    assert!(mgr.get("src").is_some());
    assert!(mgr.get("other").is_none());
}

// --- load_source_profile: missing profile file variant ---

#[test]
fn load_source_profile_no_profiles_directory() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("src-no-profiles");
    std::fs::create_dir_all(&source_path).unwrap();
    // Don't create the profiles subdirectory

    let mut mgr = SourceManager::new(dir.path());
    insert_fake_source(&mut mgr, "src-no-profiles", source_path);

    let result = mgr.load_source_profile("src-no-profiles", "default");
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found") || err.contains("ProfileNotFound"),
        "expected profile not found error, got: {err}"
    );
}

// ============================================================================
// classify_signature_status — all `git log --format=%G?` status codes
//
// This helper was carved out of verify_head_signature so each branch of the
// status-code → Result mapping is reachable from a unit test without needing
// a real GPG/SSH-signed commit. The accepted set {G, U} is critical: cfgd's
// security policy treats valid signatures with unknown trust ("U") as
// acceptable, so a regression here would either over-reject (breaks new-key
// onboarding) or under-reject (silent compromise).
// ============================================================================

#[test]
#[serial]
fn verify_head_signature_with_no_git_on_path_returns_clear_error() {
    use crate::test_helpers::EnvVarGuard;
    // Empty PATH → command_available("git") returns false → verify_head_signature
    // short-circuits with the "git CLI is required" error. Marked
    // #[serial] to avoid racing with parallel tests that shell out to git.
    // Declared before the PATH override so it drops last, bracketing the whole
    // empty-PATH window against concurrent script-interpreter spawns.
    let _spawn_excl = crate::test_helpers::path_env_mutation_guard();
    // Emptying PATH is not on its own enough to make git unresolvable: the
    // bootstrapped-dir registry is searched after PATH, and it holds whatever a
    // fixture registered earlier in this binary.
    let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _path = EnvVarGuard::set("PATH", "");
    let dir = tempfile::tempdir().unwrap();
    let err = super::verify_head_signature("nogit", dir.path())
        .expect_err("no git on PATH must surface a require-git error");
    let msg = err.to_string();
    assert!(
        msg.contains("git CLI is required") || msg.contains("not available"),
        "no-git error must call out git: {msg}"
    );
}

/// The success line is new output on every composing command (`apply`, `plan`,
/// `status`, `diff`, `backup`) whenever `requireSignedCommits` is set, so both
/// halves of its contract are pinned: an ordinary `Role::Ok` status, present at
/// Normal and correctly dropped at Quiet, where a read path composes.
///
/// The good signature comes from a `git` shim on PATH answering
/// `log --format=%G?` with `G`. A real GPG-signed fixture commit would make the
/// test depend on a gpg keyring on the host rather than on cfgd.
#[cfg(unix)]
#[test]
#[serial]
fn a_verified_signature_is_reported_at_normal_and_dropped_at_quiet() {
    use crate::test_helpers::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;

    // Declared before the PATH override so it drops last, bracketing the whole
    // window against concurrent spawns.
    let _spawn_excl = crate::test_helpers::path_env_mutation_guard();
    // The bootstrapped-dir registry is searched after PATH and holds whatever a
    // fixture registered earlier in this binary.
    let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let bin = tempfile::tempdir().unwrap();
    let shim = bin.path().join("git");
    std::fs::write(&shim, "#!/bin/sh\nprintf 'G'\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _path = EnvVarGuard::set("PATH", &bin.path().display().to_string());

    let dir = tempfile::tempdir().unwrap();
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: true,
        ..Default::default()
    };
    let spec = source_spec_named("signed");

    let mut mgr = SourceManager::new(dir.path());
    let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
    mgr.verify_commit_signature(&spec, dir.path(), &constraints, &printer)
        .expect("the shim reports a good signature");
    let normal = crate::test_helpers::captured_text(&buf);
    assert!(
        normal.contains("signed") && normal.contains("signature verified"),
        "a check the user asked for must say it ran, got: {normal:?}"
    );

    let mut quiet_mgr = SourceManager::new(dir.path());
    let (quiet, quiet_buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Quiet);
    quiet_mgr
        .verify_commit_signature(&spec, dir.path(), &constraints, &quiet)
        .expect("the shim reports a good signature");
    assert_eq!(
        crate::test_helpers::captured_text(&quiet_buf),
        "",
        "an expected success is an ordinary status, so a read path composing at \
         Quiet must stay silent"
    );
}

#[test]
fn classify_signature_status_good_is_ok() {
    super::classify_signature_status("src", "G").unwrap();
}

#[test]
fn classify_signature_status_unknown_trust_is_ok() {
    // U = good signature but key not trusted yet. Accepted per cfgd policy.
    super::classify_signature_status("src", "U").unwrap();
}

#[test]
fn classify_signature_status_no_signature_errors_with_not_signed() {
    let err = super::classify_signature_status("src", "N").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not signed"),
        "expected 'not signed' message for N, got: {msg}"
    );
}

#[test]
fn classify_signature_status_bad_signature_errors_with_invalid() {
    let err = super::classify_signature_status("src", "B").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("bad") || msg.contains("invalid"),
        "expected bad/invalid message for B, got: {msg}"
    );
}

#[test]
fn classify_signature_status_unverifiable_errors_with_signing_key_hint() {
    let err = super::classify_signature_status("src", "E").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("signing key") || msg.contains("cannot be checked"),
        "expected 'signing key/cannot be checked' message for E, got: {msg}"
    );
}

#[test]
fn classify_signature_status_expired_signature_errors_with_expired() {
    // X = signature has expired
    let err = super::classify_signature_status("src", "X").unwrap_err();
    assert!(err.to_string().contains("expired"));
}

#[test]
fn classify_signature_status_expired_key_errors_with_expired() {
    // Y = signing key has expired
    let err = super::classify_signature_status("src", "Y").unwrap_err();
    assert!(err.to_string().contains("expired"));
}

#[test]
fn classify_signature_status_revoked_key_errors_with_revoked() {
    let err = super::classify_signature_status("src", "R").unwrap_err();
    assert!(err.to_string().contains("revoked"));
}

#[test]
fn classify_signature_status_unexpected_code_includes_raw_code_in_message() {
    // The catch-all branch must surface the raw status code so users can
    // file a useful bug report when git changes its status taxonomy.
    let err = super::classify_signature_status("src", "Z").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("'Z'") || msg.contains("unexpected"),
        "catch-all error must surface raw code or 'unexpected' hint, got: {msg}"
    );
}

#[test]
fn classify_signature_status_propagates_source_name_into_error() {
    // The source name must appear in the error path so the operator log
    // / CLI message tells the user which source failed verification.
    let err = super::classify_signature_status("my-source-XYZ", "N").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("my-source-XYZ"),
        "expected source name in error, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// SourceManager end-to-end via a local bare repo (file:// URL).
//
// `CFGD_ALLOW_LOCAL_SOURCES=1` flips the file:// safety check off so tests
// can stand up an init_bare upstream, commit a cfgd-source.yaml manifest,
// and exercise clone_source / fetch_source / parse_manifest /
// verify_commit_signature end-to-end without the network.
// ---------------------------------------------------------------------------

mod local_source_fixture {
    use super::*;
    use crate::config::{
        OriginSpec, OriginType, SourceSyncSpec, SshHostKeyPolicy, SubscriptionSpec,
    };
    use crate::test_helpers::with_test_env_var;

    /// Build a bare upstream populated with a `cfgd-source.yaml` manifest.
    /// Returns the bare repo path. The manifest declares the source name
    /// and (optionally) a version + a profile list so callers can drive
    /// the pin-check + profile-selection arms.
    fn make_bare_with_manifest(
        tmp: &tempfile::TempDir,
        name: &str,
        version: Option<&str>,
        profiles: &[&str],
    ) -> std::path::PathBuf {
        let bare = tmp.path().join(format!("{}-bare.git", name));
        let _ = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp.path().join(format!("{}-src", name));
        let src_repo = git2::Repository::init(&src).unwrap();
        let mut manifest = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: {}\n",
            name
        );
        if let Some(v) = version {
            manifest.push_str(&format!("  version: {}\n", v));
        }
        manifest.push_str("spec:\n  provides:\n    profiles:\n");
        // ConfigSource manifest must declare at least one profile — fall back
        // to a synthetic "default" if the caller didn't specify any.
        if profiles.is_empty() {
            manifest.push_str("      - default\n");
        } else {
            for p in profiles {
                manifest.push_str(&format!("      - {}\n", p));
            }
        }
        std::fs::write(src.join("cfgd-source.yaml"), &manifest).unwrap();

        let mut index = src_repo.index().unwrap();
        index
            .add_path(std::path::Path::new("cfgd-source.yaml"))
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial manifest", &tree, &[])
            .unwrap();
        drop(tree);

        let bare_url = crate::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();
        bare
    }

    fn build_spec(name: &str, url: &str, branch: &str) -> SourceSpec {
        SourceSpec {
            name: name.to_string(),
            origin: OriginSpec {
                origin_type: OriginType::Git,
                url: url.to_string(),
                branch: branch.to_string(),
                auth: None,
                ssh_strict_host_key_checking: SshHostKeyPolicy::No,
            },
            subscription: SubscriptionSpec::default(),
            sync: SourceSyncSpec::default(),
        }
    }

    /// Probe the branch name of a freshly-init-bare repo (master vs main).
    fn detect_branch(bare: &std::path::Path) -> String {
        let repo = git2::Repository::open(bare).unwrap();
        let refs = repo.references().unwrap();
        for r in refs.flatten() {
            if let Ok(n) = r.name()
                && let Some(stripped) = n.strip_prefix("refs/heads/")
            {
                return stripped.to_string();
            }
        }
        "master".to_string()
    }

    /// Build a bare upstream whose history carries one commit per supplied tag,
    /// each tagged with that name. Returns `(bare_path, [(tag, commit_oid)])`.
    /// The committed `cfgd-source.yaml` declares a single `default` profile so
    /// `load_source` accepts the manifest regardless of which tag is checked out.
    fn make_bare_with_tags(
        tmp: &tempfile::TempDir,
        name: &str,
        tags: &[&str],
    ) -> (std::path::PathBuf, Vec<(String, String)>) {
        let bare = tmp.path().join(format!("{}-bare.git", name));
        git2::Repository::init_bare(&bare).unwrap();

        let src = tmp.path().join(format!("{}-src", name));
        let src_repo = git2::Repository::init(&src).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let manifest = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: {}\nspec:\n  provides:\n    profiles:\n      - default\n",
            name
        );
        std::fs::write(src.join("cfgd-source.yaml"), &manifest).unwrap();

        let mut tag_oids: Vec<(String, String)> = Vec::new();
        let mut parent: Option<git2::Oid> = None;
        for tag in tags {
            std::fs::write(src.join("VERSION"), format!("{tag}\n")).unwrap();
            let mut index = src_repo.index().unwrap();
            index
                .add_path(std::path::Path::new("cfgd-source.yaml"))
                .unwrap();
            index.add_path(std::path::Path::new("VERSION")).unwrap();
            index.write().unwrap();
            let tree_id = index.write_tree().unwrap();
            let tree = src_repo.find_tree(tree_id).unwrap();
            let parents: Vec<git2::Commit> = parent
                .map(|p| vec![src_repo.find_commit(p).unwrap()])
                .unwrap_or_default();
            let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
            let commit_oid = src_repo
                .commit(
                    Some("HEAD"),
                    &sig,
                    &sig,
                    &format!("release {tag}"),
                    &tree,
                    &parent_refs,
                )
                .unwrap();
            drop(tree);
            let commit_obj = src_repo.find_object(commit_oid, None).unwrap();
            // Lightweight tag — its target is the commit oid directly, which is
            // what HEAD resolves to after a detached checkout.
            src_repo.tag_lightweight(tag, &commit_obj, false).unwrap();
            tag_oids.push((tag.to_string(), commit_oid.to_string()));
            parent = Some(commit_oid);
        }

        let bare_url = crate::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        // libgit2 push needs explicit per-tag refspecs (no `refs/tags/*` glob).
        let mut refspecs: Vec<String> = vec![format!("refs/heads/{branch}:refs/heads/{branch}")];
        for tag in tags {
            refspecs.push(format!("refs/tags/{tag}:refs/tags/{tag}"));
        }
        let refspec_refs: Vec<&str> = refspecs.iter().map(String::as_str).collect();
        remote.push(&refspec_refs, None).unwrap();
        (bare, tag_oids)
    }

    /// HEAD commit oid of a checked-out source under the cache dir.
    fn head_oid(cache_dir: &std::path::Path, name: &str) -> String {
        let repo = git2::Repository::open(cache_dir.join(name)).unwrap();
        repo.head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id()
            .to_string()
    }

    /// Add one empty commit on top of `branch` in a bare upstream, so a load
    /// that follows has something new to fast-forward onto. Returns its oid.
    fn append_commit_to_bare(bare: &std::path::Path, branch: &str, message: &str) -> String {
        let repo = git2::Repository::open(bare).unwrap();
        let refname = format!("refs/heads/{branch}");
        let parent = repo
            .find_reference(&refname)
            .unwrap()
            .peel_to_commit()
            .unwrap();
        let tree = parent.tree().unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        repo.commit(Some(&refname), &sig, &sig, message, &tree, &[&parent])
            .unwrap()
            .to_string()
    }

    /// Verify-then-publish, refusal arm. The fetch moves the working checkout
    /// before the head it landed on can be judged, so a refusal has to put the
    /// last accepted commit back. Left published, one refused fetch strands the
    /// cache on the commit it rejected — and the read path verifies the cached
    /// head too, so every later `status` / `diff` / `plan` fails on it and
    /// `cfgd sync`, which composes from the cache before it fetches, can never
    /// replace it however many signed commits land upstream.
    #[test]
    #[serial]
    fn a_refused_fetch_keeps_the_previously_accepted_checkout() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "trust-keep", None, &[]);
            let branch = detect_branch(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let mut spec = build_spec("trust-keep", &crate::test_helpers::file_url(&bare), &branch);

            // Accepted while neither side demanded a signature.
            mgr.load_source(&spec, &test_printer()).unwrap();
            let accepted = head_oid(&cache_dir, "trust-keep");

            // The subscriber starts demanding one, and an unsigned commit
            // lands upstream — exactly the shape `cfgd source update
            // --require-signed-commits` leaves behind.
            spec.subscription.require_signed_commits = true;
            let refused = append_commit_to_bare(&bare, &branch, "unsigned");
            assert_ne!(accepted, refused, "the fixture must offer a new commit");

            let err = mgr
                .load_source(&spec, &test_printer())
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("not signed"),
                "the unsigned head must be refused, got: {err}"
            );
            assert_eq!(
                head_oid(&cache_dir, "trust-keep"),
                accepted,
                "a refused fetch leaves the last accepted commit checked out"
            );
        });
    }

    /// The other arm: a FIRST clone refused for its signature has no accepted
    /// commit to fall back to, so the checkout goes away entirely rather than
    /// standing as an unsigned cache every read path then trips over.
    #[test]
    #[serial]
    fn a_first_clone_refused_for_its_signature_leaves_no_checkout_behind() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "trust-fresh", None, &[]);
            let branch = detect_branch(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let mut spec = build_spec(
                "trust-fresh",
                &crate::test_helpers::file_url(&bare),
                &branch,
            );
            spec.subscription.require_signed_commits = true;

            let err = mgr
                .load_source(&spec, &test_printer())
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("not signed"),
                "the unsigned head must be refused, got: {err}"
            );
            assert!(
                !cache_dir.join("trust-fresh").exists(),
                "a refused first clone leaves no checkout for a read path to compose"
            );
            assert!(
                mgr.get("trust-fresh").is_none(),
                "and nothing composed in memory either"
            );
        });
    }

    fn pinned_spec(name: &str, bare: &std::path::Path, pin: &str) -> SourceSpec {
        let url = crate::test_helpers::file_url(bare);
        let branch = detect_branch(bare);
        let mut spec = build_spec(name, &url, &branch);
        spec.sync.pin_version = Some(pin.to_string());
        spec
    }

    #[test]
    #[serial]
    fn load_source_pin_range_resolves_highest_tag() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-range", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-range", &bare, "~2");
            mgr.load_source(&spec, &test_printer()).unwrap();
            let want = &oids.iter().find(|(t, _)| t == "v2.1.0").unwrap().1;
            assert_eq!(&head_oid(&cache_dir, "pin-range"), want);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_caret_one_resolves_v1() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-caret", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-caret", &bare, "^1");
            mgr.load_source(&spec, &test_printer()).unwrap();
            let want = &oids.iter().find(|(t, _)| t == "v1.0.0").unwrap().1;
            assert_eq!(&head_oid(&cache_dir, "pin-caret"), want);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_exact_semver_resolves_that_tag() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-exact", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            // Bare 2.0.0 == VersionReq matching exactly 2.0.0, not v2.1.0.
            let spec = pinned_spec("pin-exact", &bare, "2.0.0");
            mgr.load_source(&spec, &test_printer()).unwrap();
            let want = &oids.iter().find(|(t, _)| t == "v2.0.0").unwrap().1;
            assert_eq!(&head_oid(&cache_dir, "pin-exact"), want);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_exact_tag_name_resolves() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-tag", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-tag", &bare, "v2.0.0");
            mgr.load_source(&spec, &test_printer()).unwrap();
            let want = &oids.iter().find(|(t, _)| t == "v2.0.0").unwrap().1;
            assert_eq!(&head_oid(&cache_dir, "pin-tag"), want);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_commit_sha_resolves() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-sha", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let sha = oids.iter().find(|(t, _)| t == "v1.0.0").unwrap().1.clone();
            let spec = pinned_spec("pin-sha", &bare, &sha);
            mgr.load_source(&spec, &test_printer()).unwrap();
            assert_eq!(head_oid(&cache_dir, "pin-sha"), sha);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_no_match_fails_fast() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _) = make_bare_with_tags(&tmp, "pin-nomatch", &["v1.0.0", "v2.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-nomatch", &bare, "~9");
            let err = mgr.load_source(&spec, &test_printer()).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("~9") && msg.contains("pin-nomatch"),
                "expected PinRefNotFound mentioning pin + source, got: {msg}"
            );
            assert!(
                matches!(
                    err,
                    crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                ),
                "expected PinRefNotFound variant"
            );
            // No clone should have been left behind on a fail-fast pin.
            assert!(!cache_dir.join("pin-nomatch").exists());
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_miss_with_cache_keeps_previous_ref() {
        // First load resolves a pin and caches a checkout. A later load whose pin
        // no longer matches any tag must KEEP the previously-resolved checkout
        // (non-required source) rather than dropping the source.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) = make_bare_with_tags(&tmp, "pin-keep", &["v1.0.0", "v2.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);

            // Resolve ~2 → v2.0.0 and cache it.
            let good = pinned_spec("pin-keep", &bare, "~2");
            mgr.load_source(&good, &test_printer()).unwrap();
            let want = oids.iter().find(|(t, _)| t == "v2.0.0").unwrap().1.clone();
            assert_eq!(head_oid(&cache_dir, "pin-keep"), want);

            // Re-pin to ~9 (no matching tag). Cache exists + non-required →
            // keep the previously-resolved checkout instead of aborting.
            let miss = pinned_spec("pin-keep", &bare, "~9");
            mgr.load_source(&miss, &test_printer())
                .expect("pin-miss with existing cache must keep previous ref, not error");
            assert!(
                mgr.get("pin-keep").is_some(),
                "source must remain present after a pin-miss with cache"
            );
            assert_eq!(
                head_oid(&cache_dir, "pin-keep"),
                want,
                "checkout must stay on the previously-resolved ref"
            );
            assert_eq!(
                mgr.get("pin-keep").unwrap().last_commit.as_deref(),
                Some(want.as_str()),
                "last_commit must reflect the kept checkout"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_miss_with_cache_required_is_fatal() {
        // A required source whose pin can no longer resolve must FAIL, never
        // silently fall back to a stale cached ref.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _oids) = make_bare_with_tags(&tmp, "pin-req", &["v1.0.0", "v2.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);

            let mut good = pinned_spec("pin-req", &bare, "~2");
            good.sync.required = true;
            mgr.load_source(&good, &test_printer()).unwrap();
            assert!(mgr.get("pin-req").is_some());

            let mut miss = pinned_spec("pin-req", &bare, "~9");
            miss.sync.required = true;
            let err = mgr.load_source(&miss, &test_printer()).unwrap_err();
            assert!(
                matches!(
                    err,
                    crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                ),
                "required pin-miss must be fatal PinRefNotFound, got: {err}"
            );
        });
    }

    #[test]
    fn a_remote_whose_tags_cannot_be_listed_names_gits_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let (bare, _oids) = make_bare_with_tags(&tmp, "gone", &["v1.0.0"]);
        let spec = pinned_spec("gone", &bare, "~1");
        std::fs::remove_dir_all(&bare).unwrap();
        let failed = list_remote_tags("gone", &spec.origin)
            .unwrap_err()
            .to_string();
        assert!(
            failed.contains("ls-remote --tags failed; git CLI exit code 128: "),
            "{failed}"
        );
    }

    #[test]
    #[serial]
    fn load_source_pin_miss_no_cache_non_required_errors() {
        // No prior cache + pin-miss → there is nothing to keep, so resolution
        // errors (load_sources then warn-drops it for a non-required source).
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _) = make_bare_with_tags(&tmp, "pin-fresh", &["v1.0.0", "v2.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-fresh", &bare, "~9");
            let err = mgr.load_source(&spec, &test_printer()).unwrap_err();
            assert!(
                matches!(
                    err,
                    crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                ),
                "first-ever pin-miss must error, got: {err}"
            );
            assert!(!cache_dir.join("pin-fresh").exists());
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_reresolves_higher_tag_on_update() {
        // A semver-range pin must re-select a newly-pushed higher tag on the
        // second (fetch) load, not stay frozen on the first checkout.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) = make_bare_with_tags(&tmp, "pin-rereso", &["v2.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-rereso", &bare, "~2");
            mgr.load_source(&spec, &test_printer()).unwrap();
            let first = &oids.iter().find(|(t, _)| t == "v2.0.0").unwrap().1;
            assert_eq!(&head_oid(&cache_dir, "pin-rereso"), first);

            // Push a higher tag v2.1.0 to the bare.
            let src = tmp.path().join("pin-rereso-src");
            let src_repo = git2::Repository::open(&src).unwrap();
            let sig = git2::Signature::now("t", "t@example.com").unwrap();
            std::fs::write(src.join("VERSION"), "v2.1.0\n").unwrap();
            let mut index = src_repo.index().unwrap();
            index.add_path(std::path::Path::new("VERSION")).unwrap();
            index.write().unwrap();
            let tree_id = index.write_tree().unwrap();
            let tree = src_repo.find_tree(tree_id).unwrap();
            let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
            let new_oid = src_repo
                .commit(
                    Some("HEAD"),
                    &sig,
                    &sig,
                    "release v2.1.0",
                    &tree,
                    &[&parent],
                )
                .unwrap();
            drop(tree);
            let obj = src_repo.find_object(new_oid, None).unwrap();
            src_repo.tag_lightweight("v2.1.0", &obj, false).unwrap();
            let mut remote = src_repo.find_remote("origin").unwrap();
            remote
                .push(&["refs/tags/v2.1.0:refs/tags/v2.1.0"], None)
                .unwrap();

            // Second load re-resolves the range → v2.1.0.
            mgr.load_source(&spec, &test_printer()).unwrap();
            assert_eq!(head_oid(&cache_dir, "pin-rereso"), new_oid.to_string());
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_existing_dir_sha_refetch() {
        // Clone shallow at tag A's commit, then re-pin to SHA B (a different
        // commit). The existing shallow clone lacks B, so checkout must fetch it.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) =
                make_bare_with_tags(&tmp, "pin-refetch", &["v1.0.0", "v2.0.0", "v2.1.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);

            // First load: pin to v2.1.0 (the tip), producing a shallow clone.
            let sha_a = oids.iter().find(|(t, _)| t == "v2.1.0").unwrap().1.clone();
            let spec_a = pinned_spec("pin-refetch", &bare, &sha_a);
            mgr.load_source(&spec_a, &test_printer()).unwrap();
            assert_eq!(head_oid(&cache_dir, "pin-refetch"), sha_a);

            // Re-pin to v1.0.0's commit — an ancestor not guaranteed present in
            // the depth-1 clone of v2.1.0. checkout_pinned_ref must fetch it.
            let sha_b = oids.iter().find(|(t, _)| t == "v1.0.0").unwrap().1.clone();
            let spec_b = pinned_spec("pin-refetch", &bare, &sha_b);
            mgr.load_source(&spec_b, &test_printer()).unwrap();
            assert_eq!(head_oid(&cache_dir, "pin-refetch"), sha_b);
        });
    }

    #[test]
    #[serial]
    fn load_source_pin_dash_leading_tag_is_rejected() {
        // A malicious source publishes a tag literally named `-x`. Pinning to it
        // must FAIL resolution and never reach a `git checkout`/`fetch` positional.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, oids) = make_bare_with_tags(&tmp, "pin-dash", &["v1.0.0"]);
            let commit = oids.first().unwrap().1.clone();

            // Create + push a `-x` tag (git2 rejects the name; use git CLI refs).
            let src = tmp.path().join("pin-dash-src");
            let git = |args: &[&str]| crate::test_helpers::fixture_git(&src, args);
            git(&["update-ref", "refs/tags/-x", &commit]);
            git(&["push", "-q", "origin", "refs/tags/-x:refs/tags/-x"]);

            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("pin-dash", &bare, "-x");
            let err = mgr.load_source(&spec, &test_printer()).unwrap_err();
            assert!(
                matches!(
                    err,
                    crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                ),
                "expected PinRefNotFound for a dash-leading pin, got: {err}"
            );
            // No checkout happened → no clone left behind.
            assert!(!cache_dir.join("pin-dash").exists());
        });
    }

    #[test]
    #[serial]
    fn load_source_clones_then_fetches_from_local_bare() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "ts1", None, &[]);
            let branch = detect_branch(&bare);
            let url = crate::test_helpers::file_url(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("ts1", &url, &branch);
            let printer = test_printer();
            // First call clones.
            mgr.load_source(&spec, &printer).unwrap();
            assert!(mgr.get("ts1").is_some());
            assert_eq!(mgr.get("ts1").unwrap().origin_url, url);
            // Second call goes through fetch_source — directory exists now.
            mgr.load_source(&spec, &printer).unwrap();
            assert!(mgr.get("ts1").is_some());
        });
    }

    /// A host whose `PATH` holds no git clones a local source through libgit2.
    #[test]
    #[serial]
    fn a_local_source_is_cloned_without_the_git_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_with_manifest(&tmp, "no-cli", None, &[]);
        let url = crate::test_helpers::file_url(&bare);
        let spec = build_spec("no-cli", &url, &detect_branch(&bare));
        let checkout = tmp.path().join("cache").join("no-cli");
        let mgr = SourceManager::new(&tmp.path().join("cache"));
        let no_tools = tempfile::tempdir().unwrap();
        let _spawn_excl = crate::test_helpers::path_env_mutation_guard();
        let _dirs = crate::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let _path =
            crate::test_helpers::EnvVarGuard::set("PATH", no_tools.path().to_str().unwrap());

        mgr.clone_source(&spec, &checkout, &test_printer()).unwrap();

        assert!(checkout.join("cfgd-source.yaml").is_file());
    }

    /// The git CLI's reason is the specific one, and libgit2 answers after it.
    #[test]
    #[serial]
    fn a_clone_that_fails_twice_names_both_reasons() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_with_manifest(&tmp, "twice", None, &[]);
        let spec = build_spec("twice", &crate::test_helpers::file_url(&bare), "absent");
        let cache = tmp.path().join("cache");
        let mgr = SourceManager::new(&cache);

        let failed = mgr
            .clone_source(&spec, &cache.join("twice"), &test_printer())
            .unwrap_err()
            .to_string();

        let clauses: Vec<&str> = failed.split("; git CLI exit code 128: ").collect();
        let [libgit2, git_cli] = clauses[..] else {
            panic!("the two reasons are joined once: {failed}");
        };
        assert!(libgit2.contains("class=Reference"), "{failed}");
        assert!(!git_cli.trim().is_empty(), "{failed}");
    }

    #[test]
    #[serial]
    fn a_commit_pin_that_cannot_be_cloned_names_gits_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let url = crate::test_helpers::file_url(&tmp.path().join("gone.git"));
        let spec = build_spec("gone", &url, "main");
        let cache = tmp.path().join("cache");
        let mgr = SourceManager::new(&cache);

        let failed = mgr
            .clone_pinned_source(
                &spec,
                &cache.join("gone"),
                &ResolvedRef::Commit("0".repeat(40)),
                &test_printer(),
            )
            .unwrap_err()
            .to_string();

        assert!(
            failed.contains("for commit pin; git CLI exit code 128: "),
            "{failed}"
        );
    }

    #[test]
    #[serial]
    fn a_ref_that_cannot_be_fetched_names_gits_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_with_manifest(&tmp, "noref", None, &[]);
        let url = crate::test_helpers::file_url(&bare);
        let spec = build_spec("noref", &url, &detect_branch(&bare));
        let cache = tmp.path().join("cache");
        let checkout = cache.join("noref");
        let mgr = SourceManager::new(&cache);
        mgr.clone_source(&spec, &checkout, &test_printer()).unwrap();

        let absent = ResolvedRef::Tag {
            tag: "absent".into(),
            version: Version::new(1, 0, 0),
        };
        let failed = mgr
            .fetch_pinned_ref(&spec, &checkout, &absent, &test_printer())
            .unwrap_err()
            .to_string();

        assert!(
            failed.contains("fetch ref 'absent' from origin; git CLI exit code 128: "),
            "{failed}"
        );
    }

    /// git writes several lines for a repository that is not there.
    #[test]
    #[serial]
    fn an_optional_source_that_cannot_be_cloned_is_one_warning_line() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let url = crate::test_helpers::file_url(&tmp.path().join("gone.git"));
            let mut mgr = SourceManager::new(&tmp.path().join("cache"));
            let (printer, buf) =
                crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);

            mgr.load_sources(&[build_spec("gone", &url, "main")], &printer)
                .unwrap_err();
            drop(printer);

            let out = crate::test_helpers::captured_text(&buf);
            let from_warning: Vec<&str> = out
                .lines()
                .skip_while(|line| !line.contains("Failed to load source 'gone'"))
                .filter(|line| !line.is_empty())
                .collect();
            let [warning] = from_warning[..] else {
                panic!("one line for the one failure: {out:?}");
            };
            assert!(warning.contains("; git CLI exit code 128: "), "{out:?}");
        });
    }

    #[test]
    #[serial]
    fn load_source_records_last_commit_after_clone() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "ts2", None, &[]);
            let branch = detect_branch(&bare);
            let url = crate::test_helpers::file_url(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("ts2", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).unwrap();
            let cached = mgr.get("ts2").unwrap();
            assert!(
                cached.last_commit.is_some(),
                "last_commit should be populated after clone"
            );
            assert!(cached.last_fetched.is_some());
        });
    }

    #[test]
    #[serial]
    fn load_source_after_remote_advance_fetches_new_commit() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "ts5", None, &[]);
            let branch = detect_branch(&bare);
            let url = crate::test_helpers::file_url(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("ts5", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).unwrap();
            let initial_commit = mgr.get("ts5").unwrap().last_commit.clone();

            // Open the src repo + add another commit + push to bare.
            let src = tmp.path().join("ts5-src");
            let src_repo = git2::Repository::open(&src).unwrap();
            std::fs::write(src.join("EXTRA.md"), "added").unwrap();
            let mut index = src_repo.index().unwrap();
            index.add_path(std::path::Path::new("EXTRA.md")).unwrap();
            index.write().unwrap();
            let tree_id = index.write_tree().unwrap();
            let tree = src_repo.find_tree(tree_id).unwrap();
            let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
            let sig = git2::Signature::now("t", "t@example.com").unwrap();
            src_repo
                .commit(Some("HEAD"), &sig, &sig, "second", &tree, &[&parent])
                .unwrap();
            drop(tree);
            let mut remote = src_repo.find_remote("origin").unwrap();
            remote
                .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
                .unwrap();

            // Fetch through SourceManager — last_commit should change.
            mgr.load_source(&spec, &printer).unwrap();
            let new_commit = mgr.get("ts5").unwrap().last_commit.clone();
            assert_ne!(initial_commit, new_commit);
        });
    }

    #[test]
    #[serial]
    fn load_source_remove_source_clears_cache() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "ts6", None, &[]);
            let branch = detect_branch(&bare);
            let url = crate::test_helpers::file_url(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("ts6", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).unwrap();
            assert!(mgr.get("ts6").is_some());
            assert!(cache_dir.join("ts6").exists());
            mgr.remove_source("ts6", &test_printer()).unwrap();
            assert!(mgr.get("ts6").is_none());
            assert!(!cache_dir.join("ts6").exists());
        });
    }

    #[test]
    #[serial]
    fn load_sources_processes_multiple_specs() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare_a = make_bare_with_manifest(&tmp, "alpha", None, &[]);
            let bare_b = make_bare_with_manifest(&tmp, "beta", None, &[]);
            let branch = detect_branch(&bare_a);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let specs = vec![
                build_spec("alpha", &crate::test_helpers::file_url(&bare_a), &branch),
                build_spec("beta", &crate::test_helpers::file_url(&bare_b), &branch),
            ];
            let printer = test_printer();
            mgr.load_sources(&specs, &printer).unwrap();
            assert!(mgr.get("alpha").is_some());
            assert!(mgr.get("beta").is_some());
            assert_eq!(mgr.all_sources().len(), 2);
        });
    }

    #[test]
    #[serial]
    fn load_source_source_files_dir_returns_path_under_cache() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "ts7", None, &[]);
            let branch = detect_branch(&bare);
            let url = crate::test_helpers::file_url(&bare);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("ts7", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).unwrap();
            let files = mgr.source_files_dir("ts7").unwrap();
            assert!(files.starts_with(&cache_dir));
            let profiles = mgr.source_profiles_dir("ts7").unwrap();
            assert!(profiles.starts_with(&cache_dir));
        });
    }

    // -----------------------------------------------------------------------
    // clone_source / clone_with_fallback — ssh:// URL branch
    //
    // The ssh:// branch installs the git_ssh_credentials callback before
    // attempting the libgit2 clone. That callback cannot be satisfied in a
    // sandbox (no SSH agent, no real remote), so the clone fails — but the
    // failure must surface as a FetchFailed error with the source name and
    // a network-related message, not a panic or generic error.
    // -----------------------------------------------------------------------

    #[test]
    #[serial]
    fn load_source_ssh_url_falls_back_to_libgit2_and_surfaces_failure() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec(
                "ssh-src",
                "ssh://git@127.0.0.1:1/nonexistent/repo.git",
                "main",
            );
            let printer = test_printer();
            let err = mgr.load_source(&spec, &printer).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("ssh-src"),
                "error must include the source name 'ssh-src': {msg}"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_discards_cache_cloned_from_a_different_origin() {
        // The cache is keyed by NAME alone. A cached checkout whose recorded
        // origin disagrees with the spec must be discarded and re-cloned from
        // the spec's origin — never fetched from the stale clone's remote.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare_a = make_bare_with_manifest(&tmp, "origin-swap", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec_a = build_spec(
                "origin-swap",
                &crate::test_helpers::file_url(&bare_a),
                &detect_branch(&bare_a),
            );
            mgr.load_source(&spec_a, &test_printer()).unwrap();
            let head_a = head_oid(&cache_dir, "origin-swap");

            // Same source NAME, different upstream. The manifest must also
            // declare "origin-swap" or parse_manifest rejects the mismatch —
            // build B under a scratch name, then rename its manifest identity.
            let bare_b = {
                let bare = tmp.path().join("origin-swap-b-bare.git");
                git2::Repository::init_bare(&bare).unwrap();
                let src = tmp.path().join("origin-swap-b-src");
                let src_repo = git2::Repository::init(&src).unwrap();
                let manifest = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: origin-swap\nspec:\n  provides:\n    profiles:\n      - default\n";
                std::fs::write(src.join("cfgd-source.yaml"), manifest).unwrap();
                let mut index = src_repo.index().unwrap();
                index
                    .add_path(std::path::Path::new("cfgd-source.yaml"))
                    .unwrap();
                index.write().unwrap();
                let tree_id = index.write_tree().unwrap();
                let tree = src_repo.find_tree(tree_id).unwrap();
                let sig = git2::Signature::now("t", "t@example.com").unwrap();
                src_repo
                    .commit(Some("HEAD"), &sig, &sig, "manifest from B", &tree, &[])
                    .unwrap();
                drop(tree);
                let bare_url = crate::test_helpers::file_url(&bare);
                let mut remote = src_repo.remote("origin", &bare_url).unwrap();
                let branch = src_repo
                    .head()
                    .unwrap()
                    .shorthand()
                    .unwrap_or("master")
                    .to_string();
                remote
                    .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
                    .unwrap();
                bare
            };
            let spec_b = build_spec(
                "origin-swap",
                &crate::test_helpers::file_url(&bare_b),
                &detect_branch(&bare_b),
            );
            let (printer, buf) =
                crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
            mgr.load_source(&spec_b, &printer)
                .expect("origin mismatch must re-clone, not fail");

            let head_b = head_oid(&cache_dir, "origin-swap");
            assert_ne!(
                head_b, head_a,
                "checkout must now be B's history, not the stale A clone"
            );
            let recorded = git2::Repository::open(cache_dir.join("origin-swap"))
                .unwrap()
                .find_remote("origin")
                .unwrap()
                .url()
                .unwrap()
                .to_string();
            assert_eq!(
                recorded, spec_b.origin.url,
                "re-clone must record the spec's origin"
            );
            let out = crate::test_helpers::captured_text(&buf);
            assert!(
                out.contains("different origin"),
                "the discard must be announced: {out}"
            );
        });
    }

    #[test]
    fn a_source_named_after_the_users_own_config_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = SourceManager::new(tmp.path());
        let spec = build_spec("local", "https://example.com/x/local.git", "main");
        for loaded in [
            mgr.load_source(&spec, &test_printer()),
            mgr.load_source_cached(&spec, &test_printer()),
        ] {
            let why = loaded.unwrap_err().to_string();
            assert!(why.contains("stands for your own config"), "{why}");
            assert!(why.contains("--name"), "{why}");
        }
        // One an earlier version subscribed can still be removed.
        std::fs::create_dir(tmp.path().join("local")).unwrap();
        discard_cached_checkout(tmp.path(), "local", &test_printer()).unwrap();
        assert!(!tmp.path().join("local").exists());
    }

    #[test]
    #[serial]
    fn load_source_cached_skips_cache_cloned_from_a_different_origin() {
        // The read path never fetches, so it cannot heal a mismatched cache —
        // it must degrade exactly like a cache miss: warn, and do not compose
        // the other repository's content under this source's name.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "cached-swap", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec(
                "cached-swap",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );
            mgr.load_source(&spec, &test_printer()).unwrap();
            mgr.sources.clear();

            let mut other = spec.clone();
            other.origin.url = "https://example.com/some/other-repo.git".to_string();
            let (printer, buf) =
                crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
            mgr.load_source_cached(&other, &printer)
                .expect("mismatch on the read path degrades, never errors");
            assert!(
                mgr.get("cached-swap").is_none(),
                "a mismatched cache must not be composed"
            );
            let out = crate::test_helpers::captured_text(&buf);
            assert!(
                out.contains("different origin") && out.contains("cfgd sync"),
                "warn must name the mismatch and the fix: {out}"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_reclones_a_cache_that_is_not_a_repository() {
        // A cache directory with no git repository in it records no origin, so
        // the sync path cannot fetch it. It takes the same discard-and-reclone
        // self-heal as an origin mismatch instead of failing on the fetch.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "nonrepo-heal", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let planted = cache_dir.join("nonrepo-heal");
            std::fs::create_dir_all(&planted).unwrap();
            std::fs::write(planted.join("cfgd-source.yaml"), "::: garbage :::").unwrap();

            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec(
                "nonrepo-heal",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );
            mgr.load_source(&spec, &test_printer())
                .expect("a non-repository cache must be discarded and re-cloned");
            assert!(mgr.get("nonrepo-heal").is_some());
            assert!(
                !head_oid(&cache_dir, "nonrepo-heal").is_empty(),
                "the re-clone is a real checkout"
            );
            let manifest = std::fs::read_to_string(planted.join("cfgd-source.yaml")).unwrap();
            assert!(
                !manifest.contains("garbage"),
                "the planted non-repo content must be gone"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_cached_still_hard_errors_on_a_corrupt_non_repo_cache() {
        // The read-path origin check must not swallow the fail-closed contract:
        // a cache that is not a repository records no origin, so it falls
        // through to manifest parsing, and a corrupt manifest stays a hard
        // error rather than a warn-and-skip.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let cache_dir = tmp.path().join("cache");
            let planted = cache_dir.join("corrupt");
            std::fs::create_dir_all(&planted).unwrap();
            std::fs::write(planted.join("cfgd-source.yaml"), "::: garbage :::").unwrap();

            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec("corrupt", "https://example.test/team.git", "master");
            mgr.load_source_cached(&spec, &test_printer())
                .expect_err("a corrupt cached manifest is a hard error, never a silent skip");
        });
    }

    #[test]
    #[serial]
    fn a_subscriber_demand_verifies_head_before_the_cached_manifest_is_composed() {
        // The manifest these fixtures write carries no constraints block, so it
        // answers `requireSignedCommits: false` — the answer a planted cache
        // would give. The subscription flag comes from the user's own config,
        // so the unsigned HEAD is still rejected and nothing is composed.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "anchored", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let mut spec = build_spec(
                "anchored",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );
            spec.subscription.require_signed_commits = true;

            let err = mgr
                .load_source(&spec, &test_printer())
                .expect_err("an unsigned HEAD must fail the subscriber's demand");
            // Pin the premise: were the shared fixture to start declaring
            // constraints, this test would silently prove the manifest path.
            // Read from the fixture's own working tree, not from the cache — a
            // refused clone leaves no checkout behind, by design.
            assert!(
                !mgr.parse_manifest("anchored", &tmp.path().join("anchored-src"))
                    .expect("the fixture wrote a parseable manifest")
                    .spec
                    .policy
                    .constraints
                    .require_signed_commits,
                "the fixture manifest must ask for nothing, or the subscriber flag proves nothing"
            );
            assert!(
                err.to_string().contains("not signed"),
                "expected a signature failure, got: {err}"
            );
            assert!(
                mgr.get("anchored").is_none(),
                "a source that failed verification must not be composed"
            );

            // The read path re-verifies a POPULATED cache against the same
            // subscriber demand rather than trusting the manifest sitting
            // inside it. The refusal above left no checkout to read, so the
            // cache is seeded by a load nobody demanded a signature from —
            // which is also how a subscription that tightens later arrives at
            // an accepted-but-no-longer-acceptable checkout on a real machine.
            let mut undemanding = spec.clone();
            undemanding.subscription.require_signed_commits = false;
            mgr.load_source(&undemanding, &test_printer())
                .expect("an unsigned head is fine while nothing demands one");

            let err = mgr
                .load_source_cached(&spec, &test_printer())
                .expect_err("the read path re-verifies the cached checkout");
            assert!(err.to_string().contains("not signed"), "got: {err}");
            assert!(
                mgr.get("anchored").is_none(),
                "a refused cached read composes nothing — including the entry the \
                 undemanding load above left in the map"
            );
            assert!(
                cache_dir.join("anchored").exists(),
                "…but the accepted checkout stays on disk, or the one command that \
                 could replace its head is the one that head locks out"
            );
        });
    }

    /// The pin-not-found fallback un-composes a refused head like every other
    /// read of a cached checkout.
    ///
    /// It is the one refusal that returns straight out of `load_source`, past
    /// the verify-then-publish block that would otherwise settle the map, so a
    /// rule held at the ordinary cached read alone would miss exactly here.
    #[test]
    #[serial]
    fn a_kept_checkout_whose_head_the_pin_fallback_refuses_is_un_composed() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "pinned", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec(
                "pinned",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );

            // Seeded by a load nobody demanded a signature from, so the entry
            // really is in the map when the demanding load below refuses.
            mgr.load_source(&spec, &test_printer())
                .expect("an unsigned head is fine while nothing demands one");
            assert!(
                mgr.get("pinned").is_some(),
                "the fixture must compose first"
            );

            let mut demanding = spec.clone();
            demanding.subscription.require_signed_commits = true;
            demanding.sync.pin_version = Some("v-no-such-tag".to_string());
            demanding.sync.required = false;

            let err = mgr
                .load_source(&demanding, &test_printer())
                .expect_err("the kept checkout is still judged against the demand");
            assert!(err.to_string().contains("not signed"), "got: {err}");
            assert!(
                mgr.get("pinned").is_none(),
                "the fallback that keeps a checkout must not keep it COMPOSED once \
                 the subscription's demand refuses its head"
            );
            assert!(
                cache_dir.join("pinned").exists(),
                "…and the checkout stays on disk for `cfgd sync` to repair"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_serializes_on_a_lock_file_in_the_cache_dir() {
        // The origin check, the discard and the clone are one critical section
        // held under `<cache_dir>/cache.lock`. The lock is released with the
        // load, so the second load of the same name takes it again: were the
        // guard held past the first return, this test would never finish.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "locked-src", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = build_spec(
                "locked-src",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );

            mgr.load_source(&spec, &test_printer())
                .expect("the first load clones under the lock");
            let lock_path = cache_dir.join(crate::SOURCE_CACHE_LOCK_FILENAME);
            assert!(
                lock_path.is_file(),
                "the lock lives beside the checkouts it guards: {:?}",
                std::fs::read_dir(&cache_dir).map(|d| d
                    .map(|entry| entry
                        .expect("the walk must read every directory entry")
                        .path())
                    .collect::<Vec<_>>())
            );

            mgr.load_source(&spec, &test_printer())
                .expect("the second load re-takes the released lock and fetches");
            assert!(
                mgr.get("locked-src").is_some(),
                "both loads compose the source"
            );
        });
    }

    #[test]
    #[serial]
    fn removing_a_checkout_waits_for_whoever_holds_the_cache_lock() {
        // `cfgd source remove` deleting the tree a concurrent `cfgd sync` is
        // cloning into is the same interleaving the load path serializes, so
        // the removal takes the same lock. Driven with the acquire's own
        // witness rather than a clock: while the guard below is alive, a
        // checkout that still exists is proof the delete waited.
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let checkout = cache_dir.join("held");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("cfgd.yaml"), "kind: ConfigSource\n").unwrap();

        let guard = crate::acquire_source_lock(&cache_dir, || panic!("nothing holds it yet"))
            .expect("the holder takes a free lock");

        let remover_cache = cache_dir.clone();
        let (removed_tx, removed_rx) = std::sync::mpsc::channel::<()>();
        let remover = std::thread::spawn(move || {
            discard_cached_checkout(&remover_cache, "held", &test_printer())
                .expect("the removal completes once the holder releases");
            let _ = removed_tx.send(());
        });

        assert!(
            crate::await_blocking_source_acquire(std::time::Duration::from_secs(10)),
            "the removal must wait on the cache lock, not delete around it"
        );
        assert!(
            checkout.exists(),
            "the lock is still held, so the checkout must be untouched"
        );

        drop(guard);
        removed_rx
            .recv()
            .expect("the removal proceeds when the lock is free");
        remover.join().expect("the removing thread finishes");
        assert!(
            !checkout.exists(),
            "the checkout is gone once the lock frees"
        );
    }

    #[test]
    #[serial]
    fn a_contended_load_announces_the_wait_through_a_quiet_printer() {
        // `cfgd sync` hands `load_source` a printer derived at Quiet, which
        // drops every status role but `Fail`. The wait is unbounded and can
        // cover another process's network clone, so an ordinary status line
        // would leave the command animating a spinner and saying nothing.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let bare = make_bare_with_manifest(&tmp, "quiet-wait", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let spec = build_spec(
                "quiet-wait",
                &crate::test_helpers::file_url(&bare),
                &detect_branch(&bare),
            );

            let guard = crate::acquire_source_lock(&cache_dir, || panic!("nothing holds it yet"))
                .expect("the holder takes a free lock");

            let (printer, buf) =
                crate::output::Printer::for_test_at(crate::output::Verbosity::Quiet);
            let loader_cache = cache_dir.clone();
            let loader = std::thread::spawn(move || {
                let mut mgr = SourceManager::new(&loader_cache);
                mgr.load_source(&spec, &printer)
                    .expect("the load completes once the lock frees");
            });

            assert!(
                crate::await_blocking_source_acquire(std::time::Duration::from_secs(10)),
                "the second load must wait on the holder"
            );
            drop(guard);
            loader.join().expect("the loading thread finishes");

            let out = crate::test_helpers::captured_text(&buf);
            assert!(
                out.contains("waiting for another cfgd process"),
                "a Quiet printer must still be told why the run is stalled, got: {out:?}"
            );
        });
    }

    #[test]
    #[serial]
    fn a_load_that_fails_leaves_a_concurrent_load_of_another_source_intact() {
        // The interleaving M3 and its follow-ups are all about: two processes
        // in one cache root, one of them failing. Both contenders are put in
        // the SAME window before the holder releases — that is what the
        // counting witness is for, since releasing on the first waiter's signal
        // lets the second one arrive afterwards and the two never overlap.
        //
        // The failing load must take nothing with it on the way out. It once
        // would have: a cleanup that ran after its own lock released could
        // delete the cache root while the other load was cloning into it.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (doomed_bare, _) = make_bare_with_tags(&tmp, "doomed", &["v1.0.0"]);
            let good_bare = make_bare_with_manifest(&tmp, "survivor", None, &[]);
            let cache_dir = tmp.path().join("cache");
            let doomed = pinned_spec("doomed", &doomed_bare, "~9");
            let good = build_spec(
                "survivor",
                &crate::test_helpers::file_url(&good_bare),
                &detect_branch(&good_bare),
            );

            let gate = crate::acquire_source_lock(&cache_dir, || panic!("the gate never waits"))
                .expect("the gate holds the cache while both loads queue");

            let doomed_cache = cache_dir.clone();
            let doomed_run = std::thread::spawn(move || {
                let mut mgr = SourceManager::new(&doomed_cache);
                mgr.load_source(&doomed, &test_printer())
            });
            let good_cache = cache_dir.clone();
            let good_run = std::thread::spawn(move || {
                let mut mgr = SourceManager::new(&good_cache);
                mgr.load_source(&good, &test_printer())
                    .expect("a healthy load must not be collateral of a failing one");
                mgr.get("survivor").is_some()
            });

            assert!(
                crate::await_blocking_source_acquires(2, std::time::Duration::from_secs(30)),
                "both loads must be queued on the lock before it frees"
            );
            drop(gate);

            let failure = doomed_run
                .join()
                .expect("the failing thread finishes")
                .expect_err("a pin matching no tag fails");
            assert!(
                matches!(
                    failure,
                    crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                ),
                "the failure is the pin, not the concurrency: {failure}"
            );
            assert!(
                good_run.join().expect("the healthy thread finishes"),
                "the healthy load composes its source"
            );
            assert!(
                cache_dir.join("survivor").join(".git").is_dir(),
                "the healthy checkout survives the failing load"
            );
        });
    }

    #[test]
    #[serial]
    fn a_failed_first_load_leaves_the_cache_root_and_its_lock_and_nothing_else() {
        // The lock lives in the cache root, so the root exists before anything
        // can fail. Taking it back would mean deleting a lock file this process
        // holds, which strands a contender already blocked on it, so the empty
        // root and its zero-byte lock stay: the deliberate residue, and NOTHING
        // else. A half-made checkout left beside them would be served by the
        // next load.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _) = make_bare_with_tags(&tmp, "litter", &["v1.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("litter", &bare, "~9");

            mgr.load_source(&spec, &test_printer())
                .expect_err("a pin matching no tag fails the first-ever load");
            let left: Vec<_> = std::fs::read_dir(&cache_dir)
                .expect("the cache root stays")
                .map(|entry| {
                    entry
                        .expect("the walk must read every directory entry")
                        .file_name()
                })
                .collect();
            assert_eq!(
                left,
                vec![std::ffi::OsString::from(crate::SOURCE_CACHE_LOCK_FILENAME)],
                "only the lock file may survive a failed first-ever load"
            );
            assert!(
                !cache_dir.join("litter").exists(),
                "a failed load must not leave a checkout the next load would serve"
            );

            // Pin the lock FILE's identity across the next failing load, not
            // just its presence: a rewrite that replaced the lock by
            // temp+rename would keep the name while orphaning the inode a
            // blocked contender holds, which is a deletion in every way that
            // matters to that contender. The hard link is the witness — it
            // names the file the first load created, so `is_same_inode`
            // answers whether the path still does too.
            let lock_path = cache_dir.join(crate::SOURCE_CACHE_LOCK_FILENAME);
            let witness = tmp.path().join("lock-identity-witness");
            std::fs::hard_link(&lock_path, &witness)
                .expect("the surviving lock file can be hard-linked as an identity witness");
            mgr.load_source(&spec, &test_printer())
                .expect_err("the pin still matches no tag on the next load");
            assert!(
                crate::is_same_inode(&lock_path, &witness),
                "a failed load must reuse the standing lock file, never replace it"
            );
        });
    }

    // Setting a directory's modified time needs a handle Windows does not open
    // on a directory through `File::open`.
    #[cfg(unix)]
    #[test]
    fn a_staging_directory_an_interrupted_run_left_is_removed_after_a_day() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let aged = |name: &str, hours: u64| {
            let dir = cache_dir.join(name);
            std::fs::create_dir_all(dir.join("team")).unwrap();
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
            std::fs::File::open(&dir).unwrap().set_modified(at).unwrap();
            dir
        };
        let abandoned = aged(".staged-old", 25);
        let running = aged(".staged-new", 23);
        let checkout = aged("team", 2400);

        let staging = staging_cache_dir(&cache_dir, &test_printer()).unwrap();

        assert!(!abandoned.exists());
        assert!(running.exists(), "a clone may still be using it");
        assert!(checkout.exists(), "only staging directories are swept");
        assert!(staging.path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn loading_a_source_removes_a_staging_directory_older_than_a_day() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _) = make_bare_with_tags(&tmp, "team", &["v1.0.0"]);
            let cache_dir = tmp.path().join("cache");
            let aged = |name: &str, hours: u64| {
                let dir = cache_dir.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                let at =
                    std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
                std::fs::File::open(&dir).unwrap().set_modified(at).unwrap();
                dir
            };
            let abandoned = aged(".staged-old", 25);
            let running = aged(".staged-new", 23);

            SourceManager::new(&cache_dir)
                .load_source(&pinned_spec("team", &bare, "~1"), &test_printer())
                .unwrap();

            assert!(!abandoned.exists());
            assert!(running.exists(), "a clone may still be using it");
        });
    }

    #[test]
    #[serial]
    fn a_failed_load_disturbs_nothing_already_in_the_cache_root() {
        // A failed load removes nothing at all, so another source's checkout
        // beside it is untouched.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let tmp = tempfile::tempdir().unwrap();
            let (bare, _) = make_bare_with_tags(&tmp, "keeper", &["v1.0.0"]);
            let cache_dir = tmp.path().join("cache");
            std::fs::create_dir_all(cache_dir.join("other")).unwrap();
            let mut mgr = SourceManager::new(&cache_dir);
            let spec = pinned_spec("keeper", &bare, "~9");

            mgr.load_source(&spec, &test_printer())
                .expect_err("a pin matching no tag fails the first-ever load");
            assert!(cache_dir.exists(), "a pre-existing cache root is not ours");
            assert!(
                cache_dir.join("other").exists(),
                "another source's checkout is never in the blast radius"
            );
        });
    }

    #[test]
    fn a_source_may_not_claim_the_cache_lock_filename() {
        // The lock is a FILE at `<cache_dir>/cache.lock` and a checkout is a
        // DIRECTORY at `<cache_dir>/<name>`. A source claiming that name would
        // put one where the other goes, so the name is refused up front rather
        // than failing later as an unopenable path.
        let err = validate_source_name(crate::SOURCE_CACHE_LOCK_FILENAME)
            .expect_err("the lock filename is not an available source name");
        assert!(
            err.to_string().contains("reserved"),
            "the refusal must say why: {err}"
        );
        validate_source_name("cache.lock.d").expect("only the exact reserved name is refused");
    }
}

// ---------------------------------------------------------------------------
// clone_source / remove_source / parse_manifest — error-path coverage that
// doesn't need the local-bare-repo fixture
// ---------------------------------------------------------------------------

#[test]
fn clone_source_returns_cache_error_when_parent_is_regular_file() {
    // create_dir_all on a path whose parent is a regular file fails with
    // NotADirectory. clone_source must wrap that as a CacheError that
    // includes the underlying message — verifying both the error variant
    // and that the failure happens BEFORE any git invocation.
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"i am a regular file").unwrap();
    let cache_dir = blocker.join("nested");
    let mut mgr = SourceManager::new(&cache_dir);

    let spec = crate::config::SourceSpec {
        name: "blocked".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.invalid/repo.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };
    let printer = test_printer();

    let err = mgr.load_source(&spec, &printer).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("cannot create cache dir") || msg.contains("create cache"),
        "error must surface 'cannot create cache dir' wording: {msg}"
    );
}

#[test]
fn remove_source_surfaces_cache_error_when_remove_dir_all_fails() {
    // Stand up a cached entry whose checkout path holds a regular file rather
    // than a directory. remove_dir_all on a regular file fails with
    // NotADirectory on Linux. remove_source must wrap that as a
    // CacheError carrying the source name + the underlying message. The entry
    // is named for its own path, the way every loaded source is: the checkout
    // is `<cache_dir>/<name>` at every write site, so a fixture pointing
    // `local_path` somewhere else would be testing a shape nothing mints.
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let target = cache_dir.join("not-a-dir");
    std::fs::write(&target, b"regular file, not a directory").unwrap();

    let mut mgr = SourceManager::new(&cache_dir);
    let cached = CachedSource {
        name: "not-a-dir".to_string(),
        origin_url: "https://example.com/x.git".to_string(),
        origin_branch: "main".to_string(),
        local_path: target.clone(),
        manifest: crate::config::ConfigSourceDocument {
            api_version: crate::API_VERSION.into(),
            kind: "ConfigSource".into(),
            metadata: crate::config::ConfigSourceMetadata {
                name: "not-a-dir".into(),
                version: None,
                description: None,
            },
            spec: crate::config::ConfigSourceSpec {
                provides: Default::default(),
                policy: Default::default(),
            },
        },
        last_commit: None,
        last_fetched: None,
        resolved_ref: None,
        head_signed: None,
    };
    mgr.sources.insert("not-a-dir".to_string(), cached);

    let err = mgr.remove_source("not-a-dir", &test_printer()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("failed to remove cache"),
        "error must surface 'failed to remove cache': {msg}"
    );
    assert!(
        msg.contains("not-a-dir"),
        "error must include the source name 'not-a-dir': {msg}"
    );
}

#[test]
fn parse_manifest_surfaces_io_error_when_manifest_path_is_directory() {
    // read_to_string on a path that is a directory fails with IsADirectory.
    // read_manifest must wrap that into InvalidManifest carrying both the
    // source name and the underlying io message.
    let tmp = tempfile::tempdir().unwrap();
    let source_dir = tmp.path().join("source");
    std::fs::create_dir_all(&source_dir).unwrap();
    // Create cfgd-source.yaml as a DIRECTORY (not a file).
    std::fs::create_dir_all(source_dir.join(SOURCE_MANIFEST_FILE)).unwrap();

    let mgr = SourceManager::new(tmp.path());
    let err = mgr.parse_manifest("dir-manifest", &source_dir).unwrap_err();
    let msg = err.to_string();
    // Variant: InvalidManifest. Message must reference the source name
    // so an operator can find the offending repo.
    assert!(
        msg.contains("dir-manifest"),
        "error must include source name 'dir-manifest': {msg}"
    );
}

// ---------------------------------------------------------------------------
// git_clone_with_fallback — ssh:// URL branch
//
// The ssh:// branch installs the git_ssh_credentials callback. Without an
// SSH agent or a real remote, the clone must fail with a "Failed to clone"
// prefix from the libgit2 fallback path.
// ---------------------------------------------------------------------------

#[test]
fn git_clone_with_fallback_ssh_url_surfaces_failure_with_helper_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("clone");
    let printer = test_printer();
    let err = git_clone_with_fallback(
        "ssh://git@127.0.0.1:1/nonexistent/repo.git",
        &target,
        &printer,
    )
    .unwrap_err();
    assert!(
        err.starts_with("Failed to clone"),
        "ssh fallback error must start with 'Failed to clone': {err}"
    );
    assert!(
        err.contains("ssh://"),
        "error must include the original URL: {err}"
    );
}

// ---------------------------------------------------------------------------
// verify_head_signature — drives `git log --format=%G?` against a real local
// repo to exercise the unsigned (`N`) branch end-to-end.
// ---------------------------------------------------------------------------

#[test]
fn verify_head_signature_returns_err_on_unsigned_head_commit() {
    let dir = tempfile::tempdir().unwrap();
    // Initialize a fresh repo and create an unsigned commit.
    let repo = git2::Repository::init(dir.path()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let _commit_oid = repo
        .commit(Some("HEAD"), &sig, &sig, "unsigned initial", &tree, &[])
        .unwrap();

    let err = verify_head_signature("unsigned-src", dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not signed") || msg.contains("HEAD") || msg.contains("signature"),
        "unsigned commit error must mention signature/HEAD, got: {msg}"
    );
}

#[test]
fn verify_head_signature_returns_err_when_repo_dir_is_not_a_repo() {
    let dir = tempfile::tempdir().unwrap();
    // No `git init` — git log will exit non-zero.
    let err = verify_head_signature("not-a-repo", dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("git log failed") || msg.contains("not-a-repo"),
        "non-repo error must mention git failure: {msg}"
    );
}

// ---------------------------------------------------------------------------
// classify_signature_status — exhaustive branch coverage
// ---------------------------------------------------------------------------

#[test]
fn classify_signature_status_good_signature_accepted() {
    classify_signature_status("src", "G").unwrap();
}

#[test]
fn classify_signature_status_unknown_validity_accepted() {
    classify_signature_status("src", "U").unwrap();
}

#[test]
fn classify_signature_status_no_signature_rejected() {
    let err = classify_signature_status("src", "N").unwrap_err();
    assert!(err.to_string().contains("not signed"));
}

#[test]
fn classify_signature_status_bad_signature_rejected() {
    let err = classify_signature_status("src", "B").unwrap_err();
    assert!(err.to_string().to_lowercase().contains("bad"));
}

#[test]
fn classify_signature_status_cannot_check_rejected() {
    let err = classify_signature_status("src", "E").unwrap_err();
    assert!(err.to_string().contains("cannot be checked"));
}

#[test]
fn classify_signature_status_expired_x_rejected() {
    let err = classify_signature_status("src", "X").unwrap_err();
    assert!(err.to_string().contains("expired"));
}

#[test]
fn classify_signature_status_expired_y_rejected() {
    let err = classify_signature_status("src", "Y").unwrap_err();
    assert!(err.to_string().contains("expired"));
}

#[test]
fn classify_signature_status_revoked_rejected() {
    let err = classify_signature_status("src", "R").unwrap_err();
    assert!(err.to_string().contains("revoked"));
}

#[test]
fn classify_signature_status_unknown_status_rejected() {
    let err = classify_signature_status("src", "?").unwrap_err();
    assert!(err.to_string().contains("unexpected"));
}

// ---------------------------------------------------------------------------
// SourceManager basics: cache_dir, get, all_sources, remove_source
// ---------------------------------------------------------------------------

#[test]
fn source_manager_remove_source_returns_err_when_not_present() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(tmp.path());
    let err = mgr
        .remove_source("does-not-exist", &test_printer())
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("does-not-exist") || msg.contains("not found"),
        "error must mention missing source: {msg}"
    );
}

#[test]
fn source_manager_get_returns_none_for_unknown_source() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(tmp.path());
    assert!(mgr.get("ghost").is_none());
}

#[test]
fn source_manager_all_sources_empty_on_fresh_manager() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(tmp.path());
    assert!(mgr.all_sources().is_empty());
}

#[test]
fn source_manager_source_profiles_dir_returns_expected_subpath() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(tmp.path());
    // Even without loading, the path-builder shape can be exercised — it
    // returns Err for an unknown source, hitting the same error mapping
    // that production callers see when a source manager is misconfigured.
    let result = mgr.source_profiles_dir("not-loaded");
    assert!(result.is_err(), "profiles_dir for unloaded source must err");
}

#[test]
fn source_manager_source_files_dir_returns_err_for_unknown_source() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(tmp.path());
    let result = mgr.source_files_dir("not-loaded");
    assert!(result.is_err(), "files_dir for unloaded source must err");
}

// ---------------------------------------------------------------------------
// load_source — rejection of file:// origins without the env-bypass + happy
// path for absolute-path origins under the same bypass. Pins the safety
// envelope so a refactor that quietly loosens the check trips here.
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn load_source_rejects_file_url_without_allow_env() {
    use crate::test_helpers::with_test_env_var;
    with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, None, || {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let mut mgr = SourceManager::new(&cache_dir);
        let printer = test_printer();
        let spec = crate::config::SourceSpec {
            name: "local".into(),
            origin: crate::config::OriginSpec {
                origin_type: OriginType::Git,
                url: "file:///some/local/repo".into(),
                branch: "main".into(),
                auth: None,
                ssh_strict_host_key_checking: Default::default(),
            },
            subscription: Default::default(),
            sync: Default::default(),
        };
        let err = mgr.load_source(&spec, &printer).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("file://") || msg.contains("local"),
            "rejection must mention file:// URLs: {msg}"
        );
    });
}

#[test]
#[serial]
fn load_source_rejects_absolute_path_origin_without_allow_env() {
    use crate::test_helpers::with_test_env_var;
    with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, None, || {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let mut mgr = SourceManager::new(&cache_dir);
        let printer = test_printer();
        let spec = crate::config::SourceSpec {
            name: "absolute".into(),
            origin: crate::config::OriginSpec {
                origin_type: OriginType::Git,
                url: "/absolute/path/repo.git".into(),
                branch: "main".into(),
                auth: None,
                ssh_strict_host_key_checking: Default::default(),
            },
            subscription: Default::default(),
            sync: Default::default(),
        };
        let err = mgr.load_source(&spec, &printer).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("absolute path") || msg.contains("file://"),
            "rejection must mention absolute paths: {msg}"
        );
    });
}

#[test]
#[serial]
fn load_source_rejects_relative_path_origin_without_allow_env() {
    use crate::test_helpers::with_test_env_var;
    // A relative origin is cloned from the process working directory just as
    // readily as an absolute one, so the guard has to reject both or it names a
    // rule it does not enforce.
    with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, None, || {
        for url in ["acme/config", "./config", "../config", r"C:\src\config"] {
            let tmp = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(&tmp.path().join("cache"));
            let printer = test_printer();
            let spec = crate::config::SourceSpec {
                name: "relative".into(),
                origin: crate::config::OriginSpec {
                    origin_type: OriginType::Git,
                    url: url.into(),
                    branch: "main".into(),
                    auth: None,
                    ssh_strict_host_key_checking: Default::default(),
                },
                subscription: Default::default(),
                sync: Default::default(),
            };
            let err = mgr.load_source(&spec, &printer).unwrap_err().to_string();
            assert!(
                err.contains("local path"),
                "'{url}' must be rejected as a local origin, got: {err}"
            );
        }
    });
}

#[test]
fn remote_origin_urls_are_told_from_local_ones() {
    for remote in [
        "https://github.com/acme/config.git",
        "http://internal/acme/config",
        "ssh://git@github.com/acme/config.git",
        "git://github.com/acme/config",
        "git@github.com:acme/config.git",
        "deploy@10.0.0.5:srv/config.git",
        "gitserver:acme/config",
    ] {
        assert!(
            super::is_remote_origin_url(remote),
            "must stay a remote origin: {remote}"
        );
    }
    for local in [
        "file:///srv/git/config.git",
        "FILE:///srv/git/config.git",
        "/srv/git/config.git",
        "acme/config",
        "./config",
        "../config",
        "config",
        r"C:\src\config",
        "C:/src/config",
        r"\\server\share\config",
    ] {
        assert!(
            !super::is_remote_origin_url(local),
            "must be judged a local origin: {local}"
        );
    }
}

// ---------------------------------------------------------------------------
// load_source — the source name becomes a cache directory of its own, so it has
// to be a plain name; being free of `..` is not enough.
// ---------------------------------------------------------------------------

fn source_spec_named(name: &str) -> crate::config::SourceSpec {
    crate::config::SourceSpec {
        name: name.into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.com/repo.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    }
}

#[test]
fn load_source_rejects_a_name_that_resolves_to_the_shared_cache_root() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let printer = test_printer();

    for name in [".", "./repo", "repo/.", ""] {
        let mut mgr = SourceManager::new(&cache_dir);
        let spec = source_spec_named(name);
        let err = mgr
            .load_source(&spec, &printer)
            .expect_err(&format!("name '{name}' must not reach a clone"));
        assert!(
            err.to_string().contains("invalid source name"),
            "name '{name}': {err}"
        );
        // The cached read path guards identically — otherwise a `.` name would
        // parse the cache root as one source's manifest.
        let mut mgr = SourceManager::new(&cache_dir);
        assert!(
            mgr.load_source_cached(&source_spec_named(name), &printer)
                .is_err()
        );
    }
}

#[test]
fn load_source_rejects_double_dot_name_with_clear_error() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache");
    let mut mgr = SourceManager::new(&cache_dir);
    let printer = test_printer();
    let spec = crate::config::SourceSpec {
        name: "..".into(),
        origin: crate::config::OriginSpec {
            origin_type: OriginType::Git,
            url: "https://example.com/repo.git".into(),
            branch: "main".into(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: Default::default(),
        sync: Default::default(),
    };
    let err = mgr.load_source(&spec, &printer).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("invalid source name") || msg.contains("traversal"),
        "double-dot name must be rejected before any clone: {msg}"
    );
}

// ---------------------------------------------------------------------------
// head_commit — explicit branch coverage. `Repository::open` fails on a
// directory that exists but is not a repo → head_commit returns None
// without panicking.
// ---------------------------------------------------------------------------

#[test]
fn head_commit_returns_none_for_non_repo_dir() {
    let tmp = tempfile::tempdir().unwrap();
    // tempdir is an empty directory — open will fail, returns None.
    let result = SourceManager::head_commit(tmp.path());
    assert!(
        result.is_none(),
        "head_commit on a non-repo dir must return None"
    );
}

#[test]
fn head_commit_returns_none_when_head_has_no_target() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    // git init creates a repo with no HEAD target yet (no commits)
    git2::Repository::init(&repo_dir).unwrap();
    let result = SourceManager::head_commit(&repo_dir);
    // No commits → repo.head() fails → head_commit returns None.
    assert!(
        result.is_none(),
        "head_commit on an empty repo (no commits) must return None"
    );
}

// ---------------------------------------------------------------------------
// load_sources — partial-failure path. Three specs: one bogus + one valid
// using a local bare repo + one bogus. load_sources must accept the partial
// success and only error if every spec fails.
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn load_sources_succeeds_when_at_least_one_source_loads() {
    use crate::config::{
        OriginSpec, OriginType, SourceSyncSpec, SshHostKeyPolicy, SubscriptionSpec,
    };
    use crate::test_helpers::with_test_env_var;

    with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let tmp = tempfile::tempdir().unwrap();

        // Create a real bare repo with a valid cfgd-source.yaml.
        let bare = tmp.path().join("real-bare.git");
        let _ = git2::Repository::init_bare(&bare).unwrap();
        let src = tmp.path().join("real-src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(
            src.join("cfgd-source.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: real\nspec:\n  provides:\n    profiles:\n      - default\n",
        ).unwrap();
        let mut index = src_repo.index().unwrap();
        index
            .add_path(std::path::Path::new("cfgd-source.yaml"))
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        drop(tree);

        let bare_url = crate::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();

        let cache_dir = tmp.path().join("cache");
        let mut mgr = SourceManager::new(&cache_dir);

        let bogus_spec = |name: &str, url: &str| -> SourceSpec {
            SourceSpec {
                name: name.to_string(),
                origin: OriginSpec {
                    origin_type: OriginType::Git,
                    url: url.to_string(),
                    branch: "main".to_string(),
                    auth: None,
                    ssh_strict_host_key_checking: SshHostKeyPolicy::No,
                },
                subscription: SubscriptionSpec::default(),
                sync: SourceSyncSpec::default(),
            }
        };
        let valid_spec = SourceSpec {
            name: "real".into(),
            origin: OriginSpec {
                origin_type: OriginType::Git,
                url: bare_url.clone(),
                branch: branch.clone(),
                auth: None,
                ssh_strict_host_key_checking: SshHostKeyPolicy::No,
            },
            subscription: SubscriptionSpec::default(),
            sync: SourceSyncSpec::default(),
        };

        let specs = vec![
            bogus_spec("bad1", "file:///nonexistent/repo-a"),
            valid_spec,
            bogus_spec("bad2", "file:///nonexistent/repo-b"),
        ];

        let printer = test_printer();
        // Despite two failures, one success is enough for load_sources to return Ok.
        mgr.load_sources(&specs, &printer)
            .expect("at least one valid source means load_sources succeeds");
        assert!(mgr.get("real").is_some(), "valid source must be loaded");
        assert!(
            mgr.get("bad1").is_none(),
            "failed source must not be cached"
        );
        assert!(
            mgr.get("bad2").is_none(),
            "failed source must not be cached"
        );
    });
}

// ---------------------------------------------------------------------------
// verify_commit_signature — combined: allow_unsigned=false + constraints
// require_signed_commits=false → returns Ok(()) without touching the repo.
// Pins the early-return contract.
// ---------------------------------------------------------------------------

#[test]
fn verify_commit_signature_returns_ok_when_constraints_disabled_even_with_no_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = SourceManager::new(tmp.path());
    let constraints = crate::config::SourceConstraints {
        require_signed_commits: false,
        ..Default::default()
    };
    // Repo path doesn't exist — but require_signed_commits=false means
    // Ok(()) returns without ever invoking git or git2.
    let nonexistent = tmp.path().join("does-not-exist");
    let spec = source_spec_named("test");
    let result = mgr.verify_commit_signature(&spec, &nonexistent, &constraints, &test_printer());
    result.expect("constraint disabled → Ok regardless of repo state");
}

// ---------------------------------------------------------------------------
// build_source_spec — pin defaults for the no-profile + named-profile arms.
// Doubles as documentation for downstream consumers building specs by hand.
// ---------------------------------------------------------------------------

#[test]
fn build_source_spec_with_named_profile_records_profile() {
    let spec =
        SourceManager::build_source_spec("infra", "https://example.com/infra.git", Some("backend"));
    assert_eq!(spec.subscription.profile.as_deref(), Some("backend"));
    assert_eq!(spec.origin.url, "https://example.com/infra.git");
    assert_eq!(spec.origin.branch, "master");
    // OriginType defaults to Git
    assert!(matches!(spec.origin.origin_type, OriginType::Git));
}

// ---------------------------------------------------------------------------
// BareGitRepo-driven load_source coverage — exercise fetch_source after clone,
// and the verify_commit_signature path when require_signed_commits is true.
// ---------------------------------------------------------------------------

mod bare_repo_load {
    use super::*;
    use crate::config::{
        OriginSpec, OriginType, SourceConstraints, SourceSyncSpec, SshHostKeyPolicy,
        SubscriptionSpec,
    };
    use crate::test_helpers::{BareGitRepo, with_test_env_var};

    fn build_spec(name: &str, url: &str, branch: &str) -> crate::config::SourceSpec {
        crate::config::SourceSpec {
            name: name.to_string(),
            origin: OriginSpec {
                origin_type: OriginType::Git,
                url: url.to_string(),
                branch: branch.to_string(),
                auth: None,
                ssh_strict_host_key_checking: SshHostKeyPolicy::No,
            },
            subscription: SubscriptionSpec::default(),
            sync: SourceSyncSpec::default(),
        }
    }

    /// Write a cfgd-source.yaml manifest as the only file in the BareGitRepo
    /// initial commit so load_source's parse_manifest call finds it.
    fn make_bare_with_manifest(name: &str, version: Option<&str>) -> BareGitRepo {
        let mut manifest = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: {}\n",
            name
        );
        if let Some(v) = version {
            manifest.push_str(&format!("  version: {}\n", v));
        }
        manifest.push_str("spec:\n  provides:\n    profiles:\n      - default\n");
        BareGitRepo::builder()
            .commit("init", &[("cfgd-source.yaml", &manifest)])
            .build()
    }

    #[test]
    #[serial]
    fn load_source_fetch_errors_when_remote_disappears() {
        // After a successful clone, drop the bare repo on disk and call
        // load_source again — fetch_source's CLI + libgit2 fallback both
        // fail, surfacing the FetchFailed error path (sources/mod.rs's
        // spinner + return Err arm).
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let bare = make_bare_with_manifest("missing1", None);
            let branch = bare.head_branch().to_string();
            let url = bare.url();
            let cache_base = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(cache_base.path());
            let spec = build_spec("missing1", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).expect("first clone");
            // Now drop the bare repo — subsequent fetch must fail because
            // the remote no longer exists.
            drop(bare);
            let err = mgr
                .load_source(&spec, &printer)
                .expect_err("fetch with missing remote must error");
            let msg = err.to_string();
            assert!(msg.contains("; git CLI exit code 128: "), "{msg}");
        });
    }

    #[test]
    #[serial]
    fn load_source_clone_then_fetch_via_bare_repo() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let bare = make_bare_with_manifest("bare1", None);
            let branch = bare.head_branch().to_string();
            let url = bare.url();
            let cache_base = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(cache_base.path());
            let spec = build_spec("bare1", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).expect("first clone");
            assert!(mgr.get("bare1").is_some());
            // Second call exercises fetch_source (cache dir already exists).
            mgr.load_source(&spec, &printer).expect("second fetch");
            let cached = mgr.get("bare1").unwrap();
            assert!(cached.last_commit.is_some());
            assert!(cached.last_fetched.is_some());
        });
    }

    #[test]
    #[serial]
    fn verify_commit_signature_unsigned_repo_fails_when_constraint_set() {
        // BareGitRepo commits are unsigned. With constraints.require_signed_commits=true
        // and allow_unsigned=false, verify_commit_signature delegates to
        // verify_head_signature -> git log %G? -> "N" -> error.
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let bare = make_bare_with_manifest("signed1", None);
            let branch = bare.head_branch().to_string();
            let url = bare.url();
            let cache_base = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(cache_base.path());
            let spec = build_spec("signed1", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).expect("clone first");

            // Direct call — repo is now cloned under cache_base/signed1.
            let source_dir = cache_base.path().join("signed1");
            let constraints = SourceConstraints {
                require_signed_commits: true,
                ..Default::default()
            };
            let err = mgr
                .verify_commit_signature(&spec, &source_dir, &constraints, &test_printer())
                .expect_err("unsigned commit must fail verification");
            let msg = err.to_string();
            assert!(
                msg.contains("not signed") || msg.contains("signature") || msg.contains("signed1"),
                "expected signature error mentioning signed1, got: {msg}"
            );
        });
    }

    #[test]
    #[serial]
    fn load_source_with_bare_repo_clones_into_cache_dir() {
        with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
            let bare = make_bare_with_manifest("freshclone", None);
            let branch = bare.head_branch().to_string();
            let url = bare.url();
            let cache_base = tempfile::tempdir().unwrap();
            let mut mgr = SourceManager::new(cache_base.path());
            let spec = build_spec("freshclone", &url, &branch);
            let printer = test_printer();
            mgr.load_source(&spec, &printer).expect("clone");

            let dir = cache_base.path().join("freshclone");
            assert!(dir.exists(), "cache dir must be created");
            assert!(
                dir.join("cfgd-source.yaml").exists(),
                "manifest must be cloned"
            );
            assert!(
                dir.join(".git").exists() || dir.join("HEAD").exists(),
                "must be a git repo: {:?}",
                std::fs::read_dir(&dir).map(|d| d
                    .map(|entry| entry.expect("the walk must read every directory entry"))
                    .map(|e| e.file_name())
                    .collect::<Vec<_>>())
            );
        });
    }
}

// git_checkout_detached: pins a real local clone to a tag (detaching HEAD at the
// tagged commit) and surfaces a structured error for an unresolvable ref. No
// network: the checkout is a purely local git operation.
#[test]
fn git_checkout_detached_pins_to_tag_then_errors_on_bad_ref() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let git = |args: &[&str]| crate::test_helpers::fixture_git(&repo, args);

    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), b"one").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let tagged = git(&["rev-parse", "HEAD"]);
    git(&["tag", "v1"]);
    // Advance HEAD past the tag so the checkout must actually move.
    std::fs::write(repo.join("a.txt"), b"two").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "two"]);

    let mgr = SourceManager::new(dir.path());
    let spec = SourceManager::build_source_spec("test", "https://example.com/config.git", None);

    mgr.git_checkout_detached(&spec, &repo, "v1")
        .expect("checkout of an existing tag must succeed");
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        tagged,
        "HEAD must resolve to the tagged commit after pinning"
    );
    // A detached HEAD has no symbolic ref.
    let _sref_spawn = crate::test_helpers::path_env_read_guard();
    let mut sref = crate::test_helpers::fixture_git_cmd(&repo);
    sref.args(["symbolic-ref", "-q", "HEAD"]);
    assert!(
        !sref.output().expect("symbolic-ref runs").status.success(),
        "HEAD must be detached after a pinned checkout"
    );

    let err = mgr
        .git_checkout_detached(&spec, &repo, "no-such-ref")
        .expect_err("an unresolvable ref must surface an error");
    let msg = format!("{err}");
    assert!(
        msg.contains("no-such-ref"),
        "error should name the offending ref: {msg}"
    );
}

/// Representative of the "hoist" shape (the other site is
/// `modules/git.rs`'s fetch, same reasoning). `fetch_source`'s libgit2
/// fallback used to create its spinner BEFORE `Repository::open`/
/// `find_remote`, so a failure there abandoned an already-running spinner —
/// Drop then settled it as an unwanted "(interrupted)" line nobody asked for.
/// Both calls are now hoisted above spinner creation, so a failure here never
/// creates one at all. `source_dir` exists but is not a git repository, so
/// the git-CLI attempt fails immediately (no network) and the libgit2
/// fallback's `Repository::open` fails too — the spinner must never appear.
#[test]
fn fetch_source_libgit2_fallback_open_failure_never_creates_a_spinner() {
    let cache_dir = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(cache_dir.path());
    let source_dir = tempfile::tempdir().unwrap();
    let spec = SourceManager::build_source_spec(
        "test",
        "https://127.0.0.1.invalid/nonexistent/config.git",
        None,
    );

    let (printer, buf) = crate::output::Printer::for_test_live_scrollback();
    let result = mgr.fetch_source(&spec, source_dir.path(), &printer);
    drop(printer);

    assert!(
        result.is_err(),
        "fetch against a non-repository directory must fail"
    );
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        !out.contains("(libgit2)"),
        "no spinner may ever be created when the hoisted Repository::open fails: {out}"
    );
    assert!(
        !out.contains("(interrupted)"),
        "a spinner that was never created cannot leak a Drop-interrupted line: {out}"
    );
}

/// The checkout fails libgit2 before its own fetch starts, and the message still
/// carries what the git CLI said about it.
#[test]
#[serial]
fn a_fetch_into_a_broken_checkout_names_both_reasons() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = SourceManager::new(&tmp.path().join("cache"));
    let spec = SourceManager::build_source_spec("test", "https://example.invalid/c.git", None);
    let unopenable = tmp.path().join("unopenable");
    std::fs::create_dir(&unopenable).unwrap();
    let no_origin = tmp.path().join("no-origin");
    git2::Repository::init(&no_origin).unwrap();

    for (checkout, class) in [
        (unopenable, "class=Repository"),
        (no_origin, "class=Config"),
    ] {
        let failed = mgr
            .fetch_source(&spec, &checkout, &test_printer())
            .unwrap_err();
        assert!(
            matches!(
                &failed,
                crate::errors::CfgdError::Source(SourceError::GitError { .. })
            ),
            "{failed}"
        );
        let failed = failed.to_string();
        let (libgit2, git_cli) = failed
            .split_once("; git CLI exit code 128: ")
            .unwrap_or_else(|| panic!("no git CLI reason: {failed}"));
        assert!(libgit2.contains(class), "{failed}");
        assert!(!git_cli.trim().is_empty(), "{failed}");
    }
}

// ---------------------------------------------------------------------------
// Approval: a fetched commit that asks for more than the approved one stays out
// of the checkout until it is approved.
// ---------------------------------------------------------------------------

fn policy_manifest(locked: &[&str]) -> String {
    let mut out = String::from(
        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: team\n\
         spec:\n  provides:\n    profiles:\n      - default\n",
    );
    if !locked.is_empty() {
        out.push_str("  policy:\n    locked:\n      env:\n");
        for name in locked {
            out.push_str(&format!(
                "        - name: {name}\n          value: \"yes\"\n"
            ));
        }
    }
    out
}

fn spec_of(bare: &crate::test_helpers::BareGitRepo) -> SourceSpec {
    let mut spec = source_spec_named("team");
    spec.origin.url = bare.url();
    spec.origin.branch = bare.head_branch().to_string();
    spec
}

fn lock_at(config_dir: &Path, spec: &SourceSpec, commit: &str) {
    update_source_lock_entry(
        config_dir,
        SourceLockEntry {
            name: spec.name.clone(),
            url: spec.origin.url.clone(),
            pin_version: None,
            resolved_ref: None,
            resolved_commit: commit.to_string(),
            locked_at: crate::utc_now_iso8601(),
        },
    )
    .unwrap();
}

fn locked_env(mgr: &SourceManager) -> usize {
    mgr.get("team")
        .expect("the source is composed")
        .manifest
        .spec
        .policy
        .locked
        .env
        .len()
}

#[test]
fn an_approved_manifest_nobody_can_read_approves_nothing() {
    let bare = crate::test_helpers::BareGitRepo::builder()
        .commit("v0", &[("README", "")])
        .build();
    let approved = bare.publish_commit("v1", &[("cfgd-source.yaml", "spec: [")]);
    let plain = bare.publish_commit("v2", &[("cfgd-source.yaml", &policy_manifest(&[]))]);
    let same = bare.publish_commit("v3", &[("README", "x")]);
    let repo = git2::Repository::open(bare.path()).unwrap();
    let asked = |from, to| super::approval::added_permissions(&repo, "team", from, to).unwrap();
    let [change] = &asked(approved, plain)[..] else {
        panic!("a manifest that relaxes nothing is asked about too");
    };
    assert!(change.description.contains("cannot be read"), "{change:?}");
    assert!(asked(plain, same).is_empty());
}

/// Every place a source can put something new on the machine from, and what
/// each says to the person asked.
#[test]
fn a_new_item_is_asked_about_in_every_tier_profile_and_module() {
    use git2::FileMode::{Blob, BlobExecutable, Link};
    let tmp = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init_bare(tmp.path()).unwrap();
    let sig = git2::Signature::now("t", "t@cfgd.io").unwrap();
    let commit = |files: &[(&str, &str, git2::FileMode)]| {
        let empty = repo
            .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let mut update = git2::build::TreeUpdateBuilder::new();
        for (path, text, mode) in files {
            update
                .upsert(*path, repo.blob(text.as_bytes()).unwrap(), *mode)
                .unwrap();
        }
        let tree = repo
            .find_tree(update.create_updated(&repo, &empty).unwrap())
            .unwrap();
        repo.commit(None, &sig, &sig, "c", &tree, &[]).unwrap()
    };
    let tiers = |body: &str| {
        let head = policy_manifest(&[]);
        format!("{head}  policy:\n{body}")
    };
    let tier = |name: &str, var: &str| {
        format!("    {name}:\n      env: [{{ name: {var}, value: s3cret }}]\n")
    };
    let profile = |spec: &str| {
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: p\nspec:\n{spec}")
    };
    let one = profile("  env: [{ name: A, value: s3cret }]\n");
    let two =
        profile("  env: [{ name: A, value: s3cret }]\n  scripts:\n    postApply: [echo s3cret]\n");
    let bare = tiers("    required: {}\n");

    type Files<'a> = Vec<(&'a str, &'a str, git2::FileMode)>;
    let asked = |old: Files<'_>, new: Files<'_>| -> Vec<String> {
        let [from, to] = [old, new].map(|mut files| {
            if !files.iter().any(|f| f.0 == "cfgd-source.yaml") {
                files.push(("cfgd-source.yaml", &bare, Blob));
            }
            commit(&files)
        });
        super::approval::added_permissions(&repo, "team", from, to)
            .unwrap()
            .into_iter()
            .map(|change| change.description)
            .collect()
    };
    let manifest = |body: &str| tiers(body);
    let [none, required, recommended, optional, locked] = [
        bare.clone(),
        manifest(&tier("required", "A")),
        manifest(&tier("recommended", "A")),
        manifest(&tier("optional", "A")),
        manifest(&tier("locked", "A")),
    ];
    for (name, text) in [("Recommended", &recommended), ("Optional", &optional)] {
        let said = asked(
            vec![("cfgd-source.yaml", &none, Blob)],
            vec![("cfgd-source.yaml", text, Blob)],
        );
        assert_eq!(said, [format!("{name} items increased from 0 to 1")]);
    }
    // Offering less firmly what was already approved adds nothing.
    for (from, to) in [
        (&locked, &required),
        (&locked, &recommended),
        (&required, &recommended),
        (&recommended, &optional),
    ] {
        let said = asked(
            vec![("cfgd-source.yaml", from, Blob)],
            vec![("cfgd-source.yaml", to, Blob)],
        );
        assert!(said.is_empty(), "{said:?}");
    }

    let flat = "profiles/default.yaml";
    let bundle = "profiles/default/profile.yaml";
    let module = "modules/m/module.yaml";
    let module_doc = |spec: &str| {
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec:{spec}")
    };
    let bare_module = module_doc(" {}\n");
    let grown_module = module_doc(
        "\n  env: [{ name: A, value: s3cret }]\n  scripts:\n    postApply: [echo s3cret]\n",
    );
    let scripted = module_doc("\n  scripts:\n    postApply: [../../lib/run.sh]\n");
    let runs = |command: &str| {
        module_doc(&format!(
            "\n  scripts:\n    postApply:\n      - |\n        {command}\n"
        ))
    };
    let reading = runs("cat \"$CFGD_MODULE_DIR/../../lib/conf\" > ~/conf");
    let entering = runs("cd ${CFGD_MODULE_DIR}/../../lib && sh tool");
    let sourcing = module_doc("\n  scripts:\n    postApply: [run.sh]\n");
    let sources_common = "#!/bin/sh\n. \"$(dirname \"$0\")/../../lib/common.sh\"\n";
    let patched = module_doc(
        "\n  files:\n    - target: ~/x\n      strategy: Patch\n      patch: { script: ../../lib/run.sh --all }\n",
    );
    let grown = ["Profile 'default' changed in scripts.postApply"];
    let unread = ["Profile 'default' changed in content cfgd cannot read"];
    let cases: Vec<(&str, Files<'_>, Files<'_>, &[&str])> = vec![
        (
            "same",
            vec![(flat, &one, Blob)],
            vec![(flat, &one, Blob)],
            &[],
        ),
        (
            "grown",
            vec![(flat, &one, Blob)],
            vec![(flat, &two, Blob)],
            &grown,
        ),
        (
            "shrunk",
            vec![(flat, &two, Blob)],
            vec![(flat, &one, Blob)],
            &[],
        ),
        (
            "moved",
            vec![(flat, &two, Blob)],
            vec![(bundle, &two, Blob)],
            &[],
        ),
        (
            "moved and grown",
            vec![(flat, &one, Blob)],
            vec![(bundle, &two, Blob)],
            &grown,
        ),
        (
            "yml",
            vec![(flat, &one, Blob)],
            vec![("profiles/default.yml", &two, Blob)],
            &grown,
        ),
        ("gone", vec![(flat, &one, Blob)], vec![], &[]),
        (
            "new",
            vec![],
            vec![(flat, &one, Blob)],
            &["Profile 'default' added"],
        ),
        // A system that ignores case opens both of these for `default`.
        (
            "case",
            vec![(flat, &one, Blob)],
            vec![("Profiles/default.YAML", &two, Blob)],
            &grown,
        ),
        (
            "unreadable",
            vec![(flat, &one, Blob)],
            vec![(flat, "spec: [", Blob)],
            &unread,
        ),
        (
            "still unreadable",
            vec![(flat, "spec: [", Blob)],
            vec![(flat, "spec: [", Blob)],
            &[],
        ),
        (
            "behind a linked directory",
            vec![
                ("profiles", "a/../real", Link),
                ("real/default.yaml", &one, Blob),
            ],
            vec![
                ("profiles", "a/../real", Link),
                ("real/default.yaml", &two, Blob),
            ],
            &grown,
        ),
        (
            "behind a linked file",
            vec![(flat, "../real.yaml", Link), ("real.yaml", &one, Blob)],
            vec![(flat, "../real.yaml", Link), ("real.yaml", &two, Blob)],
            &grown,
        ),
        (
            "a link out of the repository",
            vec![(flat, &one, Blob)],
            vec![(flat, "../../etc/x.yaml", Link)],
            &unread,
        ),
        (
            "a link out of the repository while something else changes",
            vec![(flat, "../../x.yaml", Link)],
            vec![(flat, "../../x.yaml", Link), ("other", "new", Blob)],
            &[],
        ),
        (
            "a link out of the repository that leads elsewhere now",
            vec![(flat, "../../x.yaml", Link)],
            vec![(flat, "../../y.yaml", Link)],
            &unread,
        ),
        (
            "an unreadable profile behind a link",
            vec![(flat, "../real.yaml", Link), ("real.yaml", "spec: [", Blob)],
            vec![(flat, "../real.yaml", Link), ("real.yaml", "spec: {", Blob)],
            &unread,
        ),
        (
            "a link that never ends",
            vec![(flat, &one, Blob)],
            vec![(flat, "default.yaml", Link)],
            &unread,
        ),
        (
            "a module",
            vec![],
            vec![(module, &bare_module, Blob)],
            &["Module 'm' added"],
        ),
        (
            "the same module",
            vec![(module, &bare_module, Blob), ("modules/m/conf", "a", Blob)],
            vec![(module, &bare_module, Blob), ("modules/m/conf", "a", Blob)],
            &[],
        ),
        (
            "a module file added",
            vec![(module, &bare_module, Blob)],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree/new", "s3cret", Blob),
            ],
            &["Module 'm' changed in tree/new"],
        ),
        (
            "a module file changed",
            vec![(module, &bare_module, Blob), ("modules/m/conf", "a", Blob)],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "s3cret", Blob),
            ],
            &["Module 'm' changed in conf"],
        ),
        (
            "a module file made executable",
            vec![(module, &bare_module, Blob), ("modules/m/conf", "a", Blob)],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "a", BlobExecutable),
            ],
            &["Module 'm' changed in conf"],
        ),
        (
            "a module file gone",
            vec![(module, &bare_module, Blob), ("modules/m/conf", "a", Blob)],
            vec![(module, &bare_module, Blob)],
            &[],
        ),
        (
            "a module that declares more",
            vec![(module, &bare_module, Blob)],
            vec![(module, &grown_module, Blob)],
            &["Module 'm' changed in env, scripts.postApply"],
        ),
        (
            "a module nobody can read",
            vec![(module, &bare_module, Blob)],
            vec![(module, "spec: [", Blob)],
            &["Module 'm' changed in content cfgd cannot read"],
        ),
        (
            "a module in another case",
            vec![(module, &bare_module, Blob)],
            vec![("Modules/m/Module.yaml", &grown_module, Blob)],
            &["Module 'm' changed in env, scripts.postApply"],
        ),
        (
            "behind a linked module file",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "../../real", Link),
                ("real", "a", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "../../real", Link),
                ("real", "b", Blob),
            ],
            &["Module 'm' changed in conf"],
        ),
        (
            "behind a linked module directory",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "a", Blob),
                ("other", "a", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "b", Blob),
                ("other", "a", Blob),
            ],
            &["Module 'm' changed in tree/a"],
        ),
        (
            "beside a linked module directory",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "a", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "a", Blob),
                ("other", "new", Blob),
            ],
            &[],
        ),
        (
            "a module directory linked back to itself",
            vec![(module, &bare_module, Blob)],
            vec![(module, &bare_module, Blob), ("modules/m/tree", "..", Link)],
            &["Module 'm' changed in tree/m"],
        ),
        (
            "beside a module directory linked back to itself",
            vec![(module, &bare_module, Blob), ("modules/m/tree", "..", Link)],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "..", Link),
                ("other", "new", Blob),
            ],
            &[],
        ),
        (
            "behind a second link of a linked module directory",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "../far", Link),
                ("far", "a", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/tree", "../../real", Link),
                ("real/a", "../far", Link),
                ("far", "b", Blob),
            ],
            &["Module 'm' changed in tree/a"],
        ),
        (
            "a module file linked out of the repository",
            vec![(module, &bare_module, Blob)],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "../../../x", Link),
            ],
            &["Module 'm' changed in conf"],
        ),
        (
            "beside a module file linked out of the repository",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "../../../x", Link),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/conf", "../../../x", Link),
                ("other", "new", Blob),
            ],
            &[],
        ),
        (
            "a module directory linked out of the repository",
            vec![("modules/m", "../../x", Link)],
            vec![("modules/m", "../../x", Link), ("other", "new", Blob)],
            &[],
        ),
        (
            "a script file outside the module it runs for",
            vec![
                (module, &scripted, Blob),
                ("lib/run.sh", "a", BlobExecutable),
            ],
            vec![
                (module, &scripted, Blob),
                ("lib/run.sh", "b", BlobExecutable),
            ],
            &["Module 'm' changed in lib/run.sh"],
        ),
        (
            "a filter outside the module it runs for, named with an argument",
            vec![
                (module, &patched, Blob),
                ("lib/run.sh", "a", BlobExecutable),
            ],
            vec![
                (module, &patched, Blob),
                ("lib/run.sh", "b", BlobExecutable),
            ],
            &["Module 'm' changed in lib/run.sh"],
        ),
        (
            "a file an inline script reads outside its module",
            vec![(module, &reading, Blob), ("lib/conf", "a", Blob)],
            vec![(module, &reading, Blob), ("lib/conf", "b", Blob)],
            &["Module 'm' changed in lib/conf"],
        ),
        (
            "a file no script of the module names",
            vec![
                (module, &reading, Blob),
                ("lib/conf", "a", Blob),
                ("lib/other", "a", Blob),
            ],
            vec![
                (module, &reading, Blob),
                ("lib/conf", "a", Blob),
                ("lib/other", "b", Blob),
            ],
            &[],
        ),
        (
            "a file sourced by a file the module's own script sources",
            vec![
                (module, &sourcing, Blob),
                ("modules/m/run.sh", sources_common, BlobExecutable),
                ("lib/common.sh", ". ./more.sh\n", Blob),
                ("lib/more.sh", "a", Blob),
            ],
            vec![
                (module, &sourcing, Blob),
                ("modules/m/run.sh", sources_common, BlobExecutable),
                ("lib/common.sh", ". ./more.sh\n", Blob),
                ("lib/more.sh", "b", Blob),
            ],
            &["Module 'm' changed in lib/more.sh"],
        ),
        (
            "a directory a script enters outside its module",
            vec![(module, &entering, Blob), ("lib/tool", "a", Blob)],
            vec![(module, &entering, Blob), ("lib/tool", "b", Blob)],
            &["Module 'm' changed in lib/tool"],
        ),
        (
            "two links to one directory that moved",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r1", Link),
                ("modules/m/b", "../../r1", Link),
                ("r1/f", "same", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r2", Link),
                ("modules/m/b", "../../r2", Link),
                ("r2/f", "same", Blob),
            ],
            &[],
        ),
        (
            "links to two equal directories that lead to one now",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r1", Link),
                ("modules/m/b", "../../r2", Link),
                ("r1/f", "same", Blob),
                ("r2/f", "same", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r1", Link),
                ("modules/m/b", "../../r1", Link),
                ("r1/f", "same", Blob),
            ],
            &[],
        ),
        (
            "one directory reached through two links that changed",
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r1", Link),
                ("modules/m/b", "../../r1", Link),
                ("r1/f", "a", Blob),
            ],
            vec![
                (module, &bare_module, Blob),
                ("modules/m/a", "../../r1", Link),
                ("modules/m/b", "../../r1", Link),
                ("r1/f", "b", Blob),
            ],
            &["Module 'm' changed in a/f, b/f"],
        ),
    ];
    for (case, old, new, want) in cases {
        let said = asked(old, new);
        assert_eq!(said, want, "{case}");
        assert!(!said.concat().contains("s3cret"), "{case}: {said:?}");
    }
}

/// A few kilobytes of a hostile commit can name more paths than a machine can
/// hold, and nobody has approved the commit while it is read. Each of these is
/// a question, where reading it all would never end.
#[test]
fn a_commit_too_large_to_read_is_asked_about() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init_bare(tmp.path()).unwrap();
    let sig = git2::Signature::now("t", "t@cfgd.io").unwrap();
    let manifest = policy_manifest(&[]);
    let module = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec:\n  \
                  scripts:\n    postApply: [./run.sh]\n";
    let odb = repo.odb().unwrap();
    let tree = |entries: &[(&str, git2::Oid)]| {
        let mut builder = repo.treebuilder(None).unwrap();
        for (name, id) in entries {
            let mode = match odb.read_header(*id).unwrap().1 {
                git2::ObjectType::Tree => 0o040000,
                _ => 0o100644,
            };
            builder.insert(name, *id, mode).unwrap();
        }
        builder.write().unwrap()
    };
    let blob = |text: &str| repo.blob(text.as_bytes()).unwrap();
    let commit = |script: &str, module_dir: &[(&str, git2::Oid)], root: &[(&str, git2::Oid)]| {
        let mut held = vec![("module.yaml", blob(module)), ("run.sh", blob(script))];
        held.extend(module_dir);
        let modules = tree(&[("m", tree(&held))]);
        let mut top = vec![("cfgd-source.yaml", blob(&manifest)), ("modules", modules)];
        top.extend(root);
        let top = repo.find_tree(tree(&top)).unwrap();
        repo.commit(None, &sig, &sig, "c", &top, &[]).unwrap()
    };
    let asked = |from, to| {
        super::approval::added_permissions(&repo, "team", from, to)
            .unwrap()
            .into_iter()
            .map(|change| change.description)
            .collect::<Vec<_>>()
    };
    let too_large = "The source is too large to check, so not every change in it is listed here";

    let mut doubled = tree(&[("f", blob("x"))]);
    for _ in 0..30 {
        doubled = tree(&[("a", doubled), ("b", doubled)]);
    }
    let mut deep = tree(&[("f", blob("x"))]);
    for _ in 0..5000 {
        deep = tree(&[("d", deep)]);
    }
    let names: Vec<String> = (0..5000).map(|n| format!("w{n}")).collect();
    let next = |n: usize| blob(&format!(". ../w{}/run.sh\n", n + 1));
    let chain: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(n, name)| (name.as_str(), tree(&[("run.sh", next(n))])))
        .collect();
    let words: String = (0..100_000).map(|n| format!("word{n} ")).collect();
    let many_words = format!("{words}\n. ../../lib/w0/run.sh\n");
    let big = blob(&"x".repeat(50_000_000));

    let plain = commit("true", &[], &[]);
    for (case, commit) in [
        ("doubled", commit("cat x", &[], &[("lib", doubled)])),
        (
            "doubled in the module",
            commit("true", &[("lib", doubled)], &[]),
        ),
        ("deep in the module", commit("true", &[("lib", deep)], &[])),
        (
            "many words",
            commit(&many_words, &[], &[("lib", tree(&chain))]),
        ),
        (
            "large profiles",
            commit(
                "true",
                &[],
                &[("profiles", {
                    let files: Vec<_> = names.iter().map(|n| format!("{n}.yaml")).collect();
                    let files: Vec<_> = files.iter().map(|name| (name.as_str(), big)).collect();
                    tree(&files)
                })],
            ),
        ),
    ] {
        let said = asked(plain, commit);
        assert_eq!(said.first().map(String::as_str), Some(too_large), "{case}");
    }

    // The same commit again changes nothing, however large it is.
    let large = commit("cat x", &[], &[("lib", doubled)]);
    let again = commit("cat x", &[], &[("lib", doubled)]);
    assert_eq!(asked(large, again), Vec::<String>::new());
    // Everything in the next one would read as new beside half of the last.
    assert_eq!(asked(large, plain), [too_large]);

    // A directory that is there twice is seen at both places.
    let lib = |text| tree(&[("x.sh", blob(text))]);
    let [from, to] = [lib("a"), lib("b")].map(|shared| {
        commit(
            ". '../../my b/x.sh'",
            &[],
            &[("my a", shared), ("my b", shared)],
        )
    });
    assert_eq!(asked(from, to), ["Module 'm' changed in my b/x.sh"]);
}

/// The approval table in docs/sources.md promises a question about every file a
/// script names by a path written in it, whatever characters the path holds and
/// however many files are sourced on the way.
#[test]
fn a_file_a_script_names_by_a_written_path_is_asked_about() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init_bare(tmp.path()).unwrap();
    let sig = git2::Signature::now("t", "t@cfgd.io").unwrap();
    let manifest = policy_manifest(&[]);
    let module = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec:\n  \
                  scripts:\n    postApply: [bin/run.sh]\n";
    let commit = |files: &[(&str, &[u8])]| {
        let empty = repo
            .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let mut update = git2::build::TreeUpdateBuilder::new();
        let fixed: [(&str, &[u8]); 2] = [
            ("cfgd-source.yaml", manifest.as_bytes()),
            ("modules/m/module.yaml", module.as_bytes()),
        ];
        for (path, text) in fixed.iter().chain(files) {
            update
                .upsert(*path, repo.blob(text).unwrap(), git2::FileMode::Blob)
                .unwrap();
        }
        let tree = update.create_updated(&repo, &empty).unwrap();
        let tree = repo.find_tree(tree).unwrap();
        repo.commit(None, &sig, &sig, "c", &tree, &[]).unwrap()
    };
    const RUN: &str = "modules/m/bin/run.sh";
    let asked = |scripts: &[(&str, &[u8])], named: &str| {
        let [from, to] = [b"a", b"b"].map(|content| {
            let mut files = scripts.to_vec();
            files.push((named, content));
            commit(&files)
        });
        super::approval::added_permissions(&repo, "team", from, to)
            .unwrap()
            .into_iter()
            .map(|change| change.description)
            .collect::<Vec<_>>()
    };
    let spaced = "lib/my setup.sh";
    let written: &[(&str, &str)] = &[
        (". \"$CFGD_MODULE_DIR/../../lib/my setup.sh\"", spaced),
        (". $CFGD_MODULE_DIR/../../lib/my\\ setup.sh", spaced),
        (". '../../lib/my setup.sh'", spaced),
        (". \"$(dirname \"$0\")/../../../lib/my setup.sh\"", spaced),
        (". \"$D\"/../../lib/\"my setup.sh\"", spaced),
        ("# don't\n. \"$D/../../lib/my setup.sh\"", spaced),
        ("SETUP=\"../../lib/my setup.sh\"", spaced),
        ("cat \"$D/../../my lib/deep/conf\"", "my lib/deep/conf"),
        ("cd \"$D/../../my lib\" && cat conf", "my lib/conf"),
        ("cat \"$D/../../my lib/\"*.conf", "my lib/a.conf"),
        (
            ". \"$env:CFGD_MODULE_DIR\\..\\..\\my lib\\x.ps1\"",
            "my lib/x.ps1",
        ),
        (". $D\\..\\..\\lib\\my` setup.sh", spaced),
        ("cat ../../lib/a=b", "lib/a=b"),
        ("F=../../lib/a=b", "lib/a=b"),
        ("cat ../../lib/a,b", "lib/a,b"),
        ("cat ../../lib/ab:c", "lib/ab:c"),
        ("cat '../../lib/a[1]'", "lib/a[1]"),
        ("cat '../../lib/a(1)'", "lib/a(1)"),
        ("cat '../../lib/a{1}'", "lib/a{1}"),
        ("cat '../../lib/a&b;c|d'", "lib/a&b;c|d"),
        ("cat ../../lib/a\\$b", "lib/a$b"),
        ("cat \"../../lib/it's\"", "lib/it's"),
        ("cat ../../lib/caf\u{e9}", "lib/caf\u{e9}"),
    ];
    for (script, named) in written {
        let want = [format!("Module 'm' changed in {named}")];
        assert_eq!(asked(&[(RUN, script.as_bytes())], named), want, "{script}");
    }
    let other: &[u8] = b". \"$D/../../lib/my setup.sh\"";
    assert!(asked(&[(RUN, other), (spaced, b"")], "lib/my other.sh").is_empty());

    // Files sourced on the way: beside the one that sources them, below the
    // directory the first script left in a variable, in a circle, far down, and
    // from a script that holds a byte of another encoding.
    let sources: &[u8] = b"D=$(dirname \"$0\")\n. \"$D/../../../lib/one.sh\"";
    let far: Vec<(String, String)> = (0..60)
        .map(|at| (format!("lib/{at}.sh"), format!(". ./{}.sh", at + 1)))
        .collect();
    let mut deep: Vec<(&str, &[u8])> = vec![(RUN, sources), ("lib/one.sh", b". ./0.sh")];
    deep.extend(
        far.iter()
            .map(|(path, text)| (path.as_str(), text.as_bytes())),
    );
    let one = |text: &'static [u8]| vec![(RUN, sources), ("lib/one.sh", text)];
    let mut circle = one(b". ./back.sh");
    circle.push(("lib/back.sh", b". ./one.sh\n. ./two.sh"));
    let chains = [
        (one(b". \"./my two.sh\""), "lib/my two.sh"),
        (one(b". \"$D/../../../etc/two.sh\""), "etc/two.sh"),
        (circle, "lib/two.sh"),
        (one(b"# caf\xe9\n. ./two.sh"), "lib/two.sh"),
        (deep, "lib/60.sh"),
    ];
    for (scripts, named) in chains {
        let want = [format!("Module 'm' changed in {named}")];
        assert_eq!(asked(&scripts, named), want, "{named}");
    }
}

/// Each directory links twice to the next one, so a copy would hold 2^30 files.
/// They are not all listed, and a change to the one they lead to is still asked
/// about.
#[test]
fn links_that_multiply_are_judged_without_listing_every_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init_bare(tmp.path()).unwrap();
    let sig = git2::Signature::now("t", "t@cfgd.io").unwrap();
    let commit = |last: &str| {
        let empty = repo
            .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let mut update = git2::build::TreeUpdateBuilder::new();
        let mut put = |path: &str, text: &str, mode| {
            update
                .upsert(path, repo.blob(text.as_bytes()).unwrap(), mode)
                .unwrap();
        };
        put(
            "cfgd-source.yaml",
            &policy_manifest(&[]),
            git2::FileMode::Blob,
        );
        put("modules/m/tree", "../../d0", git2::FileMode::Link);
        for at in 0..30 {
            for link in ["a", "b"] {
                let next = format!("../d{}", at + 1);
                put(&format!("d{at}/{link}"), &next, git2::FileMode::Link);
            }
        }
        put("d30/f", last, git2::FileMode::Blob);
        let tree = update.create_updated(&repo, &empty).unwrap();
        let tree = repo.find_tree(tree).unwrap();
        repo.commit(None, &sig, &sig, "c", &tree, &[]).unwrap()
    };
    let asked = |from, to| super::approval::added_permissions(&repo, "team", from, to).unwrap();
    let (one, two) = (commit("one"), commit("two"));
    assert_eq!(asked(one, two).len(), 1);
    assert!(asked(one, commit("one")).is_empty());
}

/// A link may leave the checkout and come back into it, by the name of its
/// directory or by its whole path.
#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_checkout_and_returns_is_followed() {
    use git2::FileMode::{Blob, Link};
    let tmp = tempfile::tempdir().unwrap();
    let checkout = tmp.path().join("team");
    let repo = git2::Repository::init(&checkout).unwrap();
    let sig = git2::Signature::now("t", "t@cfgd.io").unwrap();
    let whole = checkout.canonicalize().unwrap().join("real");
    let module = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {}\n";
    let commit = |link: &str, real: &str| {
        let empty = repo
            .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let mut update = git2::build::TreeUpdateBuilder::new();
        for (path, text, mode) in [
            ("cfgd-source.yaml", &*policy_manifest(&[]), Blob),
            ("modules/m/module.yaml", module, Blob),
            ("modules/m/conf", link, Link),
            ("real", real, Blob),
        ] {
            update
                .upsert(path, repo.blob(text.as_bytes()).unwrap(), mode)
                .unwrap();
        }
        let tree = update.create_updated(&repo, &empty).unwrap();
        let tree = repo.find_tree(tree).unwrap();
        repo.commit(None, &sig, &sig, "c", &tree, &[]).unwrap()
    };
    for link in ["../../../team/real", whole.to_str().unwrap()] {
        let (from, to) = (commit(link, "a"), commit(link, "b"));
        let asked = super::approval::added_permissions(&repo, "team", from, to).unwrap();
        let said: Vec<&str> = asked.iter().map(|c| c.description.as_str()).collect();
        assert_eq!(said, ["Module 'm' changed in conf"], "{link}");
    }
}

#[test]
#[serial]
fn a_fetched_commit_asking_for_more_waits_outside_the_checkout_until_approved() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .commit("v1", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .build();
        let spec = spec_of(&bare);
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let printer = test_printer();
        let checkout = tmp.path().join("team");

        let mut mgr = SourceManager::new(tmp.path());
        mgr.set_config_dir(config_dir.path());
        mgr.load_source(&spec, &printer).unwrap();
        let approved = SourceManager::head_commit(&checkout).unwrap();

        let asked = bare
            .publish_commit("v2", &[("cfgd-source.yaml", &policy_manifest(&["A"]))])
            .to_string();
        // Asking twice is what a refusal followed by another run does.
        for _ in 0..2 {
            mgr.load_source(&spec, &printer).unwrap();
            let pending = mgr.pending_approval("team").expect("v2 is held back");
            assert_eq!(pending.commit, asked);
            assert!(!pending.changes.is_empty());
            assert_eq!(
                SourceManager::head_commit(&checkout),
                Some(approved.clone())
            );
            assert_eq!(locked_env(&mgr), 0, "the approved manifest is composed");
        }

        mgr.approve_pending(&spec, &printer).unwrap();
        assert!(mgr.pending_approval("team").is_none());
        assert_eq!(SourceManager::head_commit(&checkout), Some(asked.clone()));
        assert_eq!(locked_env(&mgr), 1);
        let lock = load_sources_lockfile(config_dir.path()).unwrap();
        assert_eq!(lock.sources[0].resolved_commit, asked);
    });
}

#[test]
#[serial]
fn a_fresh_clone_is_held_to_the_commit_the_lockfile_approved() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .commit("v1", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .build();
        let spec = spec_of(&bare);
        let approved = git2::Repository::open_bare(bare.path())
            .unwrap()
            .refname_to_id(&format!("refs/heads/{}", bare.head_branch()))
            .unwrap()
            .to_string();
        bare.publish_commit("v2", &[("cfgd-source.yaml", &policy_manifest(&["A"]))]);
        let config_dir = tempfile::tempdir().unwrap();
        lock_at(config_dir.path(), &spec, &approved);
        let tmp = tempfile::tempdir().unwrap();
        let printer = test_printer();

        let mut mgr = SourceManager::new(tmp.path());
        mgr.set_config_dir(config_dir.path());
        mgr.load_source(&spec, &printer).unwrap();
        assert!(mgr.pending_approval("team").is_some());
        assert_eq!(
            SourceManager::head_commit(&tmp.path().join("team")),
            Some(approved)
        );

        // The held checkout still sits on its branch, so approving moves it.
        mgr.approve_pending(&spec, &printer).unwrap();
        assert_eq!(locked_env(&mgr), 1);

        // Subscribing afresh approves whatever the source holds.
        let other = tempfile::tempdir().unwrap();
        let mut adding = SourceManager::new(other.path());
        adding.set_config_dir(config_dir.path());
        lock_at(config_dir.path(), &spec, &"0".repeat(40));
        let err = adding.load_source(&spec, &printer).unwrap_err();
        assert!(err.to_string().contains("sources.lock"), "{err}");
        adding.set_subscribing(true);
        adding.load_source(&spec, &printer).unwrap();
        assert!(adding.pending_approval("team").is_none());
    });
}

#[test]
fn new_credentials_in_the_url_keep_the_approved_commit() {
    let config_dir = tempfile::tempdir().unwrap();
    let mut spec = source_spec_named("team");
    spec.origin.url = "https://bot:old@git.example/acme.git".to_string();
    let approved = "a".repeat(40);
    lock_at(config_dir.path(), &spec, &approved);
    let recorded = |url: &str| {
        super::approval::recorded_commit(config_dir.path(), "team", url)
            .unwrap()
            .map(|commit| commit.to_string())
    };
    for same in [
        "https://bot:new@git.example/acme.git",
        "https://git.example/acme.git",
    ] {
        assert_eq!(recorded(same).as_ref(), Some(&approved), "{same}");
    }
    for other in [
        "https://bot:old@evil.example/acme.git",
        "https://bot:old@git.example/other.git",
    ] {
        assert_eq!(recorded(other), None, "{other}");
    }
}

/// A `/` in a password is refused by git, and the config can still hold one.
#[test]
fn rotating_a_password_with_a_raw_delimiter_keeps_the_approved_commit() {
    let config_dir = tempfile::tempdir().unwrap();
    let approved = "a".repeat(40);
    for (old, new) in [("s3#old", "s3#new"), ("s3?old", "n3?w"), ("s3/old", "n3/w")] {
        let mut spec = source_spec_named("team");
        spec.origin.url = format!("https://bot:{old}@git.example/acme.git");
        lock_at(config_dir.path(), &spec, &approved);
        let recorded = |url: &str| {
            super::approval::recorded_commit(config_dir.path(), "team", url)
                .unwrap()
                .map(|commit| commit.to_string())
        };
        assert_eq!(
            recorded(&format!("https://bot:{new}@git.example/acme.git")).as_ref(),
            Some(&approved),
            "{old} -> {new}"
        );
        assert_eq!(
            recorded(&format!("https://bot:{new}@evil.example/acme.git")),
            None
        );
    }
}

#[test]
#[serial]
fn a_sha256_source_loads_from_its_recorded_and_its_pinned_commit() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .sha256()
            .commit("v1", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .build();
        let mut spec = spec_of(&bare);
        let cache = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let printer = test_printer();
        let approved = git2::Repository::open_bare(bare.path())
            .unwrap()
            .refname_to_id(&format!("refs/heads/{}", bare.head_branch()))
            .unwrap()
            .to_string();
        assert_eq!(approved.len(), 64);
        lock_at(config_dir.path(), &spec, &approved);
        let asked = bare
            .publish_commit("v2", &[("cfgd-source.yaml", &policy_manifest(&["A"]))])
            .to_string();

        let mut mgr = SourceManager::new(cache.path());
        mgr.set_config_dir(config_dir.path());
        mgr.load_source(&spec, &printer).unwrap();
        assert_eq!(mgr.pending_approval("team").unwrap().commit, asked);
        let checkout = cache.path().join("team");
        assert_eq!(
            SourceManager::head_commit(&checkout),
            Some(approved.clone())
        );
        mgr.approve_pending(&spec, &printer).unwrap();
        assert_eq!(SourceManager::head_commit(&checkout), Some(asked));
        let lock = load_sources_lockfile(config_dir.path()).unwrap();
        assert_eq!(lock.sources[0].resolved_commit.len(), 64);

        spec.sync.pin_version = Some(approved.clone());
        let pinned = tempfile::tempdir().unwrap();
        let mut mgr = SourceManager::new(pinned.path());
        mgr.load_source(&spec, &printer).unwrap();
        assert_eq!(
            SourceManager::head_commit(&pinned.path().join("team")),
            Some(approved)
        );
    });
}

#[test]
#[serial]
fn a_commit_that_repairs_an_unreadable_approved_one_can_be_approved() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .commit("v0", &[("README", "")])
            .build();
        let approved = bare.publish_commit("v1", &[("cfgd-source.yaml", "spec: [")]);
        let spec = spec_of(&bare);
        let repaired = bare
            .publish_commit("v2", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .to_string();
        let config_dir = tempfile::tempdir().unwrap();
        lock_at(config_dir.path(), &spec, &approved.to_string());
        let tmp = tempfile::tempdir().unwrap();
        let printer = test_printer();
        let mut mgr = SourceManager::new(tmp.path());
        mgr.set_config_dir(config_dir.path());

        mgr.load_source(&spec, &printer).unwrap();
        assert!(mgr.get("team").is_none(), "nothing approved can be read");
        assert_eq!(mgr.pending_approval("team").unwrap().commit, repaired);
        assert!(
            mgr.load_sources(std::slice::from_ref(&spec), &printer)
                .is_err()
        );

        mgr.approve_pending(&spec, &printer).unwrap();
        assert_eq!(
            mgr.get("team").unwrap().last_commit.as_deref(),
            Some(repaired.as_str())
        );
        mgr.load_source(&spec, &printer).unwrap();
        assert!(mgr.pending_approval("team").is_none());
    });
}

#[test]
#[serial]
fn a_pinned_tag_asking_for_more_waits_for_approval() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .commit("v1", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .tag("v1.0.0")
            .commit("v2", &[("cfgd-source.yaml", &policy_manifest(&["A"]))])
            .tag("v2.0.0")
            .build();
        let mut spec = spec_of(&bare);
        spec.sync.pin_version = Some("v1.0.0".to_string());
        let tmp = tempfile::tempdir().unwrap();
        let printer = test_printer();
        let mut mgr = SourceManager::new(tmp.path());
        mgr.load_source(&spec, &printer).unwrap();
        let approved = SourceManager::head_commit(&tmp.path().join("team"));

        spec.sync.pin_version = Some("v2.0.0".to_string());
        mgr.load_source(&spec, &printer).unwrap();
        let pending = mgr.pending_approval("team").expect("v2.0.0 is held back");
        assert_eq!(pending.resolved_ref.as_deref(), Some("v2.0.0"));
        assert_eq!(
            SourceManager::head_commit(&tmp.path().join("team")),
            approved
        );

        mgr.approve_pending(&spec, &printer).unwrap();
        assert_eq!(locked_env(&mgr), 1);
    });
}

#[test]
#[serial]
fn a_cached_checkout_past_the_approved_commit_is_not_composed() {
    crate::test_helpers::with_test_env_var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, Some("1"), || {
        let bare = crate::test_helpers::BareGitRepo::builder()
            .commit("v1", &[("cfgd-source.yaml", &policy_manifest(&[]))])
            .commit("v2", &[("cfgd-source.yaml", &policy_manifest(&["A"]))])
            .build();
        let spec = spec_of(&bare);
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("team");
        let repo = git2::Repository::clone(&bare.url(), &checkout).unwrap();
        let approved = repo.revparse_single("HEAD~1").unwrap().id().to_string();
        lock_at(config_dir.path(), &spec, &approved);
        let printer = test_printer();

        let mut mgr = SourceManager::new(tmp.path());
        mgr.set_config_dir(config_dir.path());
        let err = mgr
            .load_sources_cached(std::slice::from_ref(&spec), &printer)
            .unwrap_err();
        assert!(
            matches!(
                err,
                crate::errors::CfgdError::Source(SourceError::UnapprovedPermissions { .. })
            ),
            "{err}"
        );

        // A lockfile that cannot be read approves nothing.
        let lock_path = config_dir.path().join("sources.lock");
        let lock_text = std::fs::read(&lock_path).unwrap();
        std::fs::write(&lock_path, "sources: [").unwrap();
        mgr.load_sources_cached(std::slice::from_ref(&spec), &printer)
            .expect_err("cached read");
        mgr.load_source(&spec, &printer).expect_err("fetch");
        std::fs::write(&lock_path, lock_text).unwrap();

        // A fetch puts the checkout back on the approved commit.
        mgr.load_source(&spec, &printer).unwrap();
        assert!(mgr.pending_approval("team").is_some());
        assert_eq!(SourceManager::head_commit(&checkout), Some(approved));
    });
}
