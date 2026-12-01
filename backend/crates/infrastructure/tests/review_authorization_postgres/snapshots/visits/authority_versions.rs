use super::*;
use specspace_application::unit_approval::{UnitApprovalPageRequest, UnitApprovalRequest};
use specspace_infrastructure::unit_approvals::PgUnitApprovals;

#[sqlx::test(migrations = "../../migrations")]
async fn restored_membership_does_not_revive_individual_approvals_and_old_receipt_replay_is_read_only(
    pool: PgPool,
) {
    let mut r = ready(&pool).await;
    let units = PgReviewSnapshots::new(pool.clone())
        .units(r.f.product, r.f.proposal, r.snapshot, 0, 100)
        .await
        .unwrap();
    let unit = units
        .units
        .iter()
        .find(|u| {
            u.before.as_ref().is_none_or(|s| s.range.is_some())
                && u.after.as_ref().is_none_or(|s| s.range.is_some())
        })
        .unwrap();
    r.request.unit_id = unit.id.clone();
    for (side, present) in [
        (AnchorSide::Before, unit.before.is_some()),
        (AnchorSide::After, unit.after.is_some()),
    ] {
        if !present {
            continue;
        }
        let mut input = r.request.clone();
        input.side = side;
        let window = r
            .store
            .deliver(r.f.product, r.f.proposal, r.snapshot, input)
            .await
            .unwrap();
        r.store
            .acknowledge(r.f.product, r.f.proposal, r.snapshot, ack(&window))
            .await
            .unwrap();
    }
    let service = PgUnitApprovals::new(pool.clone());
    let request = UnitApprovalRequest {
        request_id: Uuid::new_v4(),
        expected_fingerprint: r.request.expected_fingerprint.clone(),
        domain: ReviewArea::Product,
        unit_id: r.request.unit_id.clone(),
    };
    let original = service
        .approve(r.f.product, r.f.proposal, r.snapshot, request.clone())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
        .bind(r.f.product)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET role='REVIEWER' WHERE user_id=$1")
        .bind(r.f.product)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let page = || UnitApprovalPageRequest {
        expected_fingerprint: r.request.expected_fingerprint.clone(),
        domain: ReviewArea::Product,
        offset: 0,
        limit: 100,
    };
    let current = service
        .page(r.f.product, r.f.proposal, r.snapshot, page())
        .await
        .unwrap();
    assert_eq!(current.approved_units, 0);
    assert!(
        current
            .units
            .iter()
            .find(|u| u.unit_id == r.request.unit_id)
            .unwrap()
            .approval_id
            .is_none()
    );
    let reads = r.source.reads.load(Ordering::SeqCst);
    assert!(
        service
            .approve(r.f.product, r.f.proposal, r.snapshot, request.clone())
            .await
            .unwrap()
            .replayed
    );
    assert_eq!(
        service
            .page(r.f.product, r.f.proposal, r.snapshot, page())
            .await
            .unwrap()
            .approved_units,
        0
    );
    let mut fresh = request;
    fresh.request_id = Uuid::new_v4();
    let renewed = service
        .approve(r.f.product, r.f.proposal, r.snapshot, fresh)
        .await
        .unwrap();
    assert_ne!(renewed.id, original.id);
    assert_eq!(
        service
            .page(r.f.product, r.f.proposal, r.snapshot, page())
            .await
            .unwrap()
            .approved_units,
        1
    );
    assert_eq!(r.source.reads.load(Ordering::SeqCst), reads);
}
