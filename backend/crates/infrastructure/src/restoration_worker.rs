//! Lease-fenced inverse proposal writer. Branch creation and inverse commit
//! each have a durable phase; recovery observes Git before deciding to write.
use crate::restorations::{PgRestorations, RestorationJournalError, RestorationLease};
use specspace_application::{
    book::BookError,
    reader::BookProviderFactory,
    revert::{RevertChange, RevertPreparationError, prepare_revert_at_main},
};
use specspace_git_adapter::{CommitRequest, CommitSha, FileEntry, FileMode, GitError, GitProvider};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum RestorationWork {
    Idle,
    Completed(Uuid),
    Deferred(Uuid),
    Failed(Uuid),
    LeaseLost(Uuid),
}

pub struct RestorationWorker {
    journal: Arc<PgRestorations>,
    source: Arc<dyn BookProviderFactory>,
    worker: Uuid,
    timeout: Duration,
}
impl RestorationWorker {
    pub fn new(
        journal: Arc<PgRestorations>,
        source: Arc<dyn BookProviderFactory>,
        timeout: Duration,
    ) -> Result<Self, RestorationJournalError> {
        if !(30..=3600).contains(&timeout.as_secs()) {
            return Err(RestorationJournalError::InvalidLease);
        }
        Ok(Self {
            journal,
            source,
            worker: Uuid::new_v4(),
            timeout,
        })
    }

    pub async fn run_once(&self) -> Result<RestorationWork, RestorationJournalError> {
        let Some(lease) = self.journal.claim(self.worker, 60).await? else {
            return Ok(RestorationWork::Idle);
        };
        let work = self.restore(&lease);
        tokio::pin!(work);
        let deadline = tokio::time::sleep(self.timeout);
        tokio::pin!(deadline);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let outcome = loop {
            tokio::select! {
                outcome = &mut work => break outcome,
                _ = heartbeat.tick() => match self.journal.heartbeat(&lease, 60).await {
                    Ok(()) => match self.journal.authorize(&lease).await {
                        Ok(()) => {},
                        Err(RestorationJournalError::LeaseLost) => return Ok(RestorationWork::LeaseLost(lease.id)),
                        Err(error) => return Err(error),
                    },
                    Err(RestorationJournalError::LeaseLost) => return Ok(RestorationWork::LeaseLost(lease.id)),
                    Err(error) => return Err(error),
                },
                _ = &mut deadline => break Err(TaskError::Stop("RESTORATION_TIMEOUT", Some(backoff(lease.attempts)), true)),
            }
        };
        match outcome {
            Ok(()) => Ok(RestorationWork::Completed(lease.id)),
            Err(TaskError::Journal(RestorationJournalError::LeaseLost)) => {
                Ok(RestorationWork::LeaseLost(lease.id))
            }
            Err(TaskError::Journal(RestorationJournalError::Unavailable)) => {
                Err(RestorationJournalError::Unavailable)
            }
            Err(TaskError::Stop(code, delay, uncertain))
                if code == "RESTORATION_RESULT_UNKNOWN" && uncertain =>
            {
                let failure = Failure {
                    code,
                    delay,
                    uncertain,
                };
                match self
                    .journal
                    .fail(&lease, failure.code, failure.delay, failure.uncertain)
                    .await
                {
                    Ok(true) => Ok(RestorationWork::Deferred(lease.id)),
                    Ok(false) => Ok(RestorationWork::Failed(lease.id)),
                    Err(RestorationJournalError::LeaseLost) => {
                        Ok(RestorationWork::LeaseLost(lease.id))
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => {
                let failure = classify(error, lease.attempts);
                match self
                    .journal
                    .fail(&lease, failure.code, failure.delay, failure.uncertain)
                    .await
                {
                    Ok(true) => Ok(RestorationWork::Deferred(lease.id)),
                    Ok(false) => Ok(RestorationWork::Failed(lease.id)),
                    Err(RestorationJournalError::LeaseLost) => {
                        Ok(RestorationWork::LeaseLost(lease.id))
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }

    async fn restore(&self, lease: &RestorationLease) -> Result<(), TaskError> {
        self.journal.authorize(lease).await?;
        let provider = self
            .source
            .provider(lease.repository())
            .await
            .map_err(TaskError::Source)?;
        self.journal.authorize(lease).await?;
        let prepared = prepare_revert_at_main(
            provider.as_ref(),
            lease.merged_commit(),
            lease.expected_main(),
        )
        .await
        .map_err(|error| match error {
            RevertPreparationError::Provider(error) => TaskError::Provider(error),
            _ => TaskError::Stop("RESTORATION_PLAN_CHANGED", None, false),
        })?;
        if prepared.before_commit != *lease.before_commit()
            || prepared.plan_fingerprint != lease.plan_fingerprint()
        {
            return Err(TaskError::Stop("RESTORATION_PLAN_CHANGED", None, false));
        }

        if lease.phase() == Some("COMMIT_VERIFIED") {
            let commit = lease.verified_commit().ok_or(TaskError::Stop(
                "RESTORATION_RESULT_UNKNOWN",
                Some(backoff(lease.attempts)),
                true,
            ))?;
            verify_restoration(provider.as_ref(), lease, &prepared, commit).await?;
            self.journal
                .complete(
                    lease,
                    commit,
                    &provider
                        .commit_metadata(commit)
                        .await
                        .map_err(TaskError::Provider)?
                        .committed_at
                        .to_rfc3339(),
                )
                .await?;
            return Ok(());
        }

        if lease.phase() == Some("COMMIT_STARTED")
            && let Some(commit) = find_operation(provider.as_ref(), lease).await?
        {
            verify_restoration(provider.as_ref(), lease, &prepared, &commit).await?;
            self.journal.commit_verified(lease, &commit).await?;
            let committed_at = provider
                .commit_metadata(&commit)
                .await
                .map_err(TaskError::Provider)?
                .committed_at
                .to_rfc3339();
            self.journal.complete(lease, &commit, &committed_at).await?;
            return Ok(());
        }
        if lease.phase() == Some("COMMIT_STARTED") {
            return Err(TaskError::Stop(
                "RESTORATION_RESULT_UNKNOWN",
                Some(backoff(lease.attempts)),
                true,
            ));
        }

        let current_main = provider.main_head().await.map_err(TaskError::Provider)?;
        if current_main != *lease.expected_main() {
            return Err(TaskError::Stop("RESTORATION_MAIN_MOVED", None, false));
        }
        if !provider
            .is_ancestor(lease.merged_commit(), &current_main)
            .await
            .map_err(TaskError::Provider)?
        {
            return Err(TaskError::Stop(
                "RESTORATION_SOURCE_NOT_ON_MAIN",
                None,
                false,
            ));
        }

        let mut phase = lease.phase();
        if phase.is_none() {
            match provider.branch_head(lease.branch()).await {
                Ok(_) => return Err(TaskError::Stop("RESTORATION_BRANCH_EXISTS", None, false)),
                Err(GitError::BranchMissing) => {}
                Err(error) => return Err(TaskError::Provider(error)),
            }
            self.journal.begin_branch(lease).await?;
            phase = Some("BRANCH_STARTED");
        }
        if phase == Some("BRANCH_STARTED") {
            let branch_head = match provider.branch_head(lease.branch()).await {
                Ok(head) => head,
                Err(GitError::BranchMissing) => {
                    self.journal.authorize(lease).await?;
                    provider
                        .create_branch(lease.branch(), lease.expected_main())
                        .await
                        .map_err(TaskError::Provider)?
                }
                Err(error) => return Err(TaskError::Provider(error)),
            };
            if branch_head != *lease.expected_main() {
                return Err(TaskError::Stop("RESTORATION_BRANCH_MISMATCH", None, false));
            }
            let observed = provider
                .branch_head(lease.branch())
                .await
                .map_err(TaskError::Provider)?;
            if observed != *lease.expected_main() {
                return Err(TaskError::Stop("RESTORATION_BRANCH_MISMATCH", None, false));
            }
            self.journal.branch_ready(lease).await?;
            phase = Some("BRANCH_READY");
        }

        if commit_write_authorized(phase) {
            let branch_head = provider
                .branch_head(lease.branch())
                .await
                .map_err(TaskError::Provider)?;
            if branch_head != *lease.expected_main() {
                return Err(TaskError::Stop("RESTORATION_BRANCH_DIVERGED", None, false));
            }
            self.journal.authorize(lease).await?;
            let changes = prepared
                .plan
                .materialize(provider.as_ref(), lease.before_commit())
                .await
                .map_err(|error| match error {
                    specspace_application::revert::RevertMaterializeError::Provider(error) => {
                        TaskError::Provider(error)
                    }
                    specspace_application::revert::RevertMaterializeError::ContentSizeMismatch => {
                        TaskError::Stop("RESTORATION_CONTENT_MISMATCH", None, false)
                    }
                })?;
            self.journal.begin_commit(lease).await?;
            let request = CommitRequest {
                operation_id: lease.operation(),
                branch: lease.branch(),
                expected_head: lease.expected_main(),
                message: "Restore specification from recorded merge",
                actor_id: lease.actor(),
                changes: &changes,
            };
            let write_result = tokio::time::timeout(self.timeout, provider.commit(request)).await;
            let write_result = match write_result {
                Ok(result) => result,
                Err(_) => {
                    return Err(TaskError::Stop("RESTORATION_RESULT_UNKNOWN", None, true));
                }
            };
            if let Err(error) = &write_result
                && !matches!(
                    error,
                    GitError::HeadMismatch
                        | GitError::ResultUnknown
                        | GitError::RateLimited { .. }
                        | GitError::ProviderUnavailable
                        | GitError::ResultUnknownWithRetryAfter { .. }
                )
            {
                return Err(TaskError::Provider(error.clone()));
            }
            match find_operation(provider.as_ref(), lease).await? {
                Some(commit) => {
                    verify_restoration(provider.as_ref(), lease, &prepared, &commit).await?;
                    self.journal.commit_verified(lease, &commit).await?;
                    let committed_at = provider
                        .commit_metadata(&commit)
                        .await
                        .map_err(TaskError::Provider)?
                        .committed_at
                        .to_rfc3339();
                    self.journal.complete(lease, &commit, &committed_at).await?;
                    Ok(())
                }
                None => match write_result {
                    Ok(_) => Err(TaskError::Stop(
                        "RESTORATION_RESULT_UNKNOWN",
                        Some(backoff(lease.attempts)),
                        true,
                    )),
                    Err(error) => {
                        let failure = provider_failure(error, lease.attempts);
                        Err(TaskError::Stop(
                            failure.code,
                            failure.delay,
                            failure.uncertain,
                        ))
                    }
                },
            }
        } else {
            Err(TaskError::Stop("INVALID_RESTORATION_PHASE", None, true))
        }
    }

    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let outcome = tokio::select! {
                outcome = self.run_once() => outcome,
                _ = stop.wait_for(|stop| *stop) => break,
            };
            match outcome {
                Ok(RestorationWork::Idle) => {}
                Ok(work) => tracing::info!(?work, "restoration worker iteration completed"),
                Err(error) => tracing::warn!(?error, "restoration worker iteration failed"),
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                _ = stop.wait_for(|stop| *stop) => break,
            }
        }
    }
}

async fn find_operation(
    provider: &dyn GitProvider,
    lease: &RestorationLease,
) -> Result<Option<CommitSha>, TaskError> {
    let tip = provider
        .branch_head(lease.branch())
        .await
        .map_err(TaskError::Provider)?;
    if tip == *lease.expected_main() {
        return Ok(None);
    }
    if !provider
        .is_ancestor(lease.expected_main(), &tip)
        .await
        .map_err(TaskError::Provider)?
    {
        return Err(TaskError::Stop("RESTORATION_BRANCH_DIVERGED", None, false));
    }
    let mut pending = VecDeque::from([tip]);
    let mut seen = HashSet::new();
    while let Some(commit) = pending.pop_front() {
        if commit == *lease.expected_main() || !seen.insert(commit.clone()) {
            continue;
        }
        if seen.len() > 128 {
            return Err(TaskError::Stop("RESTORATION_HISTORY_LIMIT", None, true));
        }
        let receipt = provider
            .commit_receipt(&commit)
            .await
            .map_err(TaskError::Provider)?;
        if receipt.sha != commit || receipt.parents.len() > 16 {
            return Err(TaskError::Stop("INVALID_COMMIT_EVIDENCE", None, true));
        }
        if receipt.matches_operation(lease.operation(), lease.actor(), lease.expected_main()) {
            return Ok(Some(commit));
        }
        for parent in receipt.parents {
            if parent != *lease.expected_main() && !seen.contains(&parent) {
                pending.push_back(parent);
            }
        }
        if pending.len() > 2048 {
            return Err(TaskError::Stop("RESTORATION_HISTORY_LIMIT", None, true));
        }
    }
    Ok(None)
}

async fn verify_restoration(
    provider: &dyn GitProvider,
    lease: &RestorationLease,
    prepared: &specspace_application::revert::RevertPreparation,
    commit: &CommitSha,
) -> Result<(), TaskError> {
    let receipt = provider
        .commit_receipt(commit)
        .await
        .map_err(TaskError::Provider)?;
    if receipt.sha != *commit
        || !receipt.matches_operation(lease.operation(), lease.actor(), lease.expected_main())
    {
        return Err(TaskError::Stop("RESTORATION_COMMIT_MISMATCH", None, true));
    }
    let base = file_map(
        provider
            .list_files(lease.expected_main())
            .await
            .map_err(TaskError::Provider)?,
    )?;
    let mut expected: HashMap<String, (String, u64, FileMode)> = base
        .into_iter()
        .map(|(path, file)| {
            (
                path,
                (file.blob_sha.as_str().to_owned(), file.size, file.mode),
            )
        })
        .collect();
    for change in &prepared.plan.changes {
        match change {
            RevertChange::Delete { path } => {
                expected.remove(path.as_str());
            }
            RevertChange::Restore {
                path,
                source_blob,
                size,
                ..
            } => {
                expected.insert(
                    path.as_str().to_owned(),
                    (source_blob.as_str().to_owned(), *size, FileMode::Regular),
                );
            }
        }
    }
    let actual = file_map(
        provider
            .list_files(commit)
            .await
            .map_err(TaskError::Provider)?,
    )?;
    if expected.len() != actual.len() {
        return Err(TaskError::Stop("RESTORATION_TREE_MISMATCH", None, true));
    }
    for (path, (blob, size, mode)) in expected {
        let Some(file) = actual.get(&path) else {
            return Err(TaskError::Stop("RESTORATION_TREE_MISMATCH", None, true));
        };
        if file.blob_sha.as_str() != blob || file.size != size || file.mode != mode {
            return Err(TaskError::Stop("RESTORATION_TREE_MISMATCH", None, true));
        }
    }
    let tip = provider
        .branch_head(lease.branch())
        .await
        .map_err(TaskError::Provider)?;
    if tip != *commit
        && !provider
            .is_ancestor(commit, &tip)
            .await
            .map_err(TaskError::Provider)?
    {
        return Err(TaskError::Stop(
            "RESTORATION_COMMIT_NOT_REACHABLE",
            None,
            true,
        ));
    }
    Ok(())
}

fn file_map(files: Vec<FileEntry>) -> Result<HashMap<String, FileEntry>, TaskError> {
    if files.len() > 20000 {
        return Err(TaskError::Stop("RESTORATION_TREE_TOO_LARGE", None, false));
    }
    let mut folded = HashSet::new();
    let mut map = HashMap::new();
    for file in files {
        if !folded.insert(file.path.as_str().to_lowercase())
            || map.insert(file.path.as_str().to_owned(), file).is_some()
        {
            return Err(TaskError::Stop("RESTORATION_TREE_INVALID", None, false));
        }
    }
    Ok(map)
}

enum TaskError {
    Journal(RestorationJournalError),
    Source(BookError),
    Provider(GitError),
    Stop(&'static str, Option<u32>, bool),
}
impl From<RestorationJournalError> for TaskError {
    fn from(error: RestorationJournalError) -> Self {
        Self::Journal(error)
    }
}
struct Failure {
    code: &'static str,
    delay: Option<u32>,
    uncertain: bool,
}
fn classify(error: TaskError, attempts: i32) -> Failure {
    match error {
        TaskError::Journal(RestorationJournalError::AccessRevoked) => Failure {
            code: "PERMISSION_REVOKED",
            delay: None,
            uncertain: true,
        },
        TaskError::Journal(RestorationJournalError::InvalidJob) => Failure {
            code: "INVALID_RESTORATION_JOB",
            delay: None,
            uncertain: true,
        },
        TaskError::Journal(_) => Failure {
            code: "RESTORATION_STATE_CHANGED",
            delay: None,
            uncertain: true,
        },
        TaskError::Stop(code, delay, uncertain) => Failure {
            code,
            delay,
            uncertain,
        },
        TaskError::Source(BookError::Provider(error)) => provider_failure(error, attempts),
        TaskError::Source(_) => Failure {
            code: "PROVIDER_UNAVAILABLE",
            delay: Some(backoff(attempts)),
            uncertain: false,
        },
        TaskError::Provider(error) => provider_failure(error, attempts),
    }
}
struct ProviderFailure {
    code: &'static str,
    delay: Option<u32>,
    uncertain: bool,
}
impl ProviderFailure {
    fn into_failure(self) -> Failure {
        Failure {
            code: self.code,
            delay: self.delay,
            uncertain: self.uncertain,
        }
    }
}
fn provider_failure(error: GitError, attempts: i32) -> Failure {
    match error {
        GitError::RateLimited {
            retry_after_seconds,
        } => ProviderFailure {
            code: "PROVIDER_RATE_LIMIT",
            delay: Some(
                retry_after_seconds
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or_else(|| backoff(attempts))
                    .clamp(1, 86400),
            ),
            uncertain: false,
        }
        .into_failure(),
        GitError::ResultUnknown => ProviderFailure {
            code: "RESTORATION_RESULT_UNKNOWN",
            delay: Some(backoff(attempts)),
            uncertain: true,
        }
        .into_failure(),
        GitError::ResultUnknownWithRetryAfter {
            retry_after_seconds,
        } => ProviderFailure {
            code: "RESTORATION_RESULT_UNKNOWN",
            delay: u32::try_from(retry_after_seconds)
                .ok()
                .filter(|n| (1..=86400).contains(n)),
            uncertain: true,
        }
        .into_failure(),
        GitError::ProviderUnavailable => ProviderFailure {
            code: "PROVIDER_UNAVAILABLE",
            delay: Some(backoff(attempts)),
            uncertain: false,
        }
        .into_failure(),
        GitError::HeadMismatch => Failure {
            code: "RESTORATION_HEAD_CHANGED",
            delay: None,
            uncertain: false,
        },
        GitError::BranchMissing => Failure {
            code: "RESTORATION_BRANCH_MISSING",
            delay: None,
            uncertain: false,
        },
        GitError::Unauthorized => Failure {
            code: "PERMISSION_REVOKED",
            delay: None,
            uncertain: true,
        },
        _ => Failure {
            code: "PROVIDER_REJECTED",
            delay: None,
            uncertain: false,
        },
    }
}
fn backoff(attempts: i32) -> u32 {
    2u32.saturating_pow(attempts.clamp(1, 6) as u32).min(60)
}

fn commit_write_authorized(phase: Option<&str>) -> bool {
    phase == Some("BRANCH_READY")
}

#[cfg(test)]
mod tests {
    use super::commit_write_authorized;

    #[test]
    fn only_a_verified_ready_branch_can_start_a_commit_write() {
        assert!(!commit_write_authorized(None));
        assert!(!commit_write_authorized(Some("BRANCH_STARTED")));
        assert!(commit_write_authorized(Some("BRANCH_READY")));
        assert!(!commit_write_authorized(Some("COMMIT_STARTED")));
        assert!(!commit_write_authorized(Some("COMMIT_VERIFIED")));
    }
}
