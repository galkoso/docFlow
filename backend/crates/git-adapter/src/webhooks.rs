//! Authenticate original bytes before deserializing a minimal event envelope.
//! Event data is a ref-observation hint, never authoritative ref state.
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;
pub const MAX_WEBHOOK_BYTES: usize = 25 * 1024 * 1024;
pub struct GitHubWebhookVerifier {
    mac: Hmac<Sha256>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum WebhookError {
    InvalidSecret,
    Signature,
    InvalidEnvelope,
    TooLarge,
}
pub struct VerifiedWebhook {
    delivery: Uuid,
    hash: String,
    event: String,
    scope: Option<(i64, i64)>,
}
impl VerifiedWebhook {
    pub fn delivery(&self) -> Uuid {
        self.delivery
    }
    pub fn payload_hash(&self) -> &str {
        &self.hash
    }
    pub fn event(&self) -> &str {
        &self.event
    }
    pub fn repository_scope(&self) -> Option<(i64, i64)> {
        self.scope
    }
}
#[derive(Deserialize)]
struct Id {
    id: u64,
}
#[derive(Deserialize)]
struct Envelope {
    repository: Option<Id>,
    installation: Option<Id>,
    zen: Option<String>,
    hook_id: Option<u64>,
}
impl GitHubWebhookVerifier {
    pub fn new(secret: &[u8]) -> Result<Self, WebhookError> {
        if secret.is_empty() || secret.len() > 65536 {
            return Err(WebhookError::InvalidSecret);
        }
        Ok(Self {
            mac: Hmac::<Sha256>::new_from_slice(secret).map_err(|_| WebhookError::InvalidSecret)?,
        })
    }
    fn authenticate(&self, signature: &str, body: &[u8]) -> Result<(), WebhookError> {
        let text = signature
            .strip_prefix("sha256=")
            .filter(|v| v.len() == 64)
            .ok_or(WebhookError::Signature)?;
        let mut bytes = [0u8; 32];
        for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let hex = |v: u8| match v {
                b'0'..=b'9' => Ok(v - b'0'),
                b'a'..=b'f' => Ok(v - b'a' + 10),
                b'A'..=b'F' => Ok(v - b'A' + 10),
                _ => Err(WebhookError::Signature),
            };
            bytes[i] = hex(pair[0])? * 16 + hex(pair[1])?;
        }
        let mut mac = self.mac.clone();
        mac.update(body);
        mac.verify_slice(&bytes)
            .map_err(|_| WebhookError::Signature)
    }
    pub fn verify(
        &self,
        delivery: &str,
        event: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<VerifiedWebhook, WebhookError> {
        if body.len() > MAX_WEBHOOK_BYTES {
            return Err(WebhookError::TooLarge);
        }
        self.authenticate(signature, body)?;
        let id = Uuid::parse_str(delivery).map_err(|_| WebhookError::InvalidEnvelope)?;
        if id.is_nil()
            || id.to_string() != delivery.to_ascii_lowercase()
            || event.is_empty()
            || event.len() > 64
            || !event.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        {
            return Err(WebhookError::InvalidEnvelope);
        }
        let hash = format!("{:x}", Sha256::digest(body));
        let ignored = || VerifiedWebhook {
            delivery: id,
            hash: hash.clone(),
            event: event.into(),
            scope: None,
        };
        if !matches!(
            event,
            "ping" | "push" | "create" | "delete" | "pull_request" | "repository"
        ) {
            return Ok(ignored());
        }
        let envelope: Envelope =
            serde_json::from_slice(body).map_err(|_| WebhookError::InvalidEnvelope)?;
        if event == "ping" {
            if envelope.zen.is_none() || envelope.hook_id.is_none() {
                return Err(WebhookError::InvalidEnvelope);
            }
            return Ok(ignored());
        }
        let number = |v: Option<Id>| {
            v.and_then(|v| i64::try_from(v.id).ok())
                .filter(|v| *v > 0)
                .ok_or(WebhookError::InvalidEnvelope)
        };
        Ok(VerifiedWebhook {
            delivery: id,
            hash,
            event: event.into(),
            scope: Some((number(envelope.repository)?, number(envelope.installation)?)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn signature(secret: &[u8], body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        format!("sha256={:x}", mac.finalize().into_bytes())
    }
    #[test]
    fn github_published_vector_verifies_original_bytes_and_rejects_tampering() {
        let verifier = GitHubWebhookVerifier::new(b"It's a Secret to Everybody").unwrap();
        let signature = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert_eq!(verifier.authenticate(signature, b"Hello, World!"), Ok(()));
        assert_eq!(
            verifier.authenticate(signature, b"Hello, World!\n"),
            Err(WebhookError::Signature)
        );
        for invalid in [
            "",
            "sha1=757107ea",
            "sha256=zz",
            "sha256=0000000000000000000000000000000000000000000000000000000000000000",
        ] {
            assert_eq!(
                verifier.authenticate(invalid, b"Hello, World!"),
                Err(WebhookError::Signature)
            );
        }
    }
    #[test]
    fn authentication_precedes_json_and_signed_unicode_hints_do_not_supply_ref_authority() {
        let verifier = GitHubWebhookVerifier::new(b"synthetic webhook secret").unwrap();
        assert!(matches!(
            verifier.verify(
                &Uuid::new_v4().to_string(),
                "push",
                "sha256=bad",
                b"invalid json"
            ),
            Err(WebhookError::Signature)
        ));
        let body=br#"{"repository":{"id":42},"installation":{"id":7},"after":"untrusted","sender":{"login":"ignored"},"description":"\u05e9\u05dc\u05d5\u05dd"}"#;
        let delivery = Uuid::new_v4().to_string();
        let result = verifier
            .verify(
                &delivery,
                "push",
                &signature(b"synthetic webhook secret", body),
                body,
            )
            .unwrap();
        assert_eq!(result.repository_scope(), Some((42, 7)));
        assert_eq!(result.delivery().to_string(), delivery);
        assert!(matches!(
            verifier.verify(
                &delivery,
                "push",
                &signature(b"synthetic webhook secret", body),
                b"{}"
            ),
            Err(WebhookError::Signature)
        ));
    }
    #[test]
    fn invalid_scopes_duplicate_fields_and_invalid_delivery_identity_are_rejected() {
        let key = b"synthetic webhook secret";
        let verifier = GitHubWebhookVerifier::new(key).unwrap();
        for body in [
            r#"{"repository":{"id":0},"installation":{"id":7}}"#,
            r#"{"repository":{"id":42}}"#,
            r#"{"repository":{"id":42},"repository":{"id":43},"installation":{"id":7}}"#,
            r#"{"repository":{"id":9223372036854775808},"installation":{"id":7}}"#,
        ] {
            assert!(matches!(
                verifier.verify(
                    &Uuid::new_v4().to_string(),
                    "push",
                    &signature(key, body.as_bytes()),
                    body.as_bytes()
                ),
                Err(WebhookError::InvalidEnvelope)
            ));
        }
        let body = br#"{"repository":{"id":42},"installation":{"id":7}}"#;
        for id in [Uuid::nil().to_string(), Uuid::new_v4().simple().to_string()] {
            assert!(matches!(
                verifier.verify(&id, "push", &signature(key, body), body),
                Err(WebhookError::InvalidEnvelope)
            ));
        }
        assert!(matches!(
            verifier.verify(
                &Uuid::new_v4().to_string(),
                "ping",
                &signature(key, body),
                body
            ),
            Err(WebhookError::InvalidEnvelope)
        ));
    }
    #[test]
    fn signed_ping_and_unsubscribed_events_are_inert_and_body_size_is_bounded() {
        let key = b"synthetic webhook secret";
        let verifier = GitHubWebhookVerifier::new(key).unwrap();
        for (event, body) in [
            ("ping", br#"{"zen":"synthetic","hook_id":1}"#.as_slice()),
            ("issues", b"{}".as_slice()),
        ] {
            assert!(
                verifier
                    .verify(
                        &Uuid::new_v4().to_string(),
                        event,
                        &signature(key, body),
                        body
                    )
                    .unwrap()
                    .repository_scope()
                    .is_none()
            );
        }
        assert!(matches!(
            verifier.verify(
                &Uuid::new_v4().to_string(),
                "push",
                "",
                &vec![b' '; MAX_WEBHOOK_BYTES + 1]
            ),
            Err(WebhookError::TooLarge)
        ));
        assert!(matches!(
            GitHubWebhookVerifier::new(b""),
            Err(WebhookError::InvalidSecret)
        ));
    }
}
