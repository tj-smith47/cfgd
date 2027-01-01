use super::*;
use crate::sources::LocalEdits;

/// A move of the local branch onto the remote's: the commit the branch left,
/// and the one it landed on. The second is the remote's own commit after a
/// fast-forward, and the last local commit after a rebase onto it.
///
/// Reported rather than collapsed to a bool because a sync that says only "new
/// changes" leaves the reader with no way to tell WHICH changes arrived, and
/// both ids are already in hand at the moment the ref moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefMovement {
    pub from: String,
    pub to: String,
}

/// Which step of a pull refused.
///
/// cfgd's own vocabulary for the stage that failed, so the next step a surface
/// words cannot drift with a libgit2 message. Every failure `git_pull`
/// composes names one of these, and every consumer matches them exhaustively:
/// a new stage does not compile until its advice is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullFailureKind {
    OpenRepo,
    GetHead,
    BranchName,
    FindRemote,
    Fetch,
    FindFetchHead,
    ResolveFetchHead,
    MergeAnalysis,
    /// The fetched commit asks for permissions the user has not approved.
    Unapproved,
    /// What the user approved, or what the fetched commit asks for, cannot be
    /// read, so the two were never compared.
    ApprovalUnread,
    /// The move would overwrite changes the user has not committed.
    LocalChanges,
    /// HEAD names a commit, so no branch is there to move.
    DetachedHead,
    /// A merge, rebase or the like is waiting for the user to finish it.
    InProgress,
    FindRef,
    SetTarget,
    SetHead,
    Checkout,
    /// Both sides have commits, and the local ones belong to a checkout that
    /// is never rebased.
    Diverged,
    /// Both sides have commits, and a rebase would undo a merge or drop a
    /// signature among the local ones.
    RebaseLoses,
    /// The two sides have no commit in common.
    Unrelated,
    /// Both sides have commits, and the local ones change what the remote's
    /// changed.
    Conflict,
    Rebase,
}

impl PullFailureKind {
    /// Every kind, for a walk that must cover the vocabulary rather than a
    /// hand-written sample of it.
    pub const ALL: &'static [Self] = &[
        Self::OpenRepo,
        Self::GetHead,
        Self::BranchName,
        Self::FindRemote,
        Self::Fetch,
        Self::FindFetchHead,
        Self::ResolveFetchHead,
        Self::MergeAnalysis,
        Self::Unapproved,
        Self::ApprovalUnread,
        Self::LocalChanges,
        Self::DetachedHead,
        Self::InProgress,
        Self::FindRef,
        Self::SetTarget,
        Self::SetHead,
        Self::Checkout,
        Self::Diverged,
        Self::RebaseLoses,
        Self::Unrelated,
        Self::Conflict,
        Self::Rebase,
    ];

    /// The prefix the composed message opens on.
    const fn prefix(self) -> &'static str {
        match self {
            Self::OpenRepo => "open repo",
            Self::GetHead => "get HEAD",
            Self::BranchName => "cannot determine branch name",
            Self::FindRemote => "find remote",
            Self::Fetch => "fetch",
            Self::FindFetchHead => "find FETCH_HEAD",
            Self::ResolveFetchHead => "resolve FETCH_HEAD",
            Self::MergeAnalysis => "merge analysis",
            Self::Unapproved => "the new commit asks for permissions nobody approved",
            Self::ApprovalUnread => "cannot compare the new commit with the approved permissions",
            Self::LocalChanges => "uncommitted changes would be overwritten",
            Self::DetachedHead => "HEAD is detached, so there is no branch to move",
            Self::InProgress => "a merge or rebase is in progress",
            Self::FindRef => "find ref",
            Self::SetTarget => "set target",
            Self::SetHead => "set HEAD",
            Self::Checkout => "checkout",
            Self::Diverged | Self::RebaseLoses => "cannot fast-forward — remote has diverged",
            Self::Unrelated => "the local and remote branches share no history",
            Self::Conflict => "local commits conflict with the remote",
            Self::Rebase => "rebase local commits",
        }
    }

    /// Whether the repository's own state stopped the pull, so a push made now
    /// would be refused for the same reason.
    pub(super) const fn blocks_push(self) -> bool {
        matches!(
            self,
            Self::LocalChanges
                | Self::DetachedHead
                | Self::InProgress
                | Self::Diverged
                | Self::RebaseLoses
                | Self::Unrelated
                | Self::Conflict
                | Self::Rebase
        )
    }

    /// The pull that settles this refusal by hand in the repository at `repo`,
    /// which the text calls `place`, written to follow the word "run". It names
    /// the branch, which has no upstream where cfgd alone ever pushed it, and
    /// keeps every commit the refusal kept: one a rebase would damage is merged.
    /// `None` for a refusal no `git pull` settles.
    pub fn manual_pull(self, place: &str, repo: &Path) -> Option<String> {
        let (options, purpose) = match self {
            Self::Conflict => ("--rebase --autostash", "and resolve the conflict"),
            Self::RebaseLoses => ("--no-rebase --autostash", "to merge the remote's commits"),
            Self::Unrelated => (
                "--no-rebase --autostash --allow-unrelated-histories",
                "to merge the two histories",
            ),
            _ => return None,
        };
        let branch = git2::Repository::open(repo)
            .and_then(|repo| repo.head()?.shorthand().map(str::to_string))
            .unwrap_or_else(|_| "<branch>".to_string());
        let plain = |c: char| c.is_ascii_alphanumeric() || "._/-<>".contains(c);
        let branch = match branch.chars().all(plain) {
            true => branch,
            false => crate::posix_single_quoted(&branch),
        };
        Some(format!(
            "`git pull {options} origin {branch}` in {place} {purpose}"
        ))
    }

    /// This stage refusing because of `cause`.
    pub(super) fn because(self, cause: impl std::fmt::Display) -> PullFailure {
        PullFailure {
            kind: self,
            message: format!(
                "{}: {}",
                self.prefix(),
                crate::display_urls_in(&cause.to_string())
            ),
        }
    }

    /// This stage refusing on its own terms, with nothing underneath to quote.
    fn bare(self) -> PullFailure {
        PullFailure {
            kind: self,
            message: self.prefix().to_string(),
        }
    }
}

/// A refused pull: which stage said no, and what it said.
///
/// The message is whole but for the userinfo of any URL in it, for the stored
/// row and `-o json`; the kind
/// is what a next step branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullFailure {
    pub kind: PullFailureKind,
    pub message: String,
}

impl std::fmt::Display for PullFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Asked about the fetched commit before the checkout moves to it; an `Err`
/// leaves the repository where it was.
type JudgeCommit<'a> =
    &'a dyn Fn(&git2::Repository, git2::Oid) -> std::result::Result<(), PullFailure>;

#[cfg(test)]
pub(crate) fn git_pull(repo_path: &Path) -> std::result::Result<Option<RefMovement>, PullFailure> {
    git_pull_judged(repo_path, LocalEdits::Keep, &|_, _| Ok(()))
}

/// Move the working tree and the index from HEAD to `target`, refusing with
/// the files named, and nothing written, when that would overwrite a change
/// nobody committed. Files the two commits agree on are left alone.
fn checkout_keeping_edits(
    repo: &git2::Repository,
    target: git2::Oid,
) -> std::result::Result<(), PullFailure> {
    let checkout_error = |e: git2::Error| PullFailureKind::Checkout.because(e);
    let head_tree = repo
        .head()
        .and_then(|h| h.peel_to_tree())
        .map_err(checkout_error)?;
    let target_tree = repo
        .find_commit(target)
        .and_then(|c| c.tree())
        .map_err(checkout_error)?;

    let mut blocked = std::collections::BTreeSet::new();
    // libgit2 compares the working files alone, so an edit that is staged and
    // no longer in the working file has to be looked for in the index.
    let staged = repo
        .diff_tree_to_index(Some(&head_tree), None, None)
        .map_err(checkout_error)?;
    let staged: std::collections::HashSet<PathBuf> = staged
        .deltas()
        .filter_map(|d| d.new_file().path().or(d.old_file().path()))
        .map(Path::to_path_buf)
        .collect();
    if !staged.is_empty() {
        let moved = repo
            .diff_tree_to_tree(Some(&head_tree), Some(&target_tree), None)
            .map_err(checkout_error)?;
        blocked.extend(
            moved
                .deltas()
                .filter_map(|d| d.new_file().path().or(d.old_file().path()))
                .filter(|path| staged.contains(*path))
                .map(crate::to_posix_string),
        );
    }
    if blocked.is_empty() {
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout
            .safe()
            .overwrite_ignored(false)
            .notify_on(git2::CheckoutNotificationType::CONFLICT)
            .notify(|_, path, _, _, _| {
                blocked.extend(path.map(crate::to_posix_string));
                true
            });
        let moved = repo.checkout_tree(target_tree.as_object(), Some(&mut checkout));
        drop(checkout);
        match moved {
            Ok(()) => return Ok(()),
            Err(e) if blocked.is_empty() => return Err(checkout_error(e)),
            Err(_) => {}
        }
    }
    let files: Vec<String> = blocked
        .iter()
        .map(|path| crate::escape_control_chars(path))
        .collect();
    Err(PullFailureKind::LocalChanges.because(files.join(", ")))
}

fn git_pull_judged(
    repo_path: &Path,
    edits: LocalEdits,
    judge: JudgeCommit<'_>,
) -> std::result::Result<Option<RefMovement>, PullFailure> {
    let repo =
        git2::Repository::open(repo_path).map_err(|e| PullFailureKind::OpenRepo.because(e))?;
    let head = repo
        .head()
        .map_err(|e| PullFailureKind::GetHead.because(e))?;
    let branch_name = head
        .shorthand()
        .map_err(|_| PullFailureKind::BranchName.bare())?;

    let upstream = fetch_upstream(&repo, repo_path, branch_name)?;
    move_onto_upstream(&repo, &upstream, edits, judge)
}

/// Fetch `branch_name` from `origin`, record the commit it is at there as the
/// one last seen, and return it.
fn fetch_upstream<'r>(
    repo: &'r git2::Repository,
    repo_path: &Path,
    branch_name: &str,
) -> std::result::Result<git2::AnnotatedCommit<'r>, PullFailure> {
    // Try git CLI first with SSH hang protection.
    let remote_url = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().ok().map(String::from));
    let repo_dir = &repo_path.display().to_string();
    let cli = crate::try_git_cmd(
        remote_url.as_deref(),
        &["-C", repo_dir, "fetch", "origin", branch_name],
        "fetch",
        None,
    );

    if let Err(git_cli) = cli {
        // Fall back to libgit2
        let refused = |kind: PullFailureKind, e: git2::Error| {
            kind.because(crate::join_clauses([e.to_string(), git_cli.clone()]))
        };
        let mut remote = repo
            .find_remote("origin")
            .map_err(|e| refused(PullFailureKind::FindRemote, e))?;
        let mut fetch_opts = git2::FetchOptions::new();
        let mut callbacks = git2::RemoteCallbacks::new();
        callbacks.credentials(crate::git_ssh_credentials);
        fetch_opts.remote_callbacks(callbacks);
        remote
            .fetch(&[branch_name], Some(&mut fetch_opts), None)
            .map_err(|e| refused(PullFailureKind::Fetch, e))?;
    }

    let fetch_head = repo
        .find_reference("FETCH_HEAD")
        .map_err(|e| PullFailureKind::FindFetchHead.because(e))?;
    if let Some(fetched) = fetch_head.target().filter(|_| branch_name != "HEAD") {
        // A clone whose fetch refspec leaves this branch out keeps the ref where
        // it was, and what is unpushed is judged against it.
        repo.reference(&tracking_ref(branch_name), fetched, true, "cfgd: fetch")
            .map_err(|e| PullFailureKind::FindRef.because(e))?;
    }
    repo.reference_to_annotated_commit(&fetch_head)
        .map_err(|e| PullFailureKind::ResolveFetchHead.because(e))
}

/// Bring the checked-out branch up to `upstream`: fast-forward it, or rebase
/// the commits only this repository has onto it. `None` when the branch
/// already holds `upstream`. A refusal leaves the branch, the index and the
/// working tree as they were.
///
/// A checkout whose edits are discarded holds no commits of the user's, so
/// one that diverged is refused and never rebased.
fn move_onto_upstream(
    repo: &git2::Repository,
    upstream: &git2::AnnotatedCommit<'_>,
    edits: LocalEdits,
    judge: JudgeCommit<'_>,
) -> std::result::Result<Option<RefMovement>, PullFailure> {
    let (analysis, _) = repo
        .merge_analysis(&[upstream])
        .map_err(|e| PullFailureKind::MergeAnalysis.because(e))?;
    if analysis.is_up_to_date() {
        return Ok(None);
    }
    let fast_forward = analysis.is_fast_forward();
    if !fast_forward && edits == LocalEdits::Discard {
        return Err(PullFailureKind::Diverged.bare());
    }
    // Ahead of the checkout, so a refusal leaves the working tree alone.
    branch_can_move(repo)?;

    let head = repo
        .head()
        .map_err(|e| PullFailureKind::GetHead.because(e))?;
    // A branch with no target is unborn, which `repo.head()` refuses.
    let from = head.target().map(|oid| oid.to_string()).unwrap_or_default();
    let refname = head
        .name()
        .map_err(|_| PullFailureKind::BranchName.bare())?
        .to_string();
    judge(repo, upstream.id())?;
    let target = if fast_forward {
        upstream.id()
    } else {
        rebased_head(repo, upstream)?
    };

    let mut reference = repo
        .find_reference(&refname)
        .map_err(|e| PullFailureKind::FindRef.because(e))?;
    if edits == LocalEdits::Keep {
        // Ahead of the ref: a refusal then leaves the repository as it was.
        checkout_keeping_edits(repo, target)?;
    }
    let reflog = if fast_forward {
        "cfgd: fast-forward pull"
    } else {
        "cfgd: rebase onto the remote"
    };
    reference
        .set_target(target, reflog)
        .map_err(|e| PullFailureKind::SetTarget.because(e))?;
    repo.set_head(&refname)
        .map_err(|e| PullFailureKind::SetHead.because(e))?;
    if edits == LocalEdits::Discard {
        repo.checkout_head(Some(git2::build::CheckoutBuilder::default().force()))
            .map_err(|e| PullFailureKind::Checkout.because(e))?;
    }
    Ok(Some(RefMovement {
        from,
        to: target.to_string(),
    }))
}

/// Refuse while HEAD names no branch, or while the user is part way through a
/// merge or rebase, whose conflict markers are in the working tree.
fn branch_can_move(repo: &git2::Repository) -> std::result::Result<(), PullFailure> {
    if repo.state() != git2::RepositoryState::Clean {
        return Err(PullFailureKind::InProgress.bare());
    }
    if repo
        .head_detached()
        .map_err(|e| PullFailureKind::FindRef.because(e))?
    {
        return Err(PullFailureKind::DetachedHead.bare());
    }
    Ok(())
}

/// The commits only HEAD has, rebased onto `upstream`: the last one's id, or
/// `upstream` itself when the remote already holds every change they make.
///
/// The rebase runs in memory, so a conflict leaves nothing to abort. Each
/// commit keeps its author and committer, so the same rebase yields the same
/// ids however often it runs.
fn rebased_head(
    repo: &git2::Repository,
    upstream: &git2::AnnotatedCommit<'_>,
) -> std::result::Result<git2::Oid, PullFailure> {
    let failed = |e: git2::Error| PullFailureKind::Rebase.because(e);
    let head = repo.head().map_err(failed)?;
    let local = repo.reference_to_annotated_commit(&head).map_err(failed)?;
    if repo.merge_base(local.id(), upstream.id()).is_err() {
        return Err(PullFailureKind::Unrelated.bare());
    }
    let mut only_local = repo.revwalk().map_err(failed)?;
    only_local.push(local.id()).map_err(failed)?;
    only_local.hide(upstream.id()).map_err(failed)?;
    for id in only_local {
        let id = id.map_err(failed)?;
        let lost = if repo.find_commit(id).map_err(failed)?.parent_count() > 1 {
            "is a merge"
        } else if repo.extract_signature(&id, None).is_ok() {
            "is signed"
        } else {
            continue;
        };
        return Err(PullFailureKind::RebaseLoses.because(format!(
            "local commit {} {lost}, which a rebase would undo",
            crate::short_commit(&id.to_string())
        )));
    }

    let mut options = git2::RebaseOptions::new();
    options.inmemory(true);
    let mut rebase = repo
        .rebase(Some(&local), Some(upstream), None, Some(&mut options))
        .map_err(failed)?;
    let mut tip = upstream.id();
    while let Some(step) = rebase.next() {
        let commit = repo
            .find_commit(step.map_err(failed)?.id())
            .map_err(failed)?;
        let index = rebase.inmemory_index().map_err(failed)?;
        if index.has_conflicts() {
            let files = conflicting_files(&index).map_err(failed)?;
            return Err(PullFailureKind::Conflict.because(files.join(", ")));
        }
        match rebase.commit(None, &commit.committer(), None) {
            Ok(id) => tip = id,
            // The remote already holds this change.
            Err(e) if e.code() == git2::ErrorCode::Applied => {}
            Err(e) => return Err(failed(e)),
        }
    }
    Ok(tip)
}

/// The path of every conflict in `index`, once each and safe to print.
fn conflicting_files(index: &git2::Index) -> std::result::Result<Vec<String>, git2::Error> {
    let mut files = std::collections::BTreeSet::new();
    for conflict in index.conflicts()? {
        let conflict = conflict?;
        let sides = [conflict.our, conflict.their, conflict.ancestor];
        files.extend(
            sides
                .iter()
                .flatten()
                .map(|entry| crate::escape_control_chars(&String::from_utf8_lossy(&entry.path))),
        );
    }
    Ok(files.into_iter().collect())
}

/// How often one sync pushes before it reports the refusal. Another machine
/// can push between this one's fetch and its next push; the next sync goes on
/// from there.
pub(super) const PUSH_ATTEMPTS: u32 = 3;

/// Commit every change in the working tree that is not ignored. `false` when
/// there is none, and when committing would add to a branch that cannot be
/// brought up to the remote as it stands: the push that follows reports why,
/// and the changes stay in the working tree until that is settled.
pub(crate) fn git_auto_commit(repo_path: &Path) -> std::result::Result<bool, String> {
    if !is_git_repository(repo_path) {
        return Ok(false);
    }
    let repo = git2::Repository::open(repo_path).map_err(|e| format!("open repo: {}", e))?;
    if branch_can_move(&repo).is_err() || !rebases_onto_tracked(&repo) {
        return Ok(false);
    }

    // Check for changes
    let mut index = repo.index().map_err(|e| format!("get index: {}", e))?;
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .map_err(|e| format!("stage changes: {}", e))?;
    index.write().map_err(|e| format!("write index: {}", e))?;

    let diff = repo
        .diff_index_to_workdir(Some(&index), None)
        .map_err(|e| format!("diff: {}", e))?;

    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());

    let staged_diff = if let Some(ref tree) = head_tree {
        repo.diff_tree_to_index(Some(tree), Some(&index), None)
            .map_err(|e| format!("staged diff: {}", e))?
    } else {
        // No HEAD yet, everything in index is new
        repo.diff_tree_to_index(None, Some(&index), None)
            .map_err(|e| format!("staged diff: {}", e))?
    };

    if diff.stats().map(|s| s.files_changed()).unwrap_or(0) == 0
        && staged_diff.stats().map(|s| s.files_changed()).unwrap_or(0) == 0
    {
        return Ok(false);
    }

    // Create commit
    let tree_oid = index
        .write_tree()
        .map_err(|e| format!("write tree: {}", e))?;
    let tree = repo
        .find_tree(tree_oid)
        .map_err(|e| format!("find tree: {}", e))?;

    let signature = repo
        .signature()
        .map_err(|e| format!("get signature: {}", e))?;

    let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());

    let parents: Vec<&git2::Commit> = parent.as_ref().map(|p| vec![p]).unwrap_or_default();

    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "cfgd: auto-commit configuration changes",
        &tree,
        &parents,
    )
    .map_err(|e| format!("commit: {}", e))?;
    Ok(true)
}

/// The commit `branch_name` was at on `origin` when last fetched or pushed.
fn tracked_commit(repo: &git2::Repository, branch_name: &str) -> Option<git2::Oid> {
    repo.refname_to_id(&tracking_ref(branch_name)).ok()
}

fn tracking_ref(branch_name: &str) -> String {
    format!("refs/remotes/origin/{branch_name}")
}

/// Whether HEAD's own commits go onto the remote's branch as last fetched.
fn rebases_onto_tracked(repo: &git2::Repository) -> bool {
    let Ok(head) = repo.head() else {
        return true;
    };
    let tracked = head
        .shorthand()
        .ok()
        .and_then(|branch| tracked_commit(repo, branch));
    let (Some(local), Some(tracked)) = (head.target(), tracked) else {
        return true;
    };
    match repo.graph_ahead_behind(local, tracked) {
        Ok((ahead, behind)) if ahead > 0 && behind > 0 => repo
            .find_annotated_commit(tracked)
            .is_ok_and(|tracked| rebased_head(repo, &tracked).is_ok()),
        _ => true,
    }
}

/// Why a push did not happen: the branch could not be brought up to the
/// remote first, or git refused the push itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushFailure {
    Reconcile(PullFailure),
    Git(String),
}

impl std::fmt::Display for PushFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reconcile(failure) => failure.fmt(f),
            Self::Git(message) => f.write_str(message),
        }
    }
}

/// What a push came to: whether the remote took commits, and where the local
/// branch moved when the remote's commits had to come in first. The branch can
/// have moved although the push then failed.
#[derive(Debug)]
pub(crate) struct PushReport {
    pub outcome: std::result::Result<bool, PushFailure>,
    pub moved: Option<RefMovement>,
}

/// Push the commits `origin` does not have. `fetched` says the caller asked the
/// remote just now, so its branch is judged as last seen; otherwise it is
/// fetched first, and one that cannot be fetched is pushed to all the same, so
/// that the push reports what is wrong. A push the remote refuses because it holds
/// commits this repository does not is followed by a fetch, a rebase of the
/// local commits onto them and another push, up to [`PUSH_ATTEMPTS`] pushes.
pub(crate) fn git_push_unpushed(repo_path: &Path, fetched: bool) -> PushReport {
    let mut moved = None;
    let outcome = push_unpushed(repo_path, fetched, &mut moved);
    PushReport { outcome, moved }
}

fn push_unpushed(
    repo_path: &Path,
    fetched: bool,
    moved: &mut Option<RefMovement>,
) -> std::result::Result<bool, PushFailure> {
    let git = |what: &str, e: git2::Error| PushFailure::Git(format!("{what}: {e}"));
    let repo = git2::Repository::open(repo_path).map_err(|e| git("open repo", e))?;
    let branch_name = match repo.head() {
        Ok(head) => head
            .shorthand()
            .map_err(|_| PushFailure::Reconcile(PullFailureKind::BranchName.bare()))?
            .to_string(),
        // Nothing was ever committed.
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(false),
        Err(e) => return Err(git("get HEAD", e)),
    };
    branch_can_move(&repo).map_err(PushFailure::Reconcile)?;

    let mut seen = fetched || fetch_upstream(&repo, repo_path, &branch_name).is_ok();
    let mut attempt = 1;
    loop {
        let local = repo.refname_to_id("HEAD").map_err(|e| git("get HEAD", e))?;
        if seen
            && let Some(tracked) = tracked_commit(&repo, &branch_name)
            && repo
                .graph_ahead_behind(local, tracked)
                .map_err(|e| git("compare with the remote", e))?
                .0
                == 0
        {
            return Ok(false);
        }
        let Err(refusal) = push_branch(&repo, repo_path, &branch_name) else {
            // A remote with no fetch refspec for this branch leaves the ref to
            // its owner, and the next sync has to know what was pushed.
            repo.reference(&tracking_ref(&branch_name), local, true, "cfgd: push")
                .map_err(|e| git("record the pushed commit", e))?;
            return Ok(true);
        };
        if attempt == PUSH_ATTEMPTS {
            return Err(PushFailure::Git(refusal));
        }
        attempt += 1;
        // Git words a refusal differently per transport, so the remote's
        // branch is what says whether it holds commits this one does not.
        let Ok(upstream) = fetch_upstream(&repo, repo_path, &branch_name) else {
            return Err(PushFailure::Git(refusal));
        };
        seen = true;
        match move_onto_upstream(&repo, &upstream, LocalEdits::Keep, &|_, _| Ok(())) {
            Ok(None) => return Err(PushFailure::Git(refusal)),
            Ok(Some(step)) => {
                *moved = Some(RefMovement {
                    from: moved.take().map_or(step.from, |earlier| earlier.from),
                    to: step.to,
                });
            }
            Err(e) => return Err(PushFailure::Reconcile(e)),
        }
    }
}

fn push_branch(
    repo: &git2::Repository,
    repo_path: &Path,
    branch_name: &str,
) -> std::result::Result<(), String> {
    // Try git CLI first with SSH hang protection.
    let remote_url = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().ok().map(String::from));
    let repo_dir = &repo_path.display().to_string();
    let Err(git_cli) = crate::try_git_cmd(
        remote_url.as_deref(),
        &["-C", repo_dir, "push", "origin", branch_name],
        "push",
        None,
    ) else {
        return Ok(());
    };

    // Fall back to libgit2.
    let refused =
        |what: &str, e: git2::Error| crate::join_clauses([format!("{what}: {e}"), git_cli.clone()]);
    let mut remote = repo
        .find_remote("origin")
        .map_err(|e| refused("find remote", e))?;

    let mut push_opts = git2::PushOptions::new();
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.credentials(crate::git_ssh_credentials);
    // libgit2 reports a ref the remote refused here and nowhere else.
    callbacks.push_update_reference(|_, refused| match refused {
        Some(reason) => Err(git2::Error::from_str(reason)),
        None => Ok(()),
    });
    push_opts.remote_callbacks(callbacks);

    let refspec = format!("refs/heads/{}:refs/heads/{}", branch_name, branch_name);
    remote
        .push(&[&refspec], Some(&mut push_opts))
        .map_err(|e| refused("push", e))
}

/// One sync's commit and push with no pull between them.
#[cfg(test)]
pub(crate) fn git_auto_commit_push(repo_path: &Path) -> std::result::Result<bool, String> {
    git_auto_commit(repo_path)?;
    git_push_unpushed(repo_path, false)
        .outcome
        .map_err(|e| e.to_string())
}

// --- Public sync functions for CLI commands ---

/// What a pull over a config directory came to.
///
/// The ONE verdict `cfgd pull` and `cfgd sync`'s local-repo leg both render
/// and exit from. Two commands running one operation answered differently
/// while each classified `git_pull`'s bare `Err` for itself: a directory under
/// no version control read `⚠ Pull failed` on one and nothing at all on the
/// other, and a real failure exited 1 on one and 0 on the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    /// The directory is under no version control, so there is nothing to pull.
    /// Not a failure: `git_pull` answers a bare `Err` here, which read as one.
    NotARepository,
    UpToDate,
    Moved(RefMovement),
    /// The pull was attempted and refused. Carries the stage that said no and
    /// the message `git_pull` composed, libgit2 tail and all;
    /// `pull_failure_summary` is the display fold and `-o json` keeps the
    /// message.
    Failed(PullFailure),
}

/// Whether a pull over this directory can do anything at all.
///
/// Asked BEFORE the pull by a caller that opens a live region for it, so a
/// directory under no version control opens no section to animate; the pull
/// itself asks again, so a caller that does not probe still gets the right
/// verdict.
///
/// A gitlink FILE (a worktree or a submodule) is a repository too, so this
/// asks whether the entry EXISTS rather than whether it is a directory.
pub fn is_git_repository(repo_path: &Path) -> bool {
    repo_path.join(".git").exists()
}

/// Pull the user's own repository. Commits the remote does not have are rebased
/// onto the ones it brings, and nothing is pushed. A move that would overwrite
/// uncommitted or untracked files is refused with
/// [`PullFailureKind::LocalChanges`]; edits to files it does not touch stay.
pub fn git_pull_sync(repo_path: &Path) -> PullOutcome {
    pull_outcome(repo_path, LocalEdits::Keep, &|_, _| Ok(()))
}

/// Pull the cached checkout of the subscribed source `name`, keeping it on the
/// approved commit when the fetched one asks for more permissions.
/// `config_dir` holds the `sources.lock` recording the approval.
pub(super) fn git_pull_source(repo_path: &Path, name: &str, config_dir: &Path) -> PullOutcome {
    pull_outcome(repo_path, LocalEdits::Discard, &|repo, target| {
        match crate::sources::unapproved_pull(config_dir, name, repo, target) {
            Ok(None) => Ok(()),
            Ok(Some(changes)) => Err(PullFailureKind::Unapproved.because(changes)),
            Err(e) => Err(PullFailureKind::ApprovalUnread.because(e)),
        }
    })
}

fn pull_outcome(repo_path: &Path, edits: LocalEdits, judge: JudgeCommit<'_>) -> PullOutcome {
    if !is_git_repository(repo_path) {
        return PullOutcome::NotARepository;
    }
    match git_pull_judged(repo_path, edits, judge) {
        Ok(Some(movement)) => PullOutcome::Moved(movement),
        Ok(None) => PullOutcome::UpToDate,
        Err(e) => PullOutcome::Failed(e),
    }
}

/// A pull failure worded for one result line: libgit2's `; class=…; code=…`
/// tail is left out, the git CLI's reason after it stays, and the lines git
/// wrote are joined into one.
///
/// The stored message and the `-o json` payload keep the full string, so
/// nothing diagnostic is lost — this is the DISPLAY fold alone.
pub fn pull_failure_summary(message: &str) -> String {
    let Some((head, tail)) = message.split_once("; class=") else {
        return crate::output::collapse_to_subject_line(message);
    };
    let git_cli = tail.find("; git CLI ").map_or("", |at| &tail[at..]);
    crate::output::collapse_to_subject_line(format!("{head}{git_cli}"))
}
