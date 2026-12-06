use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use specspace_api::{AppState, auth::CookiePolicy, router};
use specspace_infrastructure::sessions::SessionStore;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

async fn user(pool: &PgPool) -> Uuid {
    let user = Uuid::new_v4();
    let org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'HTTP fixture')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users (id, issuer, external_subject, display_name) VALUES ($1, 'test', $1::text, 'Synthetic Reader')").bind(user).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, 'READER')",
    )
    .bind(org)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    user
}

#[sqlx::test(migrations = "../../migrations")]
async fn me_uses_server_session_and_ignores_client_identity_headers(pool: PgPool) {
    let user = user(&pool).await;
    let credentials = SessionStore::new(pool.clone())
        .mint(user, 3600)
        .await
        .unwrap();
    let app = router(AppState::new(pool));
    let unauthenticated = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/me")
                .header(
                    "Cookie",
                    format!(
                        "__Host-specspace-session={}",
                        credentials.session_cookie_value()
                    ),
                )
                .header("X-User-Id", Uuid::new_v4().to_string())
                .header("X-Role", "ADMIN")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["user_id"], user.to_string());
    assert_eq!(body["memberships"][0]["role"], "READER");
    assert_eq!(body["capabilities"]["read_specification"], true);
    assert_eq!(body["capabilities"]["merge"], false);
    assert_eq!(body["capabilities"]["manage_policy"], false);
}

#[sqlx::test(migrations = "../../migrations")]
async fn logout_requires_origin_and_csrf_then_revokes_only_the_current_session(pool: PgPool) {
    let user = user(&pool).await;
    let sessions = SessionStore::new(pool.clone());
    let credentials = sessions.mint(user, 3600).await.unwrap();
    let other = sessions.mint(user, 3600).await.unwrap();
    let mut state = AppState::new(pool);
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    let app = router(state);
    for (origin, csrf, status) in [
        ("http://localhost:4200", "", StatusCode::FORBIDDEN),
        (
            "https://attacker.example",
            credentials.csrf_cookie_value(),
            StatusCode::FORBIDDEN,
        ),
        (
            "http://localhost:4200",
            credentials.csrf_cookie_value(),
            StatusCode::NO_CONTENT,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/logout")
                    .header(
                        "Cookie",
                        format!("specspace-session={}", credentials.session_cookie_value()),
                    )
                    .header("Origin", origin)
                    .header("X-XSRF-TOKEN", csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    assert!(
        sessions
            .authenticate(credentials.session_cookie_value())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        sessions
            .authenticate(other.session_cookie_value())
            .await
            .unwrap()
            .is_some()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn malformed_ai_import_archive_is_rejected_before_creating_import_state(pool: PgPool) {
    let actor = user(&pool).await;
    let credentials = SessionStore::new(pool.clone())
        .mint(actor, 3600)
        .await
        .unwrap();
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    let app = router(state);
    let proposal = Uuid::new_v4();
    let bundle = Uuid::new_v4();
    let mut symlink = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in [
        ("result.json", b"{}".as_slice()),
        ("changes.json", b"{}".as_slice()),
    ] {
        symlink
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut symlink, content).unwrap();
    }
    symlink
        .add_symlink(
            "files/docs/link.md",
            "target.md",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    let bomb = zip_entries(&[
        ("result.json", b"{}"),
        ("changes.json", b"{}"),
        ("files/docs/a.md", &vec![b'a'; 32 * 1024]),
    ]);
    for bytes in [
        b"not a zip archive".to_vec(),
        b"PK\x03\x04truncated".to_vec(),
        zip_entries(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/../secret.md", b"untrusted"),
        ]),
        zip_entries(&[
            ("result.json", b"{}"),
            ("RESULT.JSON", b"{}"),
            ("changes.json", b"{}"),
        ]),
        symlink.finish().unwrap().into_inner(),
        bomb,
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/proposals/{proposal}/exports/{bundle}/imports"
                    ))
                    .header(
                        "Cookie",
                        format!("specspace-session={}", credentials.session_cookie_value()),
                    )
                    .header("X-Expected-Actor", actor.to_string())
                    .header("Origin", "http://localhost:4200")
                    .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                    .header("Content-Type", "application/zip")
                    .body(Body::from(bytes))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(body["error"]["code"], "INVALID_IMPORT_ARCHIVE");
    }
    for (cookie, csrf, expected) in [
        (
            None,
            Some(credentials.csrf_cookie_value()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some(credentials.session_cookie_value()),
            Some("invalid"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!(
                "/api/v1/proposals/{proposal}/exports/{bundle}/imports"
            ))
            .header("X-Expected-Actor", actor.to_string())
            .header("Origin", "http://localhost:4200")
            .header("Content-Type", "application/zip");
        if let Some(cookie) = cookie {
            request = request.header("Cookie", format!("specspace-session={cookie}"));
        }
        if let Some(csrf) = csrf {
            request = request.header("X-XSRF-TOKEN", csrf);
        }
        let response = app
            .clone()
            .oneshot(
                request
                    .body(Body::from(b"not a zip archive".as_slice()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let durable: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM ai_import_sessions),(SELECT count(*) FROM jobs WHERE kind='IMPORT_APPLY'),(SELECT count(*) FROM outbox WHERE event_type LIKE '%IMPORT%')")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(durable, (0, 0, 0));
}
