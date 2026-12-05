use specspace_infrastructure::restorations::{PgRestorations, RestorationRecoveryError};
use sqlx::PgPool;
use uuid::Uuid;

async fn proposal(pool: &PgPool, role: &str) -> Uuid {
    let (org, user, team, repository, proposal) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Restoration recovery test')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'restore-test',$1::text,'Recovery tester')")
        .bind(user).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,$3)")
        .bind(org)
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Recovery team')")
        .bind(team)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id) VALUES($1,$2,'GITHUB','9401','9402')")
        .bind(repository).bind(org).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,description,ui_impact) VALUES($1,$2,$3,'Recovery proposal','change/recovery',$4,$4,$5,'Synthetic proposal for recovery authorization','UNDECIDED')")
        .bind(proposal).bind(org).bind(repository).bind(user).bind(team).execute(pool).await.unwrap();
    proposal
}

#[sqlx::test(migrations = "../../migrations")]
async fn restoration_recovery_requires_an_active_organization_admin(pool: PgPool) {
    let contributor = proposal(&pool, "CONTRIBUTOR").await;
    let actor = contributor_actor(&pool, contributor).await;
    let result = PgRestorations::new(pool)
        .recover_unknown(actor, contributor, Uuid::new_v4())
        .await;
    assert!(matches!(result, Err(RestorationRecoveryError::Forbidden)));
}

async fn contributor_actor(pool: &PgPool, proposal: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT owner_id FROM proposals WHERE id=$1")
        .bind(proposal)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_recovery_does_not_admit_a_proposal_without_a_restoration_job(pool: PgPool) {
    let admin = proposal(&pool, "ADMIN").await;
    let actor = contributor_actor(&pool, admin).await;
    let result = PgRestorations::new(pool)
        .recover_unknown(actor, admin, Uuid::new_v4())
        .await;
    assert!(matches!(result, Err(RestorationRecoveryError::NotFound)));
}
