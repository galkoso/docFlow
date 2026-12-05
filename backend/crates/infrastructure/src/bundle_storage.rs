//! Private S3-compatible storage for short-lived AI export archives.
use object_store::{
    ObjectStore, PutPayload, aws::AmazonS3Builder, path::Path as ObjectPath, signer::Signer,
};
use std::{sync::Arc, time::Duration};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
pub enum BundleStorageError {
    Configuration,
    Unavailable,
    InvalidKey,
}

#[async_trait::async_trait]
pub trait BundleObjectStore: Send + Sync {
    fn key(
        &self,
        organization: uuid::Uuid,
        bundle: uuid::Uuid,
    ) -> Result<String, BundleStorageError>;
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), BundleStorageError>;
    async fn get(&self, key: &str, max_bytes: usize) -> Result<Vec<u8>, BundleStorageError>;
    async fn signed_get(&self, key: &str) -> Result<url::Url, BundleStorageError>;
    async fn delete(&self, key: &str) -> Result<(), BundleStorageError>;
}

#[derive(Clone)]
pub struct BundleStorage {
    store: Arc<dyn ObjectStore>,
    signer: Arc<dyn Signer>,
    prefix: String,
}

#[async_trait::async_trait]
impl BundleObjectStore for BundleStorage {
    fn key(
        &self,
        organization: uuid::Uuid,
        bundle: uuid::Uuid,
    ) -> Result<String, BundleStorageError> {
        BundleStorage::key(self, organization, bundle)
    }
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), BundleStorageError> {
        let path = ObjectPath::parse(key).map_err(|_| BundleStorageError::InvalidKey)?;
        self.store
            .put(&path, PutPayload::from(bytes))
            .await
            .map_err(|_| BundleStorageError::Unavailable)?;
        Ok(())
    }
    async fn get(&self, key: &str, max_bytes: usize) -> Result<Vec<u8>, BundleStorageError> {
        let path = ObjectPath::parse(key).map_err(|_| BundleStorageError::InvalidKey)?;
        let result = self
            .store
            .get(&path)
            .await
            .map_err(|_| BundleStorageError::Unavailable)?;
        if result.meta.size > max_bytes {
            return Err(BundleStorageError::Unavailable);
        }
        let bytes = result
            .bytes()
            .await
            .map_err(|_| BundleStorageError::Unavailable)?;
        if bytes.len() > max_bytes {
            return Err(BundleStorageError::Unavailable);
        }
        Ok(bytes.to_vec())
    }
    async fn signed_get(&self, key: &str) -> Result<url::Url, BundleStorageError> {
        BundleStorage::signed_get(self, key).await
    }
    async fn delete(&self, key: &str) -> Result<(), BundleStorageError> {
        BundleStorage::delete(self, key).await
    }
}

impl BundleStorage {
    pub fn from_environment() -> Result<Self, BundleStorageError> {
        let bucket = std::env::var("OBJECT_STORAGE_BUCKET")
            .map_err(|_| BundleStorageError::Configuration)?;
        let endpoint = std::env::var("OBJECT_STORAGE_ENDPOINT")
            .map_err(|_| BundleStorageError::Configuration)?;
        let region = std::env::var("OBJECT_STORAGE_REGION").unwrap_or_else(|_| "us-east-1".into());
        let key_ref = std::env::var("OBJECT_STORAGE_ACCESS_KEY_SECRET_REF")
            .map_err(|_| BundleStorageError::Configuration)?;
        let secret_ref = std::env::var("OBJECT_STORAGE_SECRET_KEY_SECRET_REF")
            .map_err(|_| BundleStorageError::Configuration)?;
        let access =
            crate::secrets::resolve(&key_ref).map_err(|_| BundleStorageError::Configuration)?;
        let secret =
            crate::secrets::resolve(&secret_ref).map_err(|_| BundleStorageError::Configuration)?;
        let endpoint_url = Url::parse(&endpoint).map_err(|_| BundleStorageError::Configuration)?;
        let allow_http = endpoint_url.scheme() == "http";
        if endpoint_url.scheme() != "https" && !allow_http {
            return Err(BundleStorageError::Configuration);
        }
        let store = AmazonS3Builder::new()
            .with_bucket_name(bucket)
            .with_endpoint(endpoint)
            .with_region(region)
            .with_access_key_id(
                std::str::from_utf8(access.as_bytes())
                    .map_err(|_| BundleStorageError::Configuration)?,
            )
            .with_secret_access_key(
                std::str::from_utf8(secret.as_bytes())
                    .map_err(|_| BundleStorageError::Configuration)?,
            )
            .with_allow_http(allow_http)
            .build()
            .map_err(|_| BundleStorageError::Configuration)?;
        let prefix =
            std::env::var("OBJECT_STORAGE_PREFIX").unwrap_or_else(|_| "specspace/exports".into());
        if prefix.is_empty()
            || prefix.starts_with('/')
            || prefix
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(BundleStorageError::Configuration);
        }
        Ok(Self {
            signer: Arc::new(store.clone()),
            store: Arc::new(store),
            prefix,
        })
    }

    pub fn key(
        &self,
        organization: uuid::Uuid,
        bundle: uuid::Uuid,
    ) -> Result<String, BundleStorageError> {
        let key = format!("{}/{}/{}.zip", self.prefix, organization, bundle);
        ObjectPath::parse(&key).map_err(|_| BundleStorageError::InvalidKey)?;
        Ok(key)
    }

    pub async fn signed_get(&self, key: &str) -> Result<Url, BundleStorageError> {
        let path = ObjectPath::parse(key).map_err(|_| BundleStorageError::InvalidKey)?;
        self.signer
            .signed_url(reqwest::Method::GET, &path, Duration::from_secs(15 * 60))
            .await
            .map_err(|_| BundleStorageError::Unavailable)
    }
    pub async fn delete(&self, key: &str) -> Result<(), BundleStorageError> {
        let path = ObjectPath::parse(key).map_err(|_| BundleStorageError::InvalidKey)?;
        self.store
            .delete(&path)
            .await
            .map_err(|_| BundleStorageError::Unavailable)?;
        Ok(())
    }
}
