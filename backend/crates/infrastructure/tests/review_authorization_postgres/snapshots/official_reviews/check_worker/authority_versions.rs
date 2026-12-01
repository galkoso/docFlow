use super::*;
use specspace_application::{
    official_review::ReviewDecision, review_readiness::ReadinessConclusion,
};
use specspace_infrastructure::{
    official_reviews::{OfficialReviewError, PgOfficialReviews},
    review_readiness::PgReviewReadiness,
};

async fn bounce(pool: &PgPool, actor: Uuid, original: &str) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
        .bind(actor)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET role=$2 WHERE user_id=$1")
        .bind(actor)
        .bind(original)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
async fn snapshot(pool: &PgPool, operation: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT snapshot_id FROM review_check_intents WHERE operation_id=$1")
        .bind(operation)
        .fetch_one(pool)
        .await
        .unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn a_publisher_revoke_restore_cycle_remains_provable_and_cannot_revive_the_old_check(
    pool: PgPool,
) {
    let (store, provider, worker, job, proposal) = setup_worker(&pool, true, 0).await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    bounce(&pool, provider.actor, "CONTRIBUTOR").await;
    let ticket = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    let basis: serde_json::Value =
        sqlx::query_scalar("SELECT basis FROM review_check_revocations WHERE id=$1")
            .bind(ticket.operation_id())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(basis["reason"], "AUTHORITY_CHANGED");
    assert_eq!(basis["publisher_eligible"], true);
    assert_eq!(basis["authority_versions_changed"], true);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
    let h = snapshot(&pool, provider.operation).await;
    let fresh = store
        .evaluate(provider.actor, proposal, h, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(fresh.intent().result(), CheckResult::Success);
    assert_eq!(
        fresh.intent().source().authority_versions,
        vec![(provider.actor, 2, 0)]
    );
    assert_eq!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .unwrap()
            .operation_id(),
        ticket.operation_id()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn old_votes_do_not_revive_after_membership_or_account_restore_and_old_nonce_replay_is_only_observation(
    pool: PgPool,
) {
    for account in [false, true] {
        let (f, git, h, fp, factory) = super::super::ready(&pool, true).await;
        let service = PgOfficialReviews::new(pool.clone());
        let original = super::super::request(&fp, ReviewDecision::ApproveAll);
        let saved = service
            .submit(f.product, f.proposal, h, original.clone(), &factory)
            .await
            .unwrap();
        let mut dev = super::super::request(&fp, ReviewDecision::ApproveAll);
        dev.domain = specspace_application::review_configuration::ReviewArea::Development;
        service
            .submit(f.development, f.proposal, h, dev, &factory)
            .await
            .unwrap();
        if account {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
                .bind(f.product)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE users SET status='ACTIVE' WHERE id=$1")
                .bind(f.product)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        } else {
            bounce(&pool, f.product, "REVIEWER").await;
        }
        let history = service.history(f.owner, f.proposal, h, None).await.unwrap();
        let old = history.entries.iter().find(|r| r.id == saved.id).unwrap();
        assert!(old.effective && old.reviewer_eligible && !old.valid_for_stored_context);
        assert!(
            history
                .entries
                .iter()
                .any(|r| r.reviewer_id == f.development && r.valid_for_stored_context)
        );
        let readiness = PgReviewReadiness::new(pool.clone());
        assert_eq!(
            readiness
                .fresh(f.owner, f.proposal, h, &factory)
                .await
                .unwrap()
                .evaluation
                .conclusion,
            ReadinessConclusion::Pending
        );
        let reads = git.reads.load(Ordering::SeqCst);
        assert!(
            service
                .submit(f.product, f.proposal, h, original, &factory)
                .await
                .unwrap()
                .replayed
        );
        assert_eq!(git.reads.load(Ordering::SeqCst), reads);
        assert_eq!(
            readiness
                .fresh(f.owner, f.proposal, h, &factory)
                .await
                .unwrap()
                .evaluation
                .conclusion,
            ReadinessConclusion::Pending
        );
        service
            .submit(
                f.product,
                f.proposal,
                h,
                super::super::request(&fp, ReviewDecision::ApproveAll),
                &factory,
            )
            .await
            .unwrap();
        assert_eq!(
            readiness
                .fresh(f.owner, f.proposal, h, &factory)
                .await
                .unwrap()
                .evaluation
                .conclusion,
            ReadinessConclusion::Success
        );
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn relevant_domain_changes_persist_but_unrelated_members_and_cosmetic_noops_do_not_invalidate_votes(
    pool: PgPool,
) {
    let (f, _, h, fp, factory) = super::super::ready(&pool, true).await;
    super::super::readiness::pair(&pool, &f, h, &fp, &factory).await;
    let other = user(&pool, f.org, "READER", vec![]).await;
    sqlx::query("UPDATE memberships SET role='CONTRIBUTOR' WHERE user_id=$1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET display_name='Updated label' WHERE id=$1")
        .bind(f.product)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET role=role,review_domains=review_domains WHERE user_id=$1")
        .bind(f.product)
        .execute(&pool)
        .await
        .unwrap();
    let service = PgOfficialReviews::new(pool.clone());
    assert!(
        service
            .history(f.owner, f.proposal, h, None)
            .await
            .unwrap()
            .entries
            .iter()
            .all(|r| r.valid_for_stored_context)
    );
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET review_domains=ARRAY[]::text[] WHERE user_id=$1")
        .bind(f.product)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET review_domains=ARRAY['PRODUCT'] WHERE user_id=$1")
        .bind(f.product)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        !service
            .history(f.owner, f.proposal, h, None)
            .await
            .unwrap()
            .entries
            .iter()
            .find(|r| r.reviewer_id == f.product)
            .unwrap()
            .valid_for_stored_context
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_inflight_approval_and_its_uncommitted_nonce_cannot_cross_a_revoke_restore_cycle(
    pool: PgPool,
) {
    let (f, git, h, fp, _) = super::super::ready(&pool, true).await;
    let service = Arc::new(PgOfficialReviews::new(pool.clone()));
    let request = super::super::request(&fp, ReviewDecision::ApproveAll);
    let _ = tokio::time::timeout(Duration::from_millis(5), git.started.notified()).await;
    git.blocked.store(true, Ordering::SeqCst);
    let actor = f.product;
    let proposal = f.proposal;
    let repo = f.repository;
    let running = {
        let service = service.clone();
        let input = request.clone();
        let source = git.clone();
        tokio::spawn(async move {
            service
                .submit(
                    actor,
                    proposal,
                    h,
                    input,
                    &crate::snapshots::Factory {
                        source,
                        repository: repo,
                    },
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), git.started.notified())
        .await
        .unwrap();
    bounce(&pool, actor, "REVIEWER").await;
    git.blocked.store(false, Ordering::SeqCst);
    git.release.notify_one();
    assert_eq!(
        running.await.unwrap().err(),
        Some(OfficialReviewError::Stale)
    );
    let factory = crate::snapshots::Factory {
        source: git.clone(),
        repository: repo,
    };
    let reads = git.reads.load(Ordering::SeqCst);
    assert_eq!(
        service
            .submit(actor, proposal, h, request, &factory)
            .await
            .err(),
        Some(OfficialReviewError::Stale)
    );
    assert_eq!(git.reads.load(Ordering::SeqCst), reads);
    assert_eq!(count(&pool, "official_reviews").await, 0);
    service
        .submit(
            actor,
            proposal,
            h,
            super::super::request(&fp, ReviewDecision::ApproveAll),
            &factory,
        )
        .await
        .unwrap();
    assert_eq!(count(&pool, "official_reviews").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn authority_history_survives_rejoining_and_cannot_be_manually_reset_or_reordered(
    pool: PgPool,
) {
    let (f, _, h, fp, factory) = super::super::ready(&pool, true).await;
    sqlx::query("UPDATE memberships SET review_domains=ARRAY['PRODUCT','DESIGN'] WHERE user_id=$1")
        .bind(f.product)
        .execute(&pool)
        .await
        .unwrap();
    super::super::readiness::pair(&pool, &f, h, &fp, &factory).await;
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM review_member_authority WHERE organization_id=$1 AND user_id=$2",
    )
    .bind(f.org)
    .bind(f.product)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memberships SET review_domains=ARRAY['DESIGN','PRODUCT','PRODUCT'] WHERE user_id=$1").bind(f.product).execute(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT version FROM review_member_authority WHERE organization_id=$1 AND user_id=$2"
        )
        .bind(f.org)
        .bind(f.product)
        .fetch_one(&pool)
        .await
        .unwrap(),
        version
    );
    assert!(
        PgOfficialReviews::new(pool.clone())
            .history(f.owner, f.proposal, h, None)
            .await
            .unwrap()
            .entries
            .iter()
            .all(|r| r.valid_for_stored_context)
    );
    assert!(
        sqlx::query(
            "UPDATE review_member_authority SET version=0 WHERE organization_id=$1 AND user_id=$2"
        )
        .bind(f.org)
        .bind(f.product)
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query("UPDATE users SET review_authority_version=9 WHERE id=$1")
            .bind(f.product)
            .execute(&pool)
            .await
            .is_err()
    );
    let person = user(&pool, f.org, "READER", vec![]).await;
    sqlx::query("DELETE FROM memberships WHERE organization_id=$1 AND user_id=$2")
        .bind(f.org)
        .bind(person)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,'READER')")
        .bind(f.org)
        .bind(person)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT version FROM review_member_authority WHERE organization_id=$1 AND user_id=$2"
        )
        .bind(f.org)
        .bind(person)
        .fetch_one(&pool)
        .await
        .unwrap(),
        2
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unstarted_old_check_cannot_be_recovered_after_authority_restore_but_a_fresh_operation_can_publish(
    pool: PgPool,
) {
    use specspace_infrastructure::review_checks::CheckStoreError as E;
    let (store, provider, worker, job, proposal) = setup_worker(&pool, true, 0).await;
    bounce(&pool, provider.actor, "CONTRIBUTOR").await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Stopped(job));
    assert_eq!(provider.creates.load(Ordering::SeqCst), 0);
    let org = sqlx::query_scalar("SELECT organization_id FROM proposals WHERE id=$1")
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    let operator = user(&pool, org, "ADMIN", vec![]).await;
    let (h, hash): (Uuid, String) = sqlx::query_as(
        "SELECT snapshot_id,request_hash FROM review_check_intents WHERE operation_id=$1",
    )
    .bind(provider.operation)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(matches!(
        store
            .recover(
                operator,
                proposal,
                provider.operation,
                Uuid::new_v4(),
                &hash
            )
            .await,
        Err(E::Stale)
    ));
    let fresh = store
        .evaluate(provider.actor, proposal, h, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(fresh.job_id)
    );
    assert_eq!(provider.creates.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn request_changes_is_not_cleared_by_an_authority_version_change(pool: PgPool) {
    let (f, _, h, fp, factory) = super::super::ready(&pool, true).await;
    let service = PgOfficialReviews::new(pool.clone());
    let saved = service
        .submit(
            f.product,
            f.proposal,
            h,
            super::super::request(&fp, ReviewDecision::RequestChanges),
            &factory,
        )
        .await
        .unwrap();
    bounce(&pool, f.product, "REVIEWER").await;
    assert!(
        service
            .history(f.owner, f.proposal, h, None)
            .await
            .unwrap()
            .entries
            .iter()
            .find(|r| r.id == saved.id)
            .unwrap()
            .valid_for_stored_context
    );
    let readiness = PgReviewReadiness::new(pool.clone());
    assert_eq!(
        readiness
            .fresh(f.owner, f.proposal, h, &factory)
            .await
            .unwrap()
            .evaluation
            .conclusion,
        ReadinessConclusion::Failure
    );
    super::super::readiness::pair(&pool, &f, h, &fp, &factory).await;
    assert_eq!(
        readiness
            .fresh(f.owner, f.proposal, h, &factory)
            .await
            .unwrap()
            .evaluation
            .conclusion,
        ReadinessConclusion::Success
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn rolled_back_changes_and_another_organizations_membership_do_not_invalidate_this_proposal(
    pool: PgPool,
) {
    let (store, provider, worker, job, proposal) = setup_worker(&pool, true, 0).await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    let (org,reviewer):(Uuid,Uuid)=sqlx::query_as("SELECT organization_id,reviewer_id FROM official_reviews WHERE proposal_id=$1 AND domain='PRODUCT' LIMIT 1").bind(proposal).fetch_one(&pool).await.unwrap();
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Other authority scope')")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role,review_domains) VALUES($1,$2,'REVIEWER',ARRAY['PRODUCT'])").bind(other).bind(reviewer).execute(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET role='READER' WHERE organization_id=$1 AND user_id=$2")
        .bind(other)
        .bind(reviewer)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET role='REVIEWER' WHERE organization_id=$1 AND user_id=$2")
        .bind(other)
        .bind(reviewer)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET role='READER' WHERE organization_id=$1 AND user_id=$2")
        .bind(org)
        .bind(reviewer)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT version FROM review_member_authority WHERE organization_id=$1 AND user_id=$2"
        )
        .bind(org)
        .bind(reviewer)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    assert!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .is_none()
    );
}
