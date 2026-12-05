//! Bounded, commit-pinned inverse plans for restoring a merged specification
//! proposal. This planner performs no provider or database I/O.

use sha2::{Digest, Sha256};
use specspace_domain::RepositoryPath;
use specspace_git_adapter::{CommitSha, FileChange, FileEntry, FileMode, GitError, GitProvider};
use std::collections::HashMap;

/// GitHub's atomic commit adapter accepts at most fifty file changes.
pub const MAX_REVERT_FILES: usize = 50;
pub const MAX_REVERT_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_REVERT_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertChange {
    Delete {
        path: RepositoryPath,
    },
    Restore {
        path: RepositoryPath,
        source_blob: CommitSha,
        expected_blob: Option<CommitSha>,
        size: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertPlanError {
    InvalidTree,
    UnsupportedPath(RepositoryPath),
    UnsupportedMode(RepositoryPath),
    NoChanges,
    TooManyFiles,
    TooManyBytes,
    CurrentMainChanged(Vec<RepositoryPath>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertPlan {
    pub changes: Vec<RevertChange>,
    pub restore_bytes: u64,
}

pub struct RevertPreparation {
    pub merged_commit: CommitSha,
    pub before_commit: CommitSha,
    pub current_main: CommitSha,
    pub plan_fingerprint: String,
    pub plan: RevertPlan,
}

#[derive(Debug)]
pub enum RevertPreparationError {
    Provider(GitError),
    InvalidMergeCommit,
    MergeNotOnMain,
    MainAdvanced,
    Plan(RevertPlanError),
}

/// Resolve the exact squash commit and its parent from Git, then compare their
/// trees with current main. Callers must separately enforce repository access.
pub async fn prepare_revert(
    provider: &dyn GitProvider,
    merged_commit: &CommitSha,
) -> Result<RevertPreparation, RevertPreparationError> {
    let current_main = provider
        .main_head()
        .await
        .map_err(RevertPreparationError::Provider)?;
    if !provider
        .is_ancestor(merged_commit, &current_main)
        .await
        .map_err(RevertPreparationError::Provider)?
    {
        return Err(RevertPreparationError::MergeNotOnMain);
    }
    let prepared = prepare_revert_at_main(provider, merged_commit, &current_main).await?;
    if provider
        .main_head()
        .await
        .map_err(RevertPreparationError::Provider)?
        != current_main
    {
        return Err(RevertPreparationError::MainAdvanced);
    }
    Ok(prepared)
}

/// Rebuild a plan against an immutable main snapshot for worker recovery,
/// including after a successful write when main has since advanced.
pub async fn prepare_revert_at_main(
    provider: &dyn GitProvider,
    merged_commit: &CommitSha,
    current_main: &CommitSha,
) -> Result<RevertPreparation, RevertPreparationError> {
    let receipt = provider
        .commit_receipt(merged_commit)
        .await
        .map_err(RevertPreparationError::Provider)?;
    if receipt.sha != *merged_commit || receipt.parents.len() != 1 {
        return Err(RevertPreparationError::InvalidMergeCommit);
    }
    let before_commit = receipt
        .parents
        .into_iter()
        .next()
        .ok_or(RevertPreparationError::InvalidMergeCommit)?;
    let before = provider
        .list_files(&before_commit)
        .await
        .map_err(RevertPreparationError::Provider)?;
    let merged = provider
        .list_files(merged_commit)
        .await
        .map_err(RevertPreparationError::Provider)?;
    let current = provider
        .list_files(current_main)
        .await
        .map_err(RevertPreparationError::Provider)?;
    let mut plan = plan_revert(&before, &merged, &current).map_err(RevertPreparationError::Plan)?;
    plan.changes
        .sort_by(|left, right| change_path(left).cmp(change_path(right)));
    let plan_fingerprint = fingerprint(
        merged_commit.as_str(),
        before_commit.as_str(),
        current_main.as_str(),
        &plan,
    );
    Ok(RevertPreparation {
        merged_commit: merged_commit.clone(),
        before_commit,
        current_main: current_main.clone(),
        plan_fingerprint,
        plan,
    })
}

fn change_path(change: &RevertChange) -> &str {
    match change {
        RevertChange::Delete { path } | RevertChange::Restore { path, .. } => path.as_str(),
    }
}

fn fingerprint(merge: &str, before: &str, main: &str, plan: &RevertPlan) -> String {
    fn field(hash: &mut Sha256, value: &[u8]) {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value);
    }
    let mut hash = Sha256::new();
    field(&mut hash, b"specspace-inverse-plan-v1");
    field(&mut hash, merge.as_bytes());
    field(&mut hash, before.as_bytes());
    field(&mut hash, main.as_bytes());
    for change in &plan.changes {
        match change {
            RevertChange::Delete { path } => {
                field(&mut hash, b"delete");
                field(&mut hash, path.as_str().as_bytes());
            }
            RevertChange::Restore {
                path,
                source_blob,
                expected_blob,
                size,
            } => {
                field(&mut hash, b"restore");
                field(&mut hash, path.as_str().as_bytes());
                field(&mut hash, source_blob.as_str().as_bytes());
                if let Some(expected) = expected_blob {
                    field(&mut hash, expected.as_str().as_bytes());
                } else {
                    field(&mut hash, b"");
                }
                field(&mut hash, &size.to_be_bytes());
            }
        }
    }
    format!("{:x}", hash.finalize())
}

#[derive(Debug)]
pub enum RevertMaterializeError {
    Provider(GitError),
    ContentSizeMismatch,
}

impl RevertPlan {
    /// Resolve restore bytes from the pinned pre-merge commit. The provider's
    /// commit-pinned blob reader verifies blob identity and enforces the bound.
    pub async fn materialize(
        &self,
        provider: &dyn GitProvider,
        source_commit: &CommitSha,
    ) -> Result<Vec<FileChange>, RevertMaterializeError> {
        let mut changes = Vec::with_capacity(self.changes.len());
        for change in &self.changes {
            match change {
                RevertChange::Delete { path } => {
                    changes.push(FileChange::Delete { path: path.clone() })
                }
                RevertChange::Restore { path, size, .. } => {
                    let limit = usize::try_from(*size)
                        .map_err(|_| RevertMaterializeError::ContentSizeMismatch)?;
                    let content = provider
                        .read_bytes(source_commit, path, limit.max(1))
                        .await
                        .map_err(RevertMaterializeError::Provider)?;
                    if content.len() as u64 != *size {
                        return Err(RevertMaterializeError::ContentSizeMismatch);
                    }
                    changes.push(FileChange::Put {
                        path: path.clone(),
                        content,
                    });
                }
            }
        }
        Ok(changes)
    }
}

/// Compare the tree before a squash merge, the merged tree and current main.
/// Revert is admitted only when every touched path still has the merged blob on
/// main, so later edits are reported for human resolution instead of overwritten.
pub fn plan_revert(
    before: &[FileEntry],
    merged: &[FileEntry],
    current_main: &[FileEntry],
) -> Result<RevertPlan, RevertPlanError> {
    let before = index(before)?;
    let merged = index(merged)?;
    let current = index(current_main)?;
    let mut paths = before.keys().chain(merged.keys()).collect::<Vec<_>>();
    paths.sort();
    paths.dedup();

    let mut changes = Vec::new();
    let mut restore_bytes = 0_u64;
    let mut conflicts = Vec::new();
    for path in paths {
        let old = before.get(path).copied();
        let applied = merged.get(path).copied();
        if same_file(old, applied) {
            continue;
        }
        let path_value = old
            .map(|file| file.path.clone())
            .or_else(|| applied.map(|file| file.path.clone()))
            .ok_or(RevertPlanError::InvalidTree)?;
        if !managed_specification_path(path) {
            return Err(RevertPlanError::UnsupportedPath(path_value));
        }
        if old.is_some_and(|file| file.mode != FileMode::Regular)
            || applied.is_some_and(|file| file.mode != FileMode::Regular)
        {
            return Err(RevertPlanError::UnsupportedMode(path_value));
        }
        if !same_file(current.get(path).copied(), applied) {
            conflicts.push(path_value);
            continue;
        }
        if let Some(source) = old {
            if source.size > MAX_REVERT_FILE_BYTES {
                return Err(RevertPlanError::TooManyBytes);
            }
            restore_bytes = restore_bytes
                .checked_add(source.size)
                .ok_or(RevertPlanError::TooManyBytes)?;
            changes.push(RevertChange::Restore {
                path: source.path.clone(),
                source_blob: source.blob_sha.clone(),
                expected_blob: applied.map(|file| file.blob_sha.clone()),
                size: source.size,
            });
        } else if let Some(applied) = applied {
            changes.push(RevertChange::Delete {
                path: applied.path.clone(),
            });
        } else {
            return Err(RevertPlanError::InvalidTree);
        }
    }
    if !conflicts.is_empty() {
        return Err(RevertPlanError::CurrentMainChanged(conflicts));
    }
    if changes.is_empty() {
        return Err(RevertPlanError::NoChanges);
    }
    if changes.len() > MAX_REVERT_FILES {
        return Err(RevertPlanError::TooManyFiles);
    }
    if restore_bytes > MAX_REVERT_BYTES {
        return Err(RevertPlanError::TooManyBytes);
    }
    changes.sort_by(|left, right| change_path(left).cmp(change_path(right)));
    Ok(RevertPlan {
        changes,
        restore_bytes,
    })
}

fn index(files: &[FileEntry]) -> Result<HashMap<&str, &FileEntry>, RevertPlanError> {
    let mut indexed = HashMap::with_capacity(files.len());
    let mut folded = std::collections::HashSet::with_capacity(files.len());
    for file in files {
        if !folded.insert(file.path.as_str().to_lowercase()) {
            return Err(RevertPlanError::InvalidTree);
        }
        if indexed.insert(file.path.as_str(), file).is_some() {
            return Err(RevertPlanError::InvalidTree);
        }
    }
    Ok(indexed)
}

fn same_file(left: Option<&FileEntry>, right: Option<&FileEntry>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.blob_sha == right.blob_sha && left.size == right.size && left.mode == right.mode
        }
        _ => false,
    }
}

fn managed_specification_path(path: &str) -> bool {
    (path.starts_with("docs/") && path.ends_with(".md"))
        || path == ".specspace/catalog.json"
        || path.starts_with("assets/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, blob: char, size: u64) -> FileEntry {
        FileEntry {
            path: RepositoryPath::parse(path).unwrap(),
            blob_sha: CommitSha::parse(blob.to_string().repeat(40)).unwrap(),
            size,
            mode: FileMode::Regular,
        }
    }

    fn executable(path: &str, blob: char, size: u64) -> FileEntry {
        FileEntry {
            mode: FileMode::Executable,
            ..file(path, blob, size)
        }
    }

    #[test]
    fn builds_inverse_for_modified_added_deleted_markdown_and_assets() {
        let before = vec![file("docs/a.md", 'a', 4), file("assets/a.png", 'b', 8)];
        let merged = vec![file("docs/a.md", 'c', 5), file("docs/new.md", 'd', 2)];
        let current = vec![file("docs/a.md", 'c', 5), file("docs/new.md", 'd', 2)];
        let plan = plan_revert(&before, &merged, &current).unwrap();
        assert_eq!(plan.restore_bytes, 12);
        assert_eq!(plan.changes.len(), 3);
        assert!(plan.changes.iter().any(|change| matches!(change, RevertChange::Restore { path, .. } if path.as_str() == "docs/a.md")));
        assert!(plan.changes.iter().any(|change| matches!(change, RevertChange::Restore { path, .. } if path.as_str() == "assets/a.png")));
        assert!(plan.changes.iter().any(|change| matches!(change, RevertChange::Delete { path } if path.as_str() == "docs/new.md")));
        let reversed_before = vec![file("assets/a.png", 'b', 8), file("docs/a.md", 'a', 4)];
        let reversed_merged = vec![file("docs/new.md", 'd', 2), file("docs/a.md", 'c', 5)];
        let reversed_current = vec![file("docs/new.md", 'd', 2), file("docs/a.md", 'c', 5)];
        assert_eq!(
            plan.changes,
            plan_revert(&reversed_before, &reversed_merged, &reversed_current)
                .unwrap()
                .changes
        );
        let digest = fingerprint("merge", "before", "main", &plan);
        assert_eq!(
            digest,
            fingerprint(
                "merge",
                "before",
                "main",
                &plan_revert(&reversed_before, &reversed_merged, &reversed_current).unwrap()
            )
        );
        assert_ne!(digest, fingerprint("merge", "before", "advanced", &plan));
    }

    #[test]
    fn preserves_later_main_edits_as_conflicts() {
        let before = vec![file("docs/a.md", 'a', 4)];
        let merged = vec![file("docs/a.md", 'b', 4)];
        let current = vec![file("docs/a.md", 'c', 4)];
        assert!(
            matches!(plan_revert(&before, &merged, &current), Err(RevertPlanError::CurrentMainChanged(paths)) if paths.len() == 1 && paths[0].as_str() == "docs/a.md")
        );
    }

    #[test]
    fn rejects_unmanaged_paths_executable_files_duplicate_paths_and_empty_changes() {
        let changed = vec![file(".github/workflows/build.yml", 'a', 4)];
        assert!(matches!(
            plan_revert(&[], &changed, &changed),
            Err(RevertPlanError::UnsupportedPath(_))
        ));
        assert!(matches!(
            plan_revert(&changed, &changed, &changed),
            Err(RevertPlanError::NoChanges)
        ));
        let duplicate = vec![file("docs/a.md", 'a', 1), file("docs/a.md", 'b', 1)];
        assert_eq!(
            plan_revert(&[], &duplicate, &duplicate),
            Err(RevertPlanError::InvalidTree)
        );
        let case_duplicate = vec![file("docs/a.md", 'a', 1), file("Docs/A.md", 'b', 1)];
        assert_eq!(
            plan_revert(&[], &case_duplicate, &case_duplicate),
            Err(RevertPlanError::InvalidTree)
        );
        let executable_file = vec![executable("docs/run.md", 'e', 1)];
        assert!(matches!(
            plan_revert(&[], &executable_file, &executable_file),
            Err(RevertPlanError::UnsupportedMode(_))
        ));
    }

    #[test]
    fn bounds_file_count_and_restored_bytes() {
        let files = (0..=MAX_REVERT_FILES)
            .map(|index| file(&format!("docs/{index}.md"), 'a', 1))
            .collect::<Vec<_>>();
        assert_eq!(
            plan_revert(&[], &files, &files),
            Err(RevertPlanError::TooManyFiles)
        );
        let huge = vec![file("assets/large.png", 'a', MAX_REVERT_BYTES + 1)];
        assert_eq!(
            plan_revert(&huge, &[], &[]),
            Err(RevertPlanError::TooManyBytes)
        );
        let over_file_limit = vec![file("assets/large.png", 'a', MAX_REVERT_FILE_BYTES + 1)];
        assert_eq!(
            plan_revert(&over_file_limit, &[], &[]),
            Err(RevertPlanError::TooManyBytes)
        );
    }
}
