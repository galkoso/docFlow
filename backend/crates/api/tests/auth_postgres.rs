use axum::{
    Json, Router,
    body::Body,
    extract::{Form, State},
    http::{Request, StatusCode},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::BodyExt;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use specspace_api::{AppState, auth::CookiePolicy, router};
use specspace_application::{book::BookError, reader::BookProviderFactory};
use specspace_domain::{BranchName, RepositoryPath};
use specspace_git_adapter::{
    CommitMetadata, CommitReceipt, CommitRequest, CommitSha, FileChange, FileEntry, FileMode,
    GitError, GitProvider, MergeIntoBranchResult,
};
use specspace_infrastructure::bundle_storage::{BundleObjectStore, BundleStorageError};
use specspace_infrastructure::sessions::SessionStore;
use sqlx::PgPool;
use std::{
    collections::HashMap,
    io::Write,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use uuid::Uuid;

struct MemoryBundleObjects(Mutex<HashMap<String, Vec<u8>>>);

#[async_trait::async_trait]
impl BundleObjectStore for MemoryBundleObjects {
    fn key(&self, organization: Uuid, bundle: Uuid) -> Result<String, BundleStorageError> {
        Ok(format!("specspace/exports/{organization}/{bundle}.zip"))
    }
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), BundleStorageError> {
        self.0.lock().unwrap().insert(key.into(), bytes);
        Ok(())
    }
    async fn get(&self, key: &str, max_bytes: usize) -> Result<Vec<u8>, BundleStorageError> {
        self.0
            .lock()
            .unwrap()
            .get(key)
            .filter(|bytes| bytes.len() <= max_bytes)
            .cloned()
            .ok_or(BundleStorageError::Unavailable)
    }
    async fn signed_get(&self, _: &str) -> Result<url::Url, BundleStorageError> {
        url::Url::parse("https://storage.example.test/signed.zip")
            .map_err(|_| BundleStorageError::Unavailable)
    }
    async fn delete(&self, key: &str) -> Result<(), BundleStorageError> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

struct SnapshotProvider {
    head: Mutex<CommitSha>,
    files: Mutex<Vec<FileEntry>>,
    text: Mutex<HashMap<String, String>>,
    receipt: Mutex<Option<(CommitSha, CommitSha, Uuid, Uuid, String)>>,
}

#[async_trait::async_trait]
impl GitProvider for SnapshotProvider {
    async fn main_head(&self) -> Result<CommitSha, GitError> {
        Ok(self.head.lock().unwrap().clone())
    }
    async fn branch_head(&self, _: &BranchName) -> Result<CommitSha, GitError> {
        Ok(self.head.lock().unwrap().clone())
    }
    async fn create_branch(&self, _: &BranchName, _: &CommitSha) -> Result<CommitSha, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn commit(&self, request: CommitRequest<'_>) -> Result<CommitSha, GitError> {
        let mut head = self.head.lock().unwrap();
        if *head != *request.expected_head {
            return Err(GitError::HeadMismatch);
        }
        let parent = head.clone();
        let next_sha = if parent.as_str() == "d".repeat(40) {
            "e".repeat(40)
        } else {
            "d".repeat(40)
        };
        let next = CommitSha::parse(next_sha)?;
        let mut files = self.files.lock().unwrap();
        let mut text = self.text.lock().unwrap();
        for change in request.changes {
            match change {
                FileChange::Put { path, content } => {
                    let source =
                        String::from_utf8(content.clone()).map_err(|_| GitError::InvalidInput)?;
                    text.insert(path.as_str().to_owned(), source);
                    files.retain(|entry| entry.path != *path);
                    files.push(FileEntry {
                        path: path.clone(),
                        blob_sha: CommitSha::parse(git_blob_sha(content))?,
                        size: content.len() as u64,
                        mode: FileMode::Regular,
                    });
                }
                FileChange::Delete { path } => {
                    text.remove(path.as_str());
                    files.retain(|entry| entry.path != *path);
                }
            }
        }
        *head = next.clone();
        let receipt_message =
            if specspace_git_adapter::receipt::has_reserved_trailer(request.message) {
                request.message.to_owned()
            } else {
                format!(
                    "{}\n\nSpecSpace-Operation: {}\nSpecSpace-Actor: {}",
                    request.message, request.operation_id, request.actor_id
                )
            };
        *self.receipt.lock().unwrap() = Some((
            next.clone(),
            parent,
            request.operation_id,
            request.actor_id,
            receipt_message,
        ));
        Ok(next)
    }
    async fn merge_into_branch(
        &self,
        _: Uuid,
        _: Uuid,
        _: &BranchName,
        _: &CommitSha,
        _: &CommitSha,
    ) -> Result<MergeIntoBranchResult, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn read_text(&self, _: &CommitSha, path: &RepositoryPath) -> Result<String, GitError> {
        self.text
            .lock()
            .unwrap()
            .get(path.as_str())
            .cloned()
            .ok_or(GitError::FileMissing)
    }
    async fn read_bytes(
        &self,
        _: &CommitSha,
        path: &RepositoryPath,
        max: usize,
    ) -> Result<Vec<u8>, GitError> {
        let bytes = self
            .text
            .lock()
            .unwrap()
            .get(path.as_str())
            .cloned()
            .ok_or(GitError::FileMissing)?
            .into_bytes();
        if bytes.len() > max {
            return Err(GitError::ResponseTooLarge);
        }
        Ok(bytes)
    }
    async fn list_files(&self, _: &CommitSha) -> Result<Vec<FileEntry>, GitError> {
        Ok(self.files.lock().unwrap().clone())
    }
    async fn commit_metadata(&self, _: &CommitSha) -> Result<CommitMetadata, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn commit_receipt(&self, commit: &CommitSha) -> Result<CommitReceipt, GitError> {
        let receipt = self.receipt.lock().unwrap();
        let Some((sha, parent, _, _, message)) =
            receipt.as_ref().filter(|value| &value.0 == commit)
        else {
            return Err(GitError::FileMissing);
        };
        Ok(CommitReceipt {
            sha: sha.clone(),
            tree: sha.clone(),
            parents: vec![parent.clone()],
            committed_at: "2026-12-06T00:00:00Z".parse().unwrap(),
            message: message.clone(),
        })
    }
    async fn merge_base(&self, _: &CommitSha, _: &CommitSha) -> Result<CommitSha, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn is_ancestor(
        &self,
        ancestor: &CommitSha,
        descendant: &CommitSha,
    ) -> Result<bool, GitError> {
        Ok(ancestor == descendant
            || (ancestor.as_str() == "b".repeat(40) && descendant == &*self.head.lock().unwrap())
            || (ancestor.as_str() == "d".repeat(40) && descendant.as_str() == "e".repeat(40)))
    }
}

struct SnapshotSource(Arc<SnapshotProvider>);

#[async_trait::async_trait]
impl BookProviderFactory for SnapshotSource {
    async fn provider(&self, _: Uuid) -> Result<Arc<dyn GitProvider>, BookError> {
        Ok(self.0.clone())
    }
}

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

fn mark_zip_encrypted(mut bytes: Vec<u8>) -> Vec<u8> {
    let local_headers: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, signature)| (signature == b"PK\x03\x04").then_some(index))
        .collect();
    for index in local_headers {
        bytes[index + 6] |= 1;
    }
    let directory_headers: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, signature)| (signature == b"PK\x01\x02").then_some(index))
        .collect();
    for index in directory_headers {
        bytes[index + 8] |= 1;
    }
    bytes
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

async fn user_with_organization(pool: &PgPool) -> (Uuid, Uuid) {
    let user = Uuid::new_v4();
    let org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'HTTP fixture')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users (id, issuer, external_subject, display_name) VALUES ($1, 'test', $1::text, 'Synthetic Reader')").bind(user).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, 'CONTRIBUTOR')",
    )
    .bind(org)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    (user, org)
}

struct LocalOidcProvider {
    origin: String,
    signing_key: EncodingKey,
    jwk: Value,
    nonce: Mutex<String>,
    challenge: Mutex<String>,
}

async fn oidc_discovery(State(provider): State<Arc<LocalOidcProvider>>) -> Json<Value> {
    Json(json!({
        "issuer": provider.origin,
        "authorization_endpoint": format!("{}/authorize", provider.origin),
        "token_endpoint": format!("{}/token", provider.origin),
        "jwks_uri": format!("{}/jwks", provider.origin),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
        "code_challenge_methods_supported": ["S256"]
    }))
}

async fn oidc_jwks(State(provider): State<Arc<LocalOidcProvider>>) -> Json<Value> {
    Json(json!({"keys": [provider.jwk]}))
}

async fn oidc_token(
    State(provider): State<Arc<LocalOidcProvider>>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "synthetic-code");
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
        *provider.challenge.lock().unwrap()
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let access_token = "synthetic-access-token";
    let at_hash = URL_SAFE_NO_PAD.encode(&Sha256::digest(access_token.as_bytes())[..16]);
    let claims = json!({
        "iss": provider.origin,
        "sub": "synthetic-subject",
        "aud": "synthetic-client",
        "iat": now,
        "exp": now + 300,
        "nonce": *provider.nonce.lock().unwrap(),
        "at_hash": at_hash
    });
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("synthetic-key".into());
    let id_token = encode(&header, &claims, &provider.signing_key).unwrap();
    Json(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": 3600,
        "id_token": id_token
    }))
}

fn rsa_jwk(private_key: &[u8]) -> Value {
    let mut child = Command::new("openssl")
        .args(["rsa", "-noout", "-modulus"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(private_key)
        .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let modulus = String::from_utf8(output.stdout).unwrap();
    let hex = modulus.trim().strip_prefix("Modulus=").unwrap();
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect::<Vec<_>>();
    json!({
        "kty": "RSA", "kid": "synthetic-key", "use": "sig", "alg": "RS256",
        "n": URL_SAFE_NO_PAD.encode(bytes), "e": "AQAB"
    })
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
async fn oidc_login_callback_creates_a_browser_bound_session_and_profile(pool: PgPool) {
    let private = Command::new("openssl")
        .args(["genrsa", "-traditional", "2048"])
        .output()
        .unwrap();
    assert!(private.status.success());
    let jwk = rsa_jwk(&private.stdout);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let provider = Arc::new(LocalOidcProvider {
        origin: issuer.clone(),
        signing_key: EncodingKey::from_rsa_pem(&private.stdout).unwrap(),
        jwk,
        nonce: Mutex::new(String::new()),
        challenge: Mutex::new(String::new()),
    });
    let provider_app = Router::new()
        .route("/.well-known/openid-configuration", get(oidc_discovery))
        .route("/jwks", get(oidc_jwks))
        .route("/token", post(oidc_token))
        .with_state(provider.clone());
    let provider_server = tokio::spawn(async move {
        axum::serve(listener, provider_app).await.unwrap();
    });

    let user_id = Uuid::new_v4();
    let organization = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'OIDC callback fixture')")
        .bind(organization)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,$2,'synthetic-subject','OIDC Reader')")
        .bind(user_id)
        .bind(&issuer)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,'READER')")
        .bind(organization)
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();

    let oidc = specspace_infrastructure::oidc::Oidc::new(
        &issuer,
        "synthetic-client",
        "synthetic-secret",
        "http://127.0.0.1:3000/api/v1/auth/callback",
        specspace_infrastructure::oidc::Deployment::LocalDevelopment,
    )
    .unwrap();
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    state.oidc = Some(Arc::new(oidc));
    let app = router(state);
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::TEMPORARY_REDIRECT);
    let redirect = url::Url::parse(login.headers()["location"].to_str().unwrap()).unwrap();
    let query: HashMap<_, _> = redirect
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["code_challenge_method"], "S256");
    *provider.nonce.lock().unwrap() = query["nonce"].clone();
    *provider.challenge.lock().unwrap() = query["code_challenge"].clone();
    let login_cookie = login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert!(login_cookie.starts_with("specspace-login="));

    let mut callback = url::Url::parse("http://localhost").unwrap();
    callback.set_path("/api/v1/auth/callback");
    callback
        .query_pairs_mut()
        .append_pair("state", &query["state"])
        .append_pair("code", "synthetic-code");
    let callback_uri = format!("{}?{}", callback.path(), callback.query().unwrap());
    let callback_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&callback_uri)
                .header("Cookie", &login_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(callback_response.status(), StatusCode::SEE_OTHER);
    assert_eq!(callback_response.headers()["location"], "/specification");
    let session_cookie = callback_response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("specspace-session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let profile = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/me")
                .header("Cookie", session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(profile.status(), StatusCode::OK);
    let profile: Value =
        serde_json::from_slice(&profile.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(profile["user_id"], user_id.to_string());
    assert_eq!(profile["display_name"], "OIDC Reader");
    assert_eq!(profile["memberships"][0]["role"], "READER");
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&callback_uri)
                .header("Cookie", login_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let replay_body: Value =
        serde_json::from_slice(&replay.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(replay_body["error"]["code"], "LOGIN_STATE_INVALID");
    let session_count: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id=$1")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(session_count, 1);
    provider_server.abort();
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
            ("changes.json", b"{}"),
            ("files/docs/cafe\u{301}.md", b"non-canonical Unicode path"),
        ]),
        zip_entries(&[
            ("result.json", b"{}"),
            ("RESULT.JSON", b"{}"),
            ("changes.json", b"{}"),
        ]),
        zip_entries(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("policy.json", b"{\"allow\":true}"),
        ]),
        zip_entries(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/nested.zip", b"PK\x03\x04nested archive payload"),
        ]),
        mark_zip_encrypted(zip_entries(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
        ])),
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

#[sqlx::test(migrations = "../../migrations")]
async fn valid_ai_import_archive_for_unknown_bundle_is_not_staged(pool: PgPool) {
    let (actor, organization) = user_with_organization(&pool).await;
    let (team, repository, proposal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Import route fixture')")
        .bind(team)
        .bind(organization)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id) VALUES($1,$2,'GITHUB','import-route-fixture','fixture')")
        .bind(repository)
        .bind(organization)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) VALUES($1,$2,$3,'Import route fixture','change/import-route-fixture',$4,$4,$5,'DRAFT','Synthetic proposal for import route testing','UNDECIDED',$6,$7,$8)")
        .bind(proposal)
        .bind(organization)
        .bind(repository)
        .bind(actor)
        .bind(team)
        .bind("a".repeat(40))
        .bind("b".repeat(40))
        .bind("c".repeat(40))
        .execute(&pool)
        .await
        .unwrap();

    let credentials = SessionStore::new(pool.clone())
        .mint(actor, 3600)
        .await
        .unwrap();
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    let app = router(state);
    let (foreign_actor, foreign_organization) = user_with_organization(&pool).await;
    let (foreign_team, foreign_repository, foreign_proposal) =
        (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Foreign import fixture')",
    )
    .bind(foreign_team)
    .bind(foreign_organization)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id) VALUES($1,$2,'GITHUB','foreign-import-route-fixture','fixture')")
        .bind(foreign_repository)
        .bind(foreign_organization)
        .execute(&pool)
        .await
        .unwrap();
    let foreign_head = "e".repeat(40);
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) VALUES($1,$2,$3,'Foreign import fixture','change/foreign-import-route',$4,$4,$5,'DRAFT','Synthetic proposal for tenant import test','UNDECIDED',$6,$7,$8)")
        .bind(foreign_proposal)
        .bind(foreign_organization)
        .bind(foreign_repository)
        .bind(foreign_actor)
        .bind(foreign_team)
        .bind("d".repeat(40))
        .bind(&foreign_head)
        .bind("f".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
    let export_store = specspace_infrastructure::ai_bundles::PgAiBundles::new(pool.clone());
    let export_request = specspace_infrastructure::ai_bundles::BundleExportRequest {
        proposal_id: foreign_proposal,
        actor_id: foreign_actor,
        expected_head_sha: foreign_head,
        scope: specspace_application::ai_bundle::BundleScope::Full,
        related_document_ids: vec![],
        coverage_index: None,
    };
    let ticket = export_store
        .reserve(
            &export_request,
            &specspace_application::proposal::IdempotencyKey::parse(Uuid::new_v4().to_string())
                .unwrap(),
        )
        .await
        .unwrap();
    let lease = export_store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    export_store
        .complete(
            &lease,
            specspace_infrastructure::ai_bundles::BundleExportResult {
                manifest: serde_json::json!({"bundle_id":ticket.bundle_id}),
                manifest_hash: "a".repeat(64),
                storage_key: "specspace/exports/foreign.zip".into(),
                archive_bytes: 10,
                file_count: 1,
                character_count: 10,
            },
        )
        .await
        .unwrap();

    let bundle = ticket.bundle_id;
    let bytes = zip_entries(&[("result.json", b"{}"), ("changes.json", b"{}")]);
    let response = app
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
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["error"]["code"], "NOT_FOUND");
    let durable: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM ai_import_sessions),(SELECT count(*) FROM outbox WHERE event_type LIKE '%IMPORT%')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(durable, (0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn valid_ai_import_is_staged_and_previewed_against_pinned_snapshots(pool: PgPool) {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use specspace_application::{
        ai_bundle::{BundleManifest, BundleScope},
        proposal::{IdempotencyKey, UiImpact},
        review_configuration::{
            ReviewArea, ReviewConfigurationRequest, ReviewSettings, ReviewerSelection,
        },
    };
    use specspace_infrastructure::ai_bundles::{
        BundleExportRequest, BundleExportResult, PgAiBundles,
    };
    use specspace_infrastructure::review_configuration::PgReviewConfiguration;
    use std::io::Write;

    let (actor, organization) = user_with_organization(&pool).await;
    let (team, repository, proposal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut head = "b".repeat(40);
    let base = "a".repeat(40);
    let target = "c".repeat(40);
    let branch = "change/import-preview";
    let original = "---\ndocument_id: DOC-A\ntitle: A\nowner_team: test\nschema_version: 1\n---\n\n<!-- ss:section:SEC-A -->\n## Body\n\nOriginal text.\n";
    let proposal_text = "---\ndocument_id: DOC-A\ntitle: A\nowner_team: test\nschema_version: 1\n---\n\n<!-- ss:section:SEC-A -->\n## Body\n\nManually edited text before export.\n\nIndependent paragraph.\n";
    let proposed = proposal_text.replace("Manually edited text before export.", "Updated text.");
    let original_b = "---\ndocument_id: DOC-B\ntitle: B\nowner_team: test\nschema_version: 1\n---\n\n<!-- ss:section:SEC-B -->\n## Body\n\nKeep this text.\n";
    let proposal_text_b = original_b;
    let proposed_b = proposal_text_b.replace("Keep this text.", "Do not select this update.");
    let created_c = "---\ndocument_id: DOC-C\ntitle: C\nowner_team: test\nschema_version: 1\n---\n\n<!-- ss:section:SEC-C -->\n## Body\n\nNewly added chapter.\n";
    let sha256 = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let proposal_sha = sha256(proposal_text.as_bytes());
    let proposal_sha_b = sha256(proposal_text_b.as_bytes());
    let catalog_text = serde_json::json!({
        "schema_version": 1,
        "documents": [
            {"document_id":"DOC-A","path":"docs/a.md"},
            {"document_id":"DOC-B","path":"docs/b.md"}
        ]
    })
    .to_string();
    let catalog_sha = git_blob_sha(catalog_text.as_bytes());
    let doc_sha = git_blob_sha(original.as_bytes());

    sqlx::query(
        "INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Import preview fixture')",
    )
    .bind(team)
    .bind(organization)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id,current_main_sha) VALUES($1,$2,'GITHUB','84001','84002',$3)")
        .bind(repository).bind(organization).bind(&target).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) VALUES($1,$2,$3,'Import preview fixture',$4,$5,$5,$6,'DRAFT','Synthetic proposal for valid import preview testing','UNDECIDED',$7,$8,$9)")
        .bind(proposal).bind(organization).bind(repository).bind(branch).bind(actor).bind(team).bind(&base).bind(&head).bind(&target).execute(&pool).await.unwrap();
    let source_question =
        specspace_infrastructure::product_questions::PgProductQuestions::new(pool.clone())
            .create(
                actor,
                proposal,
                specspace_application::product_question::CreateProductQuestion {
                    request_id: Uuid::new_v4(),
                    expected_proposal_version: 1,
                    text: "Should imported updates require review?".into(),
                    blocking: false,
                    proposed_answer: Some("Yes, after preview.".into()),
                },
            )
            .await
            .unwrap();

    let mut manifest = BundleManifest {
        schema_version: "1.0".into(),
        bundle_id: Uuid::new_v4(),
        organization_id: organization,
        repository_id: repository,
        proposal_id: proposal,
        branch: branch.into(),
        base_commit_sha: base.clone(),
        export_head_sha: head.clone(),
        policy_version: 1,
        created_at: "2026-12-06T00:00:00Z".into(),
        scope: BundleScope::Full,
        excluded_items: vec![],
        files: vec![
            specspace_application::ai_bundle::BundleFile {
                document_id: "DOC-A".into(),
                repository_path: "docs/a.md".into(),
                baseline_path: "baseline/docs/a.md".into(),
                proposal_path: "proposal/proposed-docs/a.md".into(),
                baseline_sha256: sha256(original.as_bytes()),
                proposal_sha256: proposal_sha.clone(),
            },
            specspace_application::ai_bundle::BundleFile {
                document_id: "DOC-B".into(),
                repository_path: "docs/b.md".into(),
                baseline_path: "baseline/docs/b.md".into(),
                proposal_path: "proposal/proposed-docs/b.md".into(),
                baseline_sha256: sha256(original_b.as_bytes()),
                proposal_sha256: proposal_sha_b.clone(),
            },
        ],
        context_files: vec![],
    };
    assert!(manifest.validate().is_ok());
    let mut export_zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    export_zip
        .start_file(
            "proposal/catalog.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    export_zip.write_all(catalog_text.as_bytes()).unwrap();
    export_zip
        .start_file(
            "proposal/proposed-docs/a.md",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    export_zip.write_all(proposal_text.as_bytes()).unwrap();
    export_zip
        .start_file(
            "proposal/proposed-docs/b.md",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    export_zip.write_all(proposal_text_b.as_bytes()).unwrap();
    let export_bytes = export_zip.finish().unwrap().into_inner();
    let live_storage = (std::env::var("SPECSPACE_TEST_LIVE_OBJECT_STORAGE").as_deref() == Ok("1"))
        .then(|| {
            specspace_infrastructure::bundle_storage::BundleStorage::from_environment()
                .expect("live object-storage test requires configured S3-compatible credentials")
        });
    let objects: Arc<dyn BundleObjectStore> = live_storage
        .as_ref()
        .map(|storage| Arc::new(storage.clone()) as Arc<dyn BundleObjectStore>)
        .unwrap_or_else(|| Arc::new(MemoryBundleObjects(Mutex::new(HashMap::new()))));

    let head_sha = CommitSha::parse(head.clone()).unwrap();
    let provider = Arc::new(SnapshotProvider {
        head: Mutex::new(head_sha.clone()),
        files: Mutex::new(vec![
            FileEntry {
                path: RepositoryPath::parse(".specspace/catalog.json").unwrap(),
                blob_sha: CommitSha::parse(catalog_sha).unwrap(),
                size: catalog_text.len() as u64,
                mode: FileMode::Regular,
            },
            FileEntry {
                path: RepositoryPath::parse("docs/a.md").unwrap(),
                blob_sha: CommitSha::parse(doc_sha.clone()).unwrap(),
                size: original.len() as u64,
                mode: FileMode::Regular,
            },
            FileEntry {
                path: RepositoryPath::parse("docs/b.md").unwrap(),
                blob_sha: CommitSha::parse(git_blob_sha(original_b.as_bytes())).unwrap(),
                size: original_b.len() as u64,
                mode: FileMode::Regular,
            },
        ]),
        text: Mutex::new(HashMap::from([
            (".specspace/catalog.json".into(), catalog_text),
            ("docs/a.md".into(), original.into()),
            ("docs/b.md".into(), original_b.into()),
        ])),
        receipt: Mutex::new(None),
    });
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    state.configure_book_source(Arc::new(SnapshotSource(provider.clone())));
    if let Some(storage) = live_storage.as_ref() {
        state.configure_bundle_storage(storage.clone());
    } else {
        state.configure_bundle_objects_for_tests(objects.clone());
    }
    let save_worker = state
        .save_worker(std::time::Duration::from_secs(30))
        .unwrap();
    let credentials = SessionStore::new(pool.clone())
        .mint(actor, 3600)
        .await
        .unwrap();
    let app = router(state);

    // Make a manual edit before reserving/exporting the AI bundle.
    let initial_manual = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/commits"))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": head,
                        "expected_proposal_version": 1,
                        "message": "Manually edit before external review",
                        "documents": [{
                            "document_id": "DOC-A",
                            "expected_document_sha256": sha256(original.as_bytes()),
                            "markdown": proposal_text,
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(initial_manual.status(), StatusCode::ACCEPTED);
    let initial_manual_ticket: serde_json::Value = serde_json::from_slice(
        &initial_manual
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert!(matches!(
        save_worker.run_once().await.unwrap(),
        specspace_infrastructure::save_worker::SaveWork::Completed(id)
            if id == Uuid::parse_str(initial_manual_ticket["job_id"].as_str().unwrap()).unwrap()
    ));
    head = "d".repeat(40);
    let head_sha = CommitSha::parse(head.clone()).unwrap();
    manifest.export_head_sha = head.clone();
    let pre_export_state: (String, i64) =
        sqlx::query_as("SELECT head_sha,version FROM proposals WHERE id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(pre_export_state, (head.clone(), 2));

    let journal = PgAiBundles::new(pool.clone());
    let ticket = journal
        .reserve(
            &BundleExportRequest {
                proposal_id: proposal,
                actor_id: actor,
                expected_head_sha: head.clone(),
                scope: BundleScope::Full,
                related_document_ids: vec![],
                coverage_index: None,
            },
            &IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap(),
        )
        .await
        .unwrap();
    // The export archive key is tied to the reserved bundle ID.
    let export_key = format!(
        "specspace/exports/{}/{}.zip",
        organization, ticket.bundle_id
    );
    objects
        .put(&export_key, export_bytes.clone())
        .await
        .unwrap();
    let manifest = BundleManifest {
        bundle_id: ticket.bundle_id,
        ..manifest
    };
    let lease = journal.claim(Uuid::new_v4()).await.unwrap().unwrap();
    journal
        .complete(
            &lease,
            BundleExportResult {
                manifest: serde_json::to_value(&manifest).unwrap(),
                manifest_hash: manifest.sha256().unwrap(),
                storage_key: export_key.clone(),
                archive_bytes: 1024,
                file_count: 4,
                character_count: (proposal_text.chars().count() + proposal_text_b.chars().count())
                    as i64,
            },
        )
        .await
        .unwrap();

    let reader = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'import-preview-reader',$1::text,'Import reader')")
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,'READER')")
        .bind(organization)
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
    let reader_credentials = SessionStore::new(pool.clone())
        .mint(reader, 3600)
        .await
        .unwrap();
    let reader_download = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/download",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!(
                        "specspace-session={}",
                        reader_credentials.session_cookie_value()
                    ),
                )
                .header("X-Expected-Actor", reader.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", reader_credentials.csrf_cookie_value())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reader_download.status(), StatusCode::NOT_FOUND);
    if live_storage.is_some() {
        let authorized_download = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/proposals/{proposal}/exports/{}/download",
                        ticket.bundle_id
                    ))
                    .header(
                        "Cookie",
                        format!("specspace-session={}", credentials.session_cookie_value()),
                    )
                    .header("X-Expected-Actor", actor.to_string())
                    .header("Origin", "http://localhost:4200")
                    .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authorized_download.status(), StatusCode::OK);
        let signed: serde_json::Value = serde_json::from_slice(
            &authorized_download
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        assert_eq!(signed["expires_in_seconds"], 900);
        let signed_url = signed["url"].as_str().unwrap();
        assert!(signed_url.contains("X-Amz-Signature="));
        assert!(signed_url.contains("X-Amz-Expires=900"));
        let downloaded = reqwest::get(signed_url).await.unwrap();
        assert_eq!(downloaded.status(), reqwest::StatusCode::OK);
        assert_eq!(downloaded.bytes().await.unwrap().as_ref(), export_bytes);
    }

    let result = serde_json::json!({
        "schema_version":"1.0", "bundle_id":ticket.bundle_id,
        "export_head_sha":head, "summary":"Update one selected document",
        "reviewed_document_ids":["DOC-A", "DOC-B"], "unreviewed_document_ids":[],
        "open_questions_file":"open-questions.json"
    });
    let open_questions = serde_json::json!({
        "schema_version":"1.0", "proposal_id":proposal, "export_head_sha":head,
        "questions":[{
            "id":"q-import-1", "text":"Should the optional update be reviewed?",
            "state":"PROPOSED", "blocking":false,
            "proposed_answer":"Yes, during product review.", "source":"IMPORTED",
            "status_label":"Imported — requires product review"
        }]
    });
    let decisions = format!(
        "# Product decisions\n\n## {}\n\nShould imported updates require review?\n\n**Blocking:** false\n\n**Decision:** Review each selected update before merge.\n",
        source_question.question_id
    );
    let changes = serde_json::json!({"operations":[
        {
            "action":"update", "path":"docs/a.md", "document_id":"DOC-A",
            "expected_export_sha256":proposal_sha, "content_path":"files/docs/a.md",
            "reason":"Clarify the behavior"
        },
        {
            "action":"update", "path":"docs/b.md", "document_id":"DOC-B",
            "expected_export_sha256":proposal_sha_b, "content_path":"files/docs/b.md",
            "reason":"Offer a second optional update"
        },
        {
            "action":"create", "path":"docs/c.md", "document_id":"DOC-C",
            "expected_export_sha256":null, "content_path":"files/docs/c.md",
            "reason":"Add the related chapter"
        }
    ]});
    let upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let mut unsupported_result = result.clone();
    unsupported_result["schema_version"] = serde_json::Value::String("9.9".into());
    let unsupported_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&unsupported_result)
                .unwrap()
                .as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let unsupported_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(unsupported_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        unsupported_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let unsupported_body: serde_json::Value = serde_json::from_slice(
        &unsupported_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(
        unsupported_body["error"]["code"],
        "UNSUPPORTED_RESULT_SCHEMA"
    );
    assert!(
        unsupported_body["error"]["message_he"]
            .as_str()
            .unwrap()
            .contains("הגרסאות הנתמכות כעת: 1.0")
    );

    let mut unknown_changes = changes.clone();
    unknown_changes["ignored"] = serde_json::json!(true);
    let unknown_schema_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&unknown_changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let unknown_schema_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(unknown_schema_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        unknown_schema_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let unknown_schema_body: serde_json::Value = serde_json::from_slice(
        &unknown_schema_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(
        unknown_schema_body["error"]["code"],
        "INVALID_IMPORT_RESULT"
    );
    let rejected_schema_writes: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM ai_import_sessions WHERE proposal_id=$1), \
         (SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY'), \
         (SELECT count(*) FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE o.proposal_id=$1 AND j.kind='IMPORT_APPLY'), \
         (SELECT count(*) FROM outbox WHERE entity_id=$1 AND event_type LIKE '%IMPORT%')",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rejected_schema_writes, (0, 0, 0, 0));

    for (invalid_identity, field) in [
        (
            {
                let mut result = result.clone();
                result["bundle_id"] = serde_json::Value::String(Uuid::new_v4().to_string());
                result
            },
            "bundle_id",
        ),
        (
            {
                let mut result = result.clone();
                result["export_head_sha"] = serde_json::Value::String("f".repeat(64));
                result
            },
            "export_head_sha",
        ),
    ] {
        let invalid_identity_upload = zip_entries(&[
            (
                "result.json",
                serde_json::to_string(&invalid_identity).unwrap().as_bytes(),
            ),
            (
                "changes.json",
                serde_json::to_string(&changes).unwrap().as_bytes(),
            ),
            ("files/docs/a.md", proposed.as_bytes()),
            ("files/docs/b.md", proposed_b.as_bytes()),
            ("files/docs/c.md", created_c.as_bytes()),
            (
                "open-questions.json",
                serde_json::to_string(&open_questions).unwrap().as_bytes(),
            ),
            ("decisions.md", decisions.as_bytes()),
        ]);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/proposals/{proposal}/exports/{}/imports",
                        ticket.bundle_id
                    ))
                    .header(
                        "Cookie",
                        format!("specspace-session={}", credentials.session_cookie_value()),
                    )
                    .header("X-Expected-Actor", actor.to_string())
                    .header("Origin", "http://localhost:4200")
                    .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                    .header("Content-Type", "application/zip")
                    .body(Body::from(invalid_identity_upload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(body["error"]["code"], "INVALID_IMPORT_IDENTITY", "{field}");
    }
    let rejected_identity_sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_import_sessions WHERE proposal_id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rejected_identity_sessions, 0);

    let extra_file_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        ("files/docs/unlisted.md", b"unlisted document"),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let extra_file_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(extra_file_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        extra_file_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let extra_file_body: serde_json::Value = serde_json::from_slice(
        &extra_file_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(extra_file_body["error"]["code"], "IMPORT_FILE_EXTRA");

    let missing_file_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/b.md", proposed_b.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let missing_file_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(missing_file_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_file_response.status(), StatusCode::ACCEPTED);
    let missing_file_staged: serde_json::Value = serde_json::from_slice(
        &missing_file_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let missing_file_session = missing_file_staged["import_session_id"].as_str().unwrap();
    let findings: serde_json::Value =
        sqlx::query_scalar("SELECT findings FROM ai_import_sessions WHERE id=$1")
            .bind(Uuid::parse_str(missing_file_session).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(findings[0]["code"], "IMPORT_FILE_MISSING");
    assert_eq!(findings[0]["path"], "files/docs/a.md");
    let repair_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{missing_file_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repair_preview_response.status(), StatusCode::OK);
    let repair_preview: serde_json::Value = serde_json::from_slice(
        &repair_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(repair_preview["state"], "NEEDS_REPAIR");
    assert_eq!(repair_preview["findings"][0]["code"], "IMPORT_FILE_MISSING");
    assert_eq!(repair_preview["findings"][0]["path"], "files/docs/a.md");
    assert_eq!(repair_preview["actions"].as_array().unwrap().len(), 0);
    assert_eq!(repair_preview["preview_digest"], "");

    let mut repaired_result = result.clone();
    repaired_result["summary"] = serde_json::Value::String("Repaired missing import file".into());
    let repaired_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&repaired_result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let repaired_stage_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(repaired_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repaired_stage_response.status(), StatusCode::ACCEPTED);
    let repaired_stage: serde_json::Value = serde_json::from_slice(
        &repaired_stage_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let repaired_session = repaired_stage["import_session_id"].as_str().unwrap();
    assert_ne!(repaired_session, missing_file_session);
    let predecessor: Option<Uuid> =
        sqlx::query_scalar("SELECT predecessor_id FROM ai_import_sessions WHERE id=$1")
            .bind(Uuid::parse_str(repaired_session).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        predecessor,
        Some(Uuid::parse_str(missing_file_session).unwrap())
    );
    assert_eq!(repaired_stage["findings"].as_array().unwrap().len(), 0);
    let repaired_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{repaired_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repaired_preview_response.status(), StatusCode::OK);
    let repaired_preview: serde_json::Value = serde_json::from_slice(
        &repaired_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(repaired_preview["state"], "READY");
    assert_eq!(repaired_preview["actions"].as_array().unwrap().len(), 3);
    assert!(
        !repaired_preview["preview_digest"]
            .as_str()
            .unwrap()
            .is_empty()
    );

    let wrong_document_id = proposed.replacen("document_id: DOC-A", "document_id: DOC-X", 1);
    let wrong_id_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", wrong_document_id.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let wrong_id_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(wrong_id_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_id_response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let wrong_id_body: serde_json::Value = serde_json::from_slice(
        &wrong_id_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(wrong_id_body["error"]["code"], "INVALID_IMPORT_DOCUMENT");

    let mut bad_hash_changes = changes.clone();
    bad_hash_changes["operations"][0]["expected_export_sha256"] =
        serde_json::Value::String("f".repeat(64));
    let bad_hash_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&bad_hash_changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let import_operations_before_bad_hash: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY'",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    let bad_hash_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(bad_hash_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_hash_response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bad_hash_body: serde_json::Value = serde_json::from_slice(
        &bad_hash_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(bad_hash_body["error"]["code"], "IMPORT_HASH_MISMATCH");
    let import_operations_after_bad_hash: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY'",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        import_operations_after_bad_hash, import_operations_before_bad_hash,
        "a mismatched exported source hash must be rejected before any Git write operation"
    );

    let mut bad_path_changes = changes.clone();
    bad_path_changes["operations"][0]["path"] =
        serde_json::Value::String("docs/renamed-without-rename.md".into());
    let bad_path_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&bad_path_changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let import_operations_before_bad_path: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY'",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    let bad_path_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(bad_path_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_path_response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bad_path_body: serde_json::Value = serde_json::from_slice(
        &bad_path_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(bad_path_body["error"]["code"], "INVALID_IMPORT_PATH");
    let import_operations_after_bad_path: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY'",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        import_operations_after_bad_path,
        import_operations_before_bad_path
    );
    let staged_repair_sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_import_sessions WHERE proposal_id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(staged_repair_sessions, 2);

    let mut forbidden_path_changes = changes.clone();
    forbidden_path_changes["operations"][0]["path"] =
        serde_json::Value::String(".github/workflows/pipeline.yml".into());
    let forbidden_path_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&result).unwrap().as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&forbidden_path_changes)
                .unwrap()
                .as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let forbidden_path_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(forbidden_path_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        forbidden_path_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let forbidden_path_body: serde_json::Value = serde_json::from_slice(
        &forbidden_path_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(forbidden_path_body["error"]["code"], "PATH_FORBIDDEN");
    let (sessions_after_forbidden_path, operations_after_forbidden_path): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM ai_import_sessions WHERE proposal_id=$1),(SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='IMPORT_APPLY')")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sessions_after_forbidden_path, staged_repair_sessions);
    assert_eq!(
        operations_after_forbidden_path,
        import_operations_before_bad_path
    );

    let staged_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(upload.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(staged_response.status(), StatusCode::ACCEPTED);
    let staged: serde_json::Value = serde_json::from_slice(
        &staged_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let session = staged["import_session_id"].as_str().unwrap();
    assert_eq!(staged["state"], "READY");

    let preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/proposals/{proposal}/imports/{session}"))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preview_response.status(), StatusCode::OK);
    let preview: serde_json::Value = serde_json::from_slice(
        &preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(preview["actions"].as_array().unwrap().len(), 3);
    assert_eq!(preview["actions"][0]["path"], "docs/a.md");
    assert_eq!(preview["actions"][0]["after"], proposed);
    assert_eq!(preview["actions"][1]["after"], proposed_b);
    assert_eq!(preview["actions"][2]["action"], "create");
    assert_eq!(preview["actions"][2]["path"], "docs/c.md");
    assert_eq!(preview["actions"][2]["after"], created_c);
    assert_eq!(preview["imported_questions"].as_array().unwrap().len(), 2);
    let imported_decision_id = format!("decision:{}", source_question.question_id);
    assert_eq!(preview["imported_questions"][0]["id"], imported_decision_id);
    assert_eq!(preview["imported_questions"][1]["id"], "q-import-1");

    // A concurrent edit to the same exported paragraph must return a three-sided
    // conflict preview, preserving the export baseline, live branch, and AI text.
    let conflict_proposed =
        proposal_text.replace("Manually edited text before export.", "AI proposed text.");
    let conflict_changes = serde_json::json!({"operations":[{
        "action":"update", "path":"docs/a.md", "document_id":"DOC-A",
        "expected_export_sha256":proposal_sha, "content_path":"files/docs/a.md",
        "reason":"Change the same paragraph"
    }]});
    let conflict_result = serde_json::json!({
        "schema_version":"1.0", "bundle_id":ticket.bundle_id,
        "export_head_sha":head, "summary":"Update one conflicting document",
        "reviewed_document_ids":["DOC-A", "DOC-B"], "unreviewed_document_ids":[],
        "open_questions_file":null
    });
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let conflict_upload = serde_json::json!({
        "result_json": encode(serde_json::to_string(&conflict_result).unwrap().as_bytes()),
        "changes_json": encode(serde_json::to_string(&conflict_changes).unwrap().as_bytes()),
        "files": {"files/docs/a.md": encode(conflict_proposed.as_bytes())}
    });
    let conflict_staged_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports/files",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(conflict_upload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict_staged_response.status(), StatusCode::ACCEPTED);
    let conflict_staged: serde_json::Value = serde_json::from_slice(
        &conflict_staged_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let conflict_session = conflict_staged["import_session_id"].as_str().unwrap();
    let concurrent = proposal_text.replace(
        "Manually edited text before export.",
        "Concurrent branch edit.",
    );
    *provider.text.lock().unwrap().get_mut("docs/a.md").unwrap() = concurrent.clone();
    for entry in provider.files.lock().unwrap().iter_mut() {
        if entry.path.as_str() == "docs/a.md" {
            entry.blob_sha = CommitSha::parse(git_blob_sha(concurrent.as_bytes())).unwrap();
            entry.size = concurrent.len() as u64;
        }
    }
    let conflict_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{conflict_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict_preview_response.status(), StatusCode::OK);
    let conflict_preview: serde_json::Value = serde_json::from_slice(
        &conflict_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(conflict_preview["state"], "CONFLICT");
    assert_eq!(conflict_preview["conflicts"][0]["path"], "docs/a.md");
    assert_eq!(conflict_preview["conflicts"][0]["base"], proposal_text);
    assert_eq!(
        conflict_preview["conflicts"][0]["current"],
        proposal_text.replace(
            "Manually edited text before export.",
            "Concurrent branch edit."
        )
    );
    assert_eq!(
        conflict_preview["conflicts"][0]["proposed"],
        conflict_proposed
    );
    *provider.text.lock().unwrap().get_mut("docs/a.md").unwrap() = proposal_text.into();
    for entry in provider.files.lock().unwrap().iter_mut() {
        if entry.path.as_str() == "docs/a.md" {
            entry.blob_sha = CommitSha::parse(git_blob_sha(proposal_text.as_bytes())).unwrap();
            entry.size = proposal_text.len() as u64;
        }
    }

    *provider.head.lock().unwrap() = CommitSha::parse("e".repeat(40)).unwrap();
    let stale_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{session}/apply"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": head_sha.as_str(),
                        "preview_digest": preview["preview_digest"],
                        "action_ids": ["0"],
                        "delete_confirmations": [],
                        "question_ids": ["q-import-1", imported_decision_id]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_response.status(), StatusCode::CONFLICT);
    let stale_body: serde_json::Value = serde_json::from_slice(
        &stale_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(stale_body["error"]["code"], "IMPORT_HEAD_CHANGED");
    let premature_operations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM git_operations WHERE id=$1")
            .bind(Uuid::parse_str(session).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(premature_operations, 0);

    let nonoverlap_current = proposal_text.replace(
        "Independent paragraph.",
        "Concurrent edit in an independent paragraph.",
    );
    *provider.text.lock().unwrap().get_mut("docs/a.md").unwrap() = nonoverlap_current.clone();
    for entry in provider.files.lock().unwrap().iter_mut() {
        if entry.path.as_str() == "docs/a.md" {
            entry.blob_sha = CommitSha::parse(git_blob_sha(nonoverlap_current.as_bytes())).unwrap();
            entry.size = nonoverlap_current.len() as u64;
        }
    }
    let mut nonoverlap_result = result.clone();
    nonoverlap_result["summary"] =
        serde_json::Value::String("Preserve an independent concurrent paragraph edit".into());
    let nonoverlap_upload = zip_entries(&[
        (
            "result.json",
            serde_json::to_string(&nonoverlap_result)
                .unwrap()
                .as_bytes(),
        ),
        (
            "changes.json",
            serde_json::to_string(&changes).unwrap().as_bytes(),
        ),
        ("files/docs/a.md", proposed.as_bytes()),
        ("files/docs/b.md", proposed_b.as_bytes()),
        ("files/docs/c.md", created_c.as_bytes()),
        (
            "open-questions.json",
            serde_json::to_string(&open_questions).unwrap().as_bytes(),
        ),
        ("decisions.md", decisions.as_bytes()),
    ]);
    let nonoverlap_stage_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(nonoverlap_upload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(nonoverlap_stage_response.status(), StatusCode::ACCEPTED);
    let nonoverlap_stage: serde_json::Value = serde_json::from_slice(
        &nonoverlap_stage_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let nonoverlap_session = nonoverlap_stage["import_session_id"].as_str().unwrap();
    let nonoverlap_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{nonoverlap_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(nonoverlap_preview_response.status(), StatusCode::OK);
    let nonoverlap_preview: serde_json::Value = serde_json::from_slice(
        &nonoverlap_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(nonoverlap_preview["state"], "READY");
    assert_eq!(
        nonoverlap_preview["actions"][0]["after"],
        proposed.replace(
            "Independent paragraph.",
            "Concurrent edit in an independent paragraph."
        )
    );
    *provider.text.lock().unwrap().get_mut("docs/a.md").unwrap() = proposal_text.into();
    for entry in provider.files.lock().unwrap().iter_mut() {
        if entry.path.as_str() == "docs/a.md" {
            entry.blob_sha = CommitSha::parse(git_blob_sha(proposal_text.as_bytes())).unwrap();
            entry.size = proposal_text.len() as u64;
        }
    }
    *provider.head.lock().unwrap() = head_sha.clone();

    let apply_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{session}/apply"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": head_sha.as_str(),
                        "preview_digest": preview["preview_digest"],
                        "action_ids": ["0", "2"],
                        "delete_confirmations": [],
                        "question_ids": ["q-import-1", imported_decision_id]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let apply_status = apply_response.status();
    let applied: serde_json::Value = serde_json::from_slice(
        &apply_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(apply_status, StatusCode::OK, "apply response: {applied}");
    assert_eq!(applied["state"], "APPLIED");
    assert_eq!(applied["head_sha"], "e".repeat(40));
    assert_eq!(
        provider
            .read_text(
                &CommitSha::parse("e".repeat(40)).unwrap(),
                &RepositoryPath::parse("docs/a.md").unwrap()
            )
            .await
            .unwrap(),
        proposed
    );
    assert_eq!(
        provider
            .read_text(
                &CommitSha::parse("e".repeat(40)).unwrap(),
                &RepositoryPath::parse("docs/c.md").unwrap()
            )
            .await
            .unwrap(),
        created_c
    );
    let committed_import_sha = provider
        .receipt
        .lock()
        .unwrap()
        .as_ref()
        .map(|receipt| receipt.0.as_str().to_owned());
    assert_eq!(committed_import_sha, Some("e".repeat(40)));
    assert_eq!(
        provider
            .read_text(
                &CommitSha::parse("e".repeat(40)).unwrap(),
                &RepositoryPath::parse("docs/b.md").unwrap()
            )
            .await
            .unwrap(),
        original_b
    );
    let committed_catalog: serde_json::Value = serde_json::from_str(
        &provider
            .read_text(
                &CommitSha::parse("e".repeat(40)).unwrap(),
                &RepositoryPath::parse(".specspace/catalog.json").unwrap(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(committed_catalog["documents"].as_array().unwrap().len(), 3);
    assert_eq!(committed_catalog["documents"][2]["document_id"], "DOC-C");

    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut fresh_folder_result = result.clone();
    fresh_folder_result["summary"] = serde_json::Value::String("Fresh folder-staged review".into());
    let folder_changes = serde_json::json!({"operations":[
        {
            "action":"update", "path":"docs/a.md", "document_id":"DOC-A",
            "expected_export_sha256":proposal_sha, "content_path":"files/docs/a.md",
            "reason":"Clarify the behavior"
        },
        {
            "action":"update", "path":"docs/b.md", "document_id":"DOC-B",
            "expected_export_sha256":proposal_sha_b, "content_path":"files/docs/b.md",
            "reason":"Offer a second optional update"
        }
    ]});
    let folder_upload = serde_json::json!({
        "result_json": encode(serde_json::to_string(&fresh_folder_result).unwrap().as_bytes()),
        "changes_json": encode(serde_json::to_string(&folder_changes).unwrap().as_bytes()),
        "files": {
            "files/docs/a.md": encode(proposed.as_bytes()),
            "files/docs/b.md": encode(proposed_b.as_bytes()),
            "open-questions.json": encode(serde_json::to_string(&open_questions).unwrap().as_bytes()),
            "decisions.md": encode(decisions.as_bytes())
        }
    });
    let folder_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports/files",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(folder_upload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(folder_response.status(), StatusCode::ACCEPTED);
    let folder_staged: serde_json::Value = serde_json::from_slice(
        &folder_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_ne!(folder_staged["import_session_id"], session);
    assert_eq!(folder_staged["state"], "READY");
    assert_eq!(folder_staged["replayed"], false);

    let folder_session = folder_staged["import_session_id"].as_str().unwrap();
    let folder_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{folder_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(folder_preview_response.status(), StatusCode::OK);
    let folder_preview: serde_json::Value = serde_json::from_slice(
        &folder_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(folder_preview["state"], "READY");
    assert_eq!(folder_preview["actions"].as_array().unwrap().len(), 2);

    let broken_link_b = proposal_text_b.replace(
        "Keep this text.",
        "Keep this text.\n\n[broken reference](ss:DOC-ABSENT#SEC-MISSING)",
    );
    let mut broken_link_result = fresh_folder_result.clone();
    broken_link_result["summary"] =
        serde_json::Value::String("Reject unresolved imported reference".into());
    let mut broken_link_upload = folder_upload.clone();
    broken_link_upload["result_json"] = serde_json::Value::String(encode(
        serde_json::to_string(&broken_link_result)
            .unwrap()
            .as_bytes(),
    ));
    broken_link_upload["files"]["files/docs/b.md"] =
        serde_json::Value::String(encode(broken_link_b.as_bytes()));
    let broken_link_staged_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports/files",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(broken_link_upload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(broken_link_staged_response.status(), StatusCode::ACCEPTED);
    let broken_link_staged: serde_json::Value = serde_json::from_slice(
        &broken_link_staged_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let broken_link_session = broken_link_staged["import_session_id"].as_str().unwrap();
    let broken_link_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{broken_link_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(broken_link_preview_response.status(), StatusCode::OK);
    let broken_link_preview: serde_json::Value = serde_json::from_slice(
        &broken_link_preview_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(broken_link_preview["actions"].as_array().unwrap().len(), 2);
    let broken_link_apply_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{broken_link_session}/apply"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": broken_link_preview["expected_head_sha"],
                        "preview_digest": broken_link_preview["preview_digest"],
                        "action_ids": ["1"],
                        "delete_confirmations": [],
                        "question_ids": []
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        broken_link_apply_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let broken_link_body: serde_json::Value = serde_json::from_slice(
        &broken_link_apply_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(
        broken_link_body["error"]["code"],
        "IMPORT_VALIDATION_FAILED"
    );
    assert_eq!(
        broken_link_body["error"]["details"]["findings"][0]["code"],
        "DOCUMENT_REFERENCE_MISSING"
    );
    assert_eq!(
        broken_link_body["error"]["details"]["findings"][0]["path"],
        "docs/b.md"
    );
    assert_eq!(
        broken_link_body["error"]["details"]["findings"][0]["severity"],
        "blocker"
    );
    let failed_link_operations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM git_operations WHERE id=$1")
            .bind(Uuid::parse_str(broken_link_session).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(failed_link_operations, 0);
    assert_eq!(provider.head.lock().unwrap().as_str(), "e".repeat(40));

    let folder_apply_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{folder_session}/apply"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": folder_preview["expected_head_sha"],
                        "preview_digest": folder_preview["preview_digest"],
                        "action_ids": ["0", "1"],
                        "delete_confirmations": [],
                        "question_ids": []
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(folder_apply_response.status(), StatusCode::OK);
    let folder_applied: serde_json::Value = serde_json::from_slice(
        &folder_apply_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(folder_applied["state"], "APPLIED");
    assert_eq!(folder_applied["head_sha"], "d".repeat(40));
    let applied_b = provider
        .read_text(
            &CommitSha::parse("d".repeat(40)).unwrap(),
            &RepositoryPath::parse("docs/b.md").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(applied_b, proposed_b);

    let mut expiry_tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE ai_import_sessions DISABLE TRIGGER ai_import_session_update")
        .execute(&mut *expiry_tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE ai_import_sessions SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(Uuid::parse_str(missing_file_session).unwrap())
    .execute(&mut *expiry_tx)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE ai_import_sessions ENABLE TRIGGER ai_import_session_update")
        .execute(&mut *expiry_tx)
        .await
        .unwrap();
    expiry_tx.commit().await.unwrap();
    let expired_preview_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/proposals/{proposal}/imports/{missing_file_session}"
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(expired_preview_response.status(), StatusCode::NOT_FOUND);
    let import_journal = specspace_infrastructure::ai_bundles::PgAiBundles::new(pool.clone());
    let expired_objects = import_journal.expired_import_objects(100).await.unwrap();
    let (expired_id, expired_key) = expired_objects
        .into_iter()
        .find(|(id, _)| *id == Uuid::parse_str(missing_file_session).unwrap())
        .expect("expired import should be selected for private-object cleanup");
    objects.delete(&expired_key).await.unwrap();
    import_journal
        .expire_import(expired_id, &expired_key)
        .await
        .unwrap();
    assert!(objects.get(&expired_key, 1024).await.is_err());
    let (expired_state, retained_record): (String, i64) = sqlx::query_as(
        "SELECT state,(SELECT count(*) FROM ai_import_sessions WHERE id=$1) FROM ai_import_sessions WHERE id=$1",
    )
    .bind(expired_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(expired_state, "EXPIRED");
    assert_eq!(retained_record, 1);

    let mut export_expiry_tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE export_bundles DISABLE TRIGGER export_bundle_update")
        .execute(&mut *export_expiry_tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE export_bundles SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(ticket.bundle_id)
    .execute(&mut *export_expiry_tx)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE export_bundles ENABLE TRIGGER export_bundle_update")
        .execute(&mut *export_expiry_tx)
        .await
        .unwrap();
    export_expiry_tx.commit().await.unwrap();
    let expired_download = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/download",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(expired_download.status(), StatusCode::NOT_FOUND);
    let expired_export_objects = import_journal.expired_export_objects(100).await.unwrap();
    let (expired_export_id, expired_export_key) = expired_export_objects
        .into_iter()
        .find(|(id, _)| *id == ticket.bundle_id)
        .expect("expired export should be selected for private-object cleanup");
    assert_eq!(expired_export_key, export_key);
    objects.delete(&expired_export_key).await.unwrap();
    assert!(
        import_journal
            .expire_export(expired_export_id, &expired_export_key)
            .await
            .unwrap()
    );
    assert!(objects.get(&expired_export_key, 1024).await.is_err());
    let (expired_export_state, retained_manifest, expiry_audit, expiry_outbox): (
        String,
        bool,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT b.status,b.manifest IS NOT NULL,(SELECT count(*) FROM audit_events WHERE action='AI_BUNDLE_EXPORT_EXPIRED' AND entity_id=b.proposal_id AND after_ref=b.id::text),(SELECT count(*) FROM outbox WHERE event_type='AI_BUNDLE_EXPORT_EXPIRED' AND entity_id=b.proposal_id AND payload->>'bundle_id'=b.id::text) FROM export_bundles b WHERE b.id=$1",
    )
    .bind(expired_export_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(expired_export_state, "EXPIRED");
    assert!(retained_manifest);
    assert_eq!((expiry_audit, expiry_outbox), (1, 1));

    sqlx::query("UPDATE organizations SET external_ai_export_enabled=false WHERE id=$1")
        .bind(organization)
        .execute(&pool)
        .await
        .unwrap();
    let revoked_download = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/download",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_download.status(), StatusCode::NOT_FOUND);
    let revoked_replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/exports/{}/imports",
                    ticket.bundle_id
                ))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Content-Type", "application/zip")
                .body(Body::from(upload.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_replay.status(), StatusCode::NOT_FOUND);
    let revoked_body: serde_json::Value = serde_json::from_slice(
        &revoked_replay
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(revoked_body["error"]["code"], "NOT_FOUND");
    let durable: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM ai_import_sessions WHERE id=$1),(SELECT count(*) FROM outbox WHERE event_type='AI_IMPORT_STAGED' AND payload->>'import_session_id'=$1::text)")
        .bind(Uuid::parse_str(session).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(durable, (1, 1));
    let finalized: (String, String, String, i64) = sqlx::query_as(
        "SELECT s.state,p.head_sha,g.state,p.version FROM ai_import_sessions s JOIN proposals p ON p.id=s.proposal_id JOIN git_operations g ON g.id=s.id WHERE s.id=$1",
    )
    .bind(Uuid::parse_str(session).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        finalized,
        ("APPLIED".into(), "d".repeat(40), "SUCCEEDED".into(), 4)
    );
    let main_head: String =
        sqlx::query_scalar("SELECT current_main_sha FROM repositories WHERE id=$1")
            .bind(repository)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(main_head, target);
    let audit_and_change_events: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM audit_events WHERE action='AI_IMPORT_APPLIED' AND entity_id=$1),(SELECT count(*) FROM outbox WHERE event_type='PROPOSAL_CONTENT_CHANGED' AND entity_id=$1)",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_and_change_events, (2, 3));
    let imported_question: (String, String, Option<String>) = sqlx::query_as(
        "SELECT q.source,q.source_item_id,r.question_text FROM product_questions q JOIN product_question_revisions r ON r.id=q.opening_revision WHERE q.source_reference=$1 AND q.source_item_id='q-import-1'",
    )
    .bind(Uuid::parse_str(session).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        imported_question,
        (
            "IMPORTED".into(),
            "q-import-1".into(),
            Some("Should the optional update be reviewed?".into())
        )
    );
    let imported_decisions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT q.source,q.source_item_id,r.state FROM product_questions q JOIN product_question_revisions r ON r.id=q.opening_revision WHERE q.source_reference=$1 AND q.source_item_id LIKE 'decision:%'",
    )
    .bind(Uuid::parse_str(session).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        imported_decisions,
        vec![(
            "IMPORTED".into(),
            format!("decision:{}", source_question.question_id),
            "PROPOSED".into()
        )],
    );
    let source_state: String = sqlx::query_scalar(
        "SELECT r.state FROM product_questions q JOIN product_question_revisions r ON r.id=q.opening_revision WHERE q.id=$1",
    )
    .bind(source_question.question_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_state, "PROPOSED");

    // The same proposal remains editable through the manual save path after
    // external-model imports have advanced its branch twice.
    let manual_markdown = proposed.replace("Updated text.", "Manually refined text.");
    let manual_body = serde_json::json!({
        "expected_head_sha": "d".repeat(40),
        "expected_proposal_version": 4,
        "message": "Manually refine imported chapter",
        "documents": [{
            "document_id": "DOC-A",
            "expected_document_sha256": sha256(proposed.as_bytes()),
            "markdown": manual_markdown,
        }]
    });
    let manual_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/commits"))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .header("Content-Type", "application/json")
                .body(Body::from(manual_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(manual_response.status(), StatusCode::ACCEPTED);
    let manual_job: serde_json::Value = serde_json::from_slice(
        &manual_response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let manual_job_id = Uuid::parse_str(manual_job["job_id"].as_str().unwrap()).unwrap();
    let manual_work = save_worker.run_once().await.unwrap();
    let worker_state: (String, Option<String>, String) = sqlx::query_as(
        "SELECT j.state,o.error_code,o.state FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE j.id=$1",
    )
    .bind(manual_job_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        matches!(
            manual_work,
            specspace_infrastructure::save_worker::SaveWork::Completed(id) if id == manual_job_id
        ),
        "save worker outcome {worker_state:?}"
    );
    let manual_final: (String, i64, String) =
        sqlx::query_as("SELECT p.head_sha,p.version,p.branch FROM proposals p WHERE p.id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(manual_final, ("e".repeat(40), 5, branch.into()));
    let manually_saved = provider
        .read_text(
            &CommitSha::parse("e".repeat(40)).unwrap(),
            &RepositoryPath::parse("docs/a.md").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        manually_saved,
        proposed.replace("Updated text.", "Manually refined text.")
    );
    let imported_document_b = provider
        .read_text(
            &CommitSha::parse("e".repeat(40)).unwrap(),
            &RepositoryPath::parse("docs/b.md").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(imported_document_b, proposed_b);
    let final_main: String =
        sqlx::query_scalar("SELECT current_main_sha FROM repositories WHERE id=$1")
            .bind(repository)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(final_main, target);

    let product_reviewer = Uuid::new_v4();
    let development_reviewer = Uuid::new_v4();
    for (reviewer, domain, display_name) in [
        (product_reviewer, "PRODUCT", "Product reviewer"),
        (development_reviewer, "DEVELOPMENT", "Development reviewer"),
    ] {
        sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'import-review-fixture',$1::text,$2)")
            .bind(reviewer)
            .bind(display_name)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO memberships(organization_id,user_id,role,review_domains) VALUES($1,$2,'REVIEWER',ARRAY[$3::text])")
            .bind(organization)
            .bind(reviewer)
            .bind(domain)
            .execute(&pool)
            .await
            .unwrap();
    }
    PgReviewConfiguration::new(pool.clone())
        .update(
            actor,
            proposal,
            ReviewConfigurationRequest {
                request_id: Uuid::new_v4(),
                expected_head_sha: "e".repeat(40),
                expected_proposal_version: 5,
                expected_configuration_version: 1,
                settings: ReviewSettings {
                    ui_impact: UiImpact::No,
                    ui_impact_reason: Some("No UI impact in this proposal".into()),
                    assignments: vec![
                        ReviewerSelection {
                            reviewer_id: product_reviewer,
                            domain: ReviewArea::Product,
                            required: true,
                        },
                        ReviewerSelection {
                            reviewer_id: development_reviewer,
                            domain: ReviewArea::Development,
                            required: true,
                        },
                    ],
                },
            },
        )
        .await
        .unwrap();
    let review_context: (String, i64, i64, i64) = sqlx::query_as(
        "SELECT p.head_sha,p.version,p.review_configuration_version,o.policy_version FROM proposals p JOIN organizations o ON o.id=p.organization_id WHERE p.id=$1",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(review_context, ("e".repeat(40), 6, 2, 2));
    let review_submission = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/submit"))
                .header(
                    "Cookie",
                    format!("specspace-session={}", credentials.session_cookie_value()),
                )
                .header("X-Expected-Actor", actor.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", credentials.csrf_cookie_value())
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "expected_head_sha": review_context.0,
                        "expected_target_sha": target,
                        "expected_proposal_version": review_context.1,
                        "expected_configuration_version": review_context.2,
                        "expected_policy_version": review_context.3
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let review_status = review_submission.status();
    let review_ticket: serde_json::Value = serde_json::from_slice(
        &review_submission
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(review_status, StatusCode::ACCEPTED, "{review_ticket}");
    let review_job = Uuid::parse_str(review_ticket["job_id"].as_str().unwrap()).unwrap();
    assert_eq!(review_ticket["proposal_id"], proposal.to_string());
    let review_job_state: (String, String) =
        sqlx::query_as("SELECT kind,state FROM jobs WHERE id=$1")
            .bind(review_job)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(review_job_state, ("SUBMIT_REVIEW".into(), "QUEUED".into()));
}

fn git_blob_sha(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut digest = Sha1::new();
    digest.update(format!("blob {}\0", bytes.len()).as_bytes());
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}
