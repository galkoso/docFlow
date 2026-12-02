use super::*;
use specspace_application::proposal::IdempotencyKey;
use specspace_infrastructure::ref_refresh::{PgRefRefresh, RefRefreshError as E};
#[sqlx::test(migrations = "../../migrations")]
async fn ref_event_evidence_is_immutable_while_delivery_bookkeeping_can_advance_once(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    PgRefRefresh::new(pool.clone())
        .request(provider.actor, proposal, &key("durable-events"))
        .await
        .unwrap();
    let refs = Refs::new(Ok(sha(1)), Ok(sha(3)));
    assert!(
        matches!(observer(&pool,proposal,refs).await.run_once().await.unwrap(),W::Updated(p,_) if p==proposal)
    );
    specspace_infrastructure::github_webhooks::PgGitHubWebhooks::new(pool.clone())
        .accept(&super::webhooks::hint(Uuid::new_v4()))
        .await
        .unwrap();
    let events:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM outbox WHERE event_type IN ('PROPOSAL_REF_REFRESH_REQUESTED','PROPOSAL_REFS_SYNCHRONIZED','GITHUB_WEBHOOK_ACCEPTED')").fetch_all(&pool).await.unwrap();
    assert_eq!(events.len(), 3);
    for event in events {
        for query in [
            "UPDATE outbox SET payload='{}' WHERE id=$1",
            "UPDATE outbox SET event_type='OTHER' WHERE id=$1",
            "UPDATE outbox SET created_at=created_at+interval '1 second' WHERE id=$1",
            "DELETE FROM outbox WHERE id=$1",
        ] {
            assert!(sqlx::query(query).bind(event).execute(&pool).await.is_err());
        }
        assert_eq!(
            sqlx::query("UPDATE outbox SET sent_at=clock_timestamp() WHERE id=$1")
                .bind(event)
                .execute(&pool)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
        assert!(
            sqlx::query("UPDATE outbox SET sent_at=NULL WHERE id=$1")
                .bind(event)
                .execute(&pool)
                .await
                .is_err()
        );
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn expired_refresh_attempt_is_queued_and_only_a_reclaimed_observation_can_finish_it(
    pool: PgPool,
) {
    let (_, provider, _, proposal) = published(&pool).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    refs.blocked.store(true, Ordering::SeqCst);
    let sync = Arc::new(observer(&pool, proposal, refs.clone()).await);
    let store = PgRefRefresh::new(pool.clone());
    let ticket = store
        .request(provider.actor, proposal, &key("expired"))
        .await
        .unwrap();
    let task = tokio::spawn({
        let sync = sync.clone();
        async move { sync.run_once().await }
    });
    refs.started.notified().await;
    sqlx::query("UPDATE proposal_ref_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(proposal).execute(&pool).await.unwrap();
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "QUEUED"
    );
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::LeaseLost(proposal));
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "OBSERVED"
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn actor_quota_spans_organizations_and_proposal_quota_spans_actors(pool: PgPool) {
    let (_, first, _, p1) = published(&pool).await;
    let (_, second, _, p2) = published(&pool).await;
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) SELECT organization_id,$1,'READER' FROM proposals WHERE id=$2").bind(first.actor).bind(p2).execute(&pool).await.unwrap();
    let store = PgRefRefresh::new(pool.clone());
    for i in 0..10 {
        store
            .request(
                first.actor,
                if i % 2 == 0 { p1 } else { p2 },
                &key(&format!("actor-{i}")),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        store.request(first.actor, p2, &key("actor-full")).await,
        Err(E::Quota)
    );
    // Another actor remains free to fill the proposal's remaining five slots.
    for i in 0..5 {
        store
            .request(second.actor, p2, &key(&format!("proposal-{i}")))
            .await
            .unwrap();
    }
    assert_eq!(
        store.request(second.actor, p2, &key("proposal-full")).await,
        Err(E::Quota)
    );
    let p3 = copy_proposal(&pool, p2).await;
    store
        .request(second.actor, p3, &key("different-proposal"))
        .await
        .unwrap();
}
fn key(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).unwrap()
}
async fn copy_proposal(pool: &PgPool, source: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) SELECT $1,organization_id,repository_id,title,'change/'||$1::text,owner_id,author_id,team_id,'DRAFT',description,'UNDECIDED',base_sha,head_sha,target_sha FROM proposals WHERE id=$2")
        .bind(id).bind(source).execute(pool).await.unwrap();
    id
}
#[sqlx::test(migrations = "../../migrations")]
async fn reader_refresh_is_durable_scoped_and_applied_only_by_provider_observation(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(&pool)
        .await
        .unwrap();
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    let before = state(&pool, proposal).await;
    let store = PgRefRefresh::new(pool.clone());
    let ticket = store
        .request(provider.actor, proposal, &key("read-refresh"))
        .await
        .unwrap();
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "QUEUED"
    );
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 2);
    *refs.target.lock().unwrap() = VecDeque::from([Ok(sha(3))]);
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(state(&pool, proposal).await.1, "3".repeat(40));
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "OBSERVED"
    );
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("read-refresh"))
            .await
            .unwrap(),
        ticket
    );
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
}
#[sqlx::test(migrations = "../../migrations")]
async fn requests_during_io_survive_finish_and_observed_receipts_do_not_regress(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    let sync = Arc::new(observer(&pool, proposal, refs.clone()).await);
    let store = PgRefRefresh::new(pool.clone());
    let first = store
        .request(provider.actor, proposal, &key("first"))
        .await
        .unwrap();
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    refs.started.notified().await;
    let second = store
        .request(provider.actor, proposal, &key("second"))
        .await
        .unwrap();
    refs.blocked.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let sync = sync.clone();
        async move { sync.run_once().await }
    });
    refs.started.notified().await;
    let third = store
        .request(provider.actor, proposal, &key("third"))
        .await
        .unwrap();
    assert_eq!(
        store
            .status(provider.actor, proposal, first.request_id)
            .await
            .unwrap()
            .state,
        "OBSERVED"
    );
    assert_eq!(
        store
            .status(provider.actor, proposal, second.request_id)
            .await
            .unwrap()
            .state,
        "RUNNING"
    );
    assert_eq!(
        store
            .status(provider.actor, proposal, third.request_id)
            .await
            .unwrap()
            .state,
        "QUEUED"
    );
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::Unchanged(proposal));
    assert_eq!(
        store
            .status(provider.actor, proposal, third.request_id)
            .await
            .unwrap()
            .state,
        "QUEUED"
    );
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(
        store
            .status(provider.actor, proposal, third.request_id)
            .await
            .unwrap()
            .state,
        "OBSERVED"
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn refresh_cannot_bypass_provider_cooldown_or_unknown_content_mutation(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    let refs = Refs::new(
        Ok(sha(1)),
        Err(GitError::RateLimited {
            retry_after_seconds: Some(30),
        }),
    );
    let sync = observer(&pool, proposal, refs.clone()).await;
    let store = PgRefRefresh::new(pool.clone());
    let deferred = store
        .request(provider.actor, proposal, &key("initial-deferred"))
        .await
        .unwrap();
    assert_eq!(sync.run_once().await.unwrap(), W::Deferred(proposal));
    assert_eq!(
        store
            .status(provider.actor, proposal, deferred.request_id)
            .await
            .unwrap()
            .state,
        "DEFERRED"
    );
    let ticket = store
        .request(provider.actor, proposal, &key("cooldown"))
        .await
        .unwrap();
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "QUEUED"
    );
    sqlx::query(
        "UPDATE official_review_backoff SET until_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,state) SELECT $1,organization_id,id,owner_id,'COMMIT',$1::text,'synthetic refresh uncertainty','UNKNOWN' FROM proposals WHERE id=$2").bind(Uuid::new_v4()).bind(proposal).execute(&pool).await.unwrap();
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_exact_replay_is_free_and_new_requests_have_persistent_quota(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let pool = pool.clone();
        let actor = provider.actor;
        tasks.push(tokio::spawn(async move {
            PgRefRefresh::new(pool)
                .request(actor, proposal, &key("same-key"))
                .await
                .unwrap()
        }));
    }
    let mut ids = Vec::new();
    for task in tasks {
        ids.push(task.await.unwrap().request_id);
    }
    assert!(ids.iter().all(|id| *id == ids[0]));
    let store = PgRefRefresh::new(pool.clone());
    for i in 1..10 {
        store
            .request(provider.actor, proposal, &key(&format!("new-{i}")))
            .await
            .unwrap();
    }
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("over-quota"))
            .await,
        Err(E::Quota)
    );
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("same-key"))
            .await
            .unwrap()
            .request_id,
        ids[0]
    );
    assert_eq!(count(&pool, "proposal_ref_refresh").await, 10);
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action='PROPOSAL_REF_REFRESH_REQUESTED'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audits, 10);
}
#[sqlx::test(migrations = "../../migrations")]
async fn scope_binding_terminal_replay_and_reconfiguration_never_retarget_refresh(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    let store = PgRefRefresh::new(pool.clone());
    let ticket = store
        .request(provider.actor, proposal, &key("bound-key"))
        .await
        .unwrap();
    assert_eq!(
        store
            .status(Uuid::new_v4(), proposal, ticket.request_id)
            .await,
        Err(E::NotFound)
    );
    let other = copy_proposal(&pool, proposal).await;
    assert_eq!(
        store
            .request(provider.actor, other, &key("bound-key"))
            .await,
        Err(E::Conflict)
    );
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(proposal).execute(&pool).await.unwrap();
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await
            .unwrap()
            .state,
        "SUPERSEDED"
    );
    sqlx::query("UPDATE proposals SET state='CLOSED' WHERE id=$1")
        .bind(proposal)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("bound-key"))
            .await
            .unwrap(),
        ticket
    );
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("new-closed"))
            .await,
        Err(E::Conflict)
    );
    sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
        .bind(provider.actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store
            .request(provider.actor, proposal, &key("bound-key"))
            .await,
        Err(E::NotFound)
    );
    assert_eq!(
        store
            .status(provider.actor, proposal, ticket.request_id)
            .await,
        Err(E::NotFound)
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn failed_audit_rolls_back_request_and_retry_and_immutable_evidence_is_enforced(
    pool: PgPool,
) {
    let (_, provider, _, proposal) = published(&pool).await;
    sqlx::raw_sql("CREATE FUNCTION deny_refresh_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='PROPOSAL_REF_REFRESH_REQUESTED' THEN RAISE EXCEPTION 'synthetic audit failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER deny_refresh_audit BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION deny_refresh_audit();").execute(&pool).await.unwrap();
    let store = PgRefRefresh::new(pool.clone());
    assert_eq!(
        store.request(provider.actor, proposal, &key("retry")).await,
        Err(E::Unavailable)
    );
    assert_eq!(count(&pool, "proposal_ref_refresh").await, 0);
    sqlx::query("DROP TRIGGER deny_refresh_audit ON audit_events")
        .execute(&pool)
        .await
        .unwrap();
    store
        .request(provider.actor, proposal, &key("retry"))
        .await
        .unwrap();
    for query in [
        "UPDATE proposal_ref_refresh SET repository_version=repository_version+1",
        "DELETE FROM proposal_ref_refresh",
        "TRUNCATE proposal_ref_refresh",
    ] {
        assert!(sqlx::query(query).execute(&pool).await.is_err());
    }
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO proposal_ref_refresh(id,organization_id,proposal_id,repository_id,actor_id,idempotency_key,repository_version,audit_id,event_id) SELECT $1,organization_id,proposal_id,repository_id,actor_id,'orphan',repository_version,$2,$3 FROM proposal_ref_refresh LIMIT 1").bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    assert_eq!(count(&pool, "proposal_ref_refresh").await, 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn organization_quota_spans_actors_and_proposals_without_charging_replay(pool: PgPool) {
    let (_, provider, _, proposal) = published(&pool).await;
    let mut proposals = vec![proposal];
    for _ in 0..6 {
        proposals.push(copy_proposal(&pool, proposal).await);
    }
    let mut actors = vec![provider.actor];
    for _ in 0..6 {
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'fixture',$1::text,'Synthetic refresh reader')").bind(actor).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memberships(organization_id,user_id,role) SELECT organization_id,$1,'READER' FROM proposals WHERE id=$2").bind(actor).bind(proposal).execute(&pool).await.unwrap();
        actors.push(actor);
    }
    let store = PgRefRefresh::new(pool.clone());
    for i in 0..60 {
        store
            .request(actors[i / 10], proposals[i % 7], &key(&format!("org-{i}")))
            .await
            .unwrap();
    }
    assert_eq!(
        store
            .request(actors[6], proposals[6], &key("over-org"))
            .await,
        Err(E::Quota)
    );
    store
        .request(actors[0], proposals[0], &key("org-0"))
        .await
        .unwrap();
    assert_eq!(count(&pool, "proposal_ref_refresh").await, 60);
}
