//! Build an export only from validated raw files at immutable Git commits.
use crate::{
    ai_bundles::BundleExportLease,
    bundle_storage::{BundleObjectStore, BundleStorageError},
};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use specspace_application::ai_bundle::{
    BUNDLE_SCHEMA_VERSION, BundleContextFile, BundleFile, BundleManifest, BundleScope,
    INSTRUCTIONS_VERSION, review_instructions,
};
use specspace_document_engine::{
    catalog::{self, Catalog},
    markdown,
};
use specspace_domain::{BranchName, RepositoryPath};
use specspace_git_adapter::{
    CommitMetadata, CommitSha, FileEntry, FileMode, GitError, GitProvider,
};
use std::{
    collections::HashSet,
    io::{Cursor, Write},
    sync::Arc,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[async_trait]
pub trait BundleGitSource: Send + Sync {
    async fn branch_head(&self, branch: &BranchName) -> Result<CommitSha, GitError>;
    async fn commit_metadata(&self, commit: &CommitSha) -> Result<CommitMetadata, GitError>;
    async fn read_text(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
    ) -> Result<String, GitError>;
    async fn read_bytes(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, GitError>;
    async fn list_files(&self, commit: &CommitSha) -> Result<Vec<FileEntry>, GitError>;
}
pub struct GitProviderBundleSource(pub Arc<dyn GitProvider>);
#[async_trait]
impl BundleGitSource for GitProviderBundleSource {
    async fn branch_head(&self, branch: &BranchName) -> Result<CommitSha, GitError> {
        self.0.branch_head(branch).await
    }
    async fn commit_metadata(&self, commit: &CommitSha) -> Result<CommitMetadata, GitError> {
        self.0.commit_metadata(commit).await
    }
    async fn read_text(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
    ) -> Result<String, GitError> {
        self.0.read_text(commit, path).await
    }
    async fn read_bytes(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, GitError> {
        self.0.read_bytes(commit, path, max_bytes).await
    }
    async fn list_files(&self, commit: &CommitSha) -> Result<Vec<FileEntry>, GitError> {
        self.0.list_files(commit).await
    }
}

const MAX_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug)]
pub enum BundleAssemblyError {
    Provider(GitError),
    InvalidSnapshot,
    TooLarge,
    Storage(BundleStorageError),
    Archive,
    Lease,
}

pub struct AssembledBundle {
    pub manifest: serde_json::Value,
    pub manifest_hash: String,
    pub storage_key: String,
    pub archive_bytes: i64,
    pub file_count: i32,
    pub character_count: i64,
}

pub struct BundleEstimate {
    pub document_count: usize,
    pub referenced_asset_count: usize,
    pub source_bytes: usize,
    pub character_count: usize,
    pub approximate_context_tokens: usize,
    pub estimated_archive_bytes: usize,
    pub suggested_document_groups: Vec<Vec<String>>,
}

/// Preview source and archive sizes without creating a reservation or writing
/// an object. Compression is variable, so the archive figure is an uncompressed
/// estimate with ZIP overhead rather than a promise about token capacity.
pub async fn estimate(
    provider: Arc<dyn BundleGitSource>,
    lease: &BundleExportLease,
) -> Result<BundleEstimate, BundleAssemblyError> {
    if provider
        .branch_head(
            &BranchName::parse(lease.branch.clone())
                .map_err(|_| BundleAssemblyError::InvalidSnapshot)?,
        )
        .await
        .map_err(BundleAssemblyError::Provider)?
        != CommitSha::parse(lease.head_sha.clone()).map_err(BundleAssemblyError::Provider)?
    {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    let base = CommitSha::parse(lease.base_sha.clone()).map_err(BundleAssemblyError::Provider)?;
    let head = CommitSha::parse(lease.head_sha.clone()).map_err(BundleAssemblyError::Provider)?;
    let (base_catalog, base_files) = load_snapshot(provider.as_ref(), &base).await?;
    let (proposal_catalog, proposal_files) = load_snapshot(provider.as_ref(), &head).await?;
    let base_by_id: std::collections::HashMap<_, _> = base_files
        .iter()
        .map(|(id, path, source)| (id.to_lowercase(), (id, path, source)))
        .collect();
    let proposal_by_id: std::collections::HashMap<_, _> = proposal_files
        .iter()
        .map(|(id, path, source)| (id.to_lowercase(), (id, path, source)))
        .collect();
    let mut ids: Vec<_> = base_by_id
        .keys()
        .chain(proposal_by_id.keys())
        .cloned()
        .collect();
    ids.sort();
    ids.dedup();
    let related: HashSet<_> = lease
        .related_document_ids
        .iter()
        .map(|id| id.to_lowercase())
        .collect();
    let selected: Vec<_> = ids
        .iter()
        .filter(|id| lease.scope == BundleScope::Full || related.contains(*id))
        .map(|id| {
            let display_id = base_by_id
                .get(id)
                .map(|(id, _, _)| *id)
                .or_else(|| proposal_by_id.get(id).map(|(id, _, _)| *id))
                .ok_or(BundleAssemblyError::InvalidSnapshot)?;
            Ok((
                display_id.clone(),
                base_by_id.get(id),
                proposal_by_id.get(id),
            ))
        })
        .collect::<Result<_, BundleAssemblyError>>()?;
    if selected.is_empty()
        || (lease.scope == BundleScope::Related && selected.len() != related.len())
    {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    let mut source_bytes = 0usize;
    let mut characters = 0usize;
    let mut per_document = Vec::new();
    let mut image_refs: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let mut link_refs: HashSet<(String, String, String, String, String)> = HashSet::new();
    for (id, baseline, proposed) in &selected {
        let mut document_bytes = 0usize;
        for (side, document) in [("baseline", baseline), ("proposal", proposed)] {
            let Some((_, path, source)) = document else {
                continue;
            };
            characters = characters.saturating_add(source.chars().count());
            for (asset, alt) in specspace_document_engine::media::image_references(source) {
                image_refs.entry(asset).or_default().insert(alt);
            }
            for (destination, label) in specspace_document_engine::markdown::link_references(source)
            {
                link_refs.insert((id.clone(), (*path).clone(), side.into(), destination, label));
            }
        }
        if let Some((_, _, baseline_source)) = baseline {
            document_bytes = document_bytes.saturating_add(baseline_source.len());
        }
        if let Some((_, _, proposed_source)) = proposed
            && baseline.is_none_or(|(_, _, baseline_source)| baseline_source != proposed_source)
        {
            document_bytes = document_bytes.saturating_add(proposed_source.len());
        }
        source_bytes = source_bytes.saturating_add(document_bytes);
        per_document.push((id.clone(), document_bytes));
    }
    let assets = collect_assets(provider.as_ref(), &base, &head, image_refs).await?;
    let mut links: Vec<_> = link_refs.into_iter().collect();
    links.sort();
    let links_json = serde_json::json!({
        "schema_version":"1.0",
        "links":links.iter().map(|(document_id,path,snapshot,destination,label)| serde_json::json!({
            "document_id":document_id,"repository_path":path,"snapshot":snapshot,
            "destination":destination,"label":label,"fetched":false
        })).collect::<Vec<_>>()
    });
    let mut context_files = proposal_context_files(lease, &links_json)?;
    let asset_manifest = serde_json::to_vec(&serde_json::json!({
        "schema_version":"1.0","images":assets.iter().map(|asset| serde_json::json!({
            "repository_path":asset.repository_path,"repository_sha256":asset.repository_sha256,
            "archive_path":asset.archive_path,"archive_sha256":sha256(&asset.display_png),"alt_texts":asset.alt_texts
        })).collect::<Vec<_>>()
    })).map_err(|_| BundleAssemblyError::Archive)?;
    context_files.push(("reference/assets/manifest.json".into(), asset_manifest));
    for asset in &assets {
        context_files.push((asset.archive_path.clone(), asset.display_png.clone()));
    }
    let mut context_bytes = 0usize;
    let mut combined_chars = 100usize;
    for (path, content) in &context_files {
        context_bytes = context_bytes.saturating_add(content.len());
        if !path.ends_with(".png") {
            combined_chars = combined_chars.saturating_add(
                std::str::from_utf8(content)
                    .map_err(|_| BundleAssemblyError::InvalidSnapshot)?
                    .chars()
                    .count(),
            );
        }
    }
    for (_, baseline, proposed) in &selected {
        let source = proposed
            .map(|(_, _, source)| *source)
            .or_else(|| baseline.map(|(_, _, source)| *source))
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        combined_chars = combined_chars.saturating_add(source.chars().count());
    }
    let catalog_bytes = serde_json::to_vec(&base_catalog)
        .map_err(|_| BundleAssemblyError::Archive)?
        .len()
        + serde_json::to_vec(&proposal_catalog)
            .map_err(|_| BundleAssemblyError::Archive)?
            .len();
    let instructions = review_instructions(lease.scope);
    let character_count = characters
        .saturating_add(combined_chars)
        .saturating_add(instructions.chars().count());
    let entries = selected
        .len()
        .saturating_mul(2)
        .saturating_add(context_files.len())
        .saturating_add(6);
    let manifest_estimate = 2048usize
        .saturating_add(selected.len().saturating_mul(512))
        .saturating_add(context_files.len().saturating_mul(256));
    let estimated_archive_bytes = source_bytes
        .saturating_add(context_bytes)
        .saturating_add(catalog_bytes)
        .saturating_add(character_count)
        .saturating_add(manifest_estimate)
        .saturating_add(entries.saturating_mul(128));
    let mut groups = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0usize;
    for (id, bytes) in per_document {
        if !current.is_empty() && current_bytes.saturating_add(bytes) > 8 * 1024 * 1024 {
            groups.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current.push(id);
        current_bytes = current_bytes.saturating_add(bytes);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    Ok(BundleEstimate {
        document_count: selected.len(),
        referenced_asset_count: assets.len(),
        source_bytes,
        character_count,
        approximate_context_tokens: character_count.saturating_add(3) / 4,
        estimated_archive_bytes,
        suggested_document_groups: groups,
    })
}

pub async fn assemble(
    provider: Arc<dyn BundleGitSource>,
    storage: &dyn BundleObjectStore,
    lease: &BundleExportLease,
) -> Result<AssembledBundle, BundleAssemblyError> {
    let base = CommitSha::parse(lease.base_sha.clone()).map_err(BundleAssemblyError::Provider)?;
    let head = CommitSha::parse(lease.head_sha.clone()).map_err(BundleAssemblyError::Provider)?;
    if lease.renewal_of.is_none()
        && provider
            .branch_head(
                &BranchName::parse(lease.branch.clone())
                    .map_err(|_| BundleAssemblyError::InvalidSnapshot)?,
            )
            .await
            .map_err(BundleAssemblyError::Provider)?
            != head
    {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    if provider
        .commit_metadata(&base)
        .await
        .map_err(BundleAssemblyError::Provider)?
        .sha
        != base
        || provider
            .commit_metadata(&head)
            .await
            .map_err(BundleAssemblyError::Provider)?
            .sha
            != head
    {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    let (base_catalog, base_files) = load_snapshot(provider.as_ref(), &base).await?;
    let (proposal_catalog, proposal_files) = load_snapshot(provider.as_ref(), &head).await?;
    let base_by_id: std::collections::HashMap<_, _> = base_files
        .iter()
        .map(|(id, path, source)| (id.to_lowercase(), (path.as_str(), source.as_str())))
        .collect();
    let proposal_by_id: std::collections::HashMap<_, _> = proposal_files
        .iter()
        .map(|(id, path, source)| (id.to_lowercase(), (path.as_str(), source.as_str())))
        .collect();
    let mut ids: Vec<_> = base_by_id
        .keys()
        .chain(proposal_by_id.keys())
        .cloned()
        .collect();
    ids.sort();
    ids.dedup();
    let related: HashSet<_> = lease
        .related_document_ids
        .iter()
        .map(|id| id.to_lowercase())
        .collect();
    let mut all = Vec::with_capacity(ids.len());
    for id in &ids {
        let baseline = base_by_id
            .get(id)
            .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()));
        let proposed = proposal_by_id
            .get(id)
            .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()));
        let display_id = base_files
            .iter()
            .chain(proposal_files.iter())
            .find(|(doc_id, _, _)| doc_id.eq_ignore_ascii_case(id))
            .map(|(doc_id, _, _)| doc_id.clone())
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        all.push((display_id, baseline, proposed));
    }
    let selected: Vec<_> = match lease.scope {
        BundleScope::Full => all.iter().collect(),
        BundleScope::Related => all
            .iter()
            .filter(|(id, _, _)| related.contains(&id.to_lowercase()))
            .collect(),
    };
    if selected.is_empty()
        || (lease.scope == BundleScope::Related && selected.len() != related.len())
    {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    let mut files = Vec::with_capacity(selected.len());
    let mut archive = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut archive);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o600);
    let mut characters = 0usize;
    let mut image_refs: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let mut link_refs: HashSet<(String, String, String, String, String)> = HashSet::new();
    for (id, baseline, proposed) in &selected {
        for (side, document) in [("baseline", baseline), ("proposal", proposed)] {
            let Some((repository_path, source)) = document else {
                continue;
            };
            for (path, alt) in specspace_document_engine::media::image_references(source) {
                image_refs.entry(path).or_default().insert(alt);
            }
            for (destination, label) in specspace_document_engine::markdown::link_references(source)
            {
                link_refs.insert((
                    id.clone(),
                    repository_path.clone(),
                    side.to_owned(),
                    destination,
                    label,
                ));
            }
        }
        let base_path = baseline.as_ref().map(|(path, _)| path.as_str());
        let proposal_path = proposed.as_ref().map(|(path, _)| path.as_str());
        let logical_path = proposal_path
            .or(base_path)
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        let archive_base_path = if let Some(path) = base_path {
            let output = format!("baseline/{path}");
            write_entry(
                &mut zip,
                &options,
                &output,
                baseline.as_ref().unwrap().1.as_bytes(),
            )?;
            output
        } else {
            String::new()
        };
        let unchanged = baseline
            .as_ref()
            .zip(proposed.as_ref())
            .is_some_and(|((_, a), (_, b))| a == b);
        let archive_proposal_path = if unchanged {
            archive_base_path.clone()
        } else if let Some((path, source)) = proposed {
            let output = format!(
                "proposal/proposed-docs/{}",
                path.strip_prefix("docs/").unwrap_or(path)
            );
            write_entry(&mut zip, &options, &output, source.as_bytes())?;
            output
        } else {
            archive_base_path.clone()
        };
        if let Some((_, source)) = baseline {
            characters = characters.saturating_add(source.chars().count());
        }
        if let Some((_, source)) = proposed {
            characters = characters.saturating_add(source.chars().count());
        }
        let baseline_hash = baseline
            .as_ref()
            .map(|(_, source)| sha256(source.as_bytes()))
            .unwrap_or_else(|| sha256(b""));
        let proposal_hash = proposed
            .as_ref()
            .map(|(_, source)| sha256(source.as_bytes()))
            .unwrap_or_else(|| sha256(b""));
        files.push(BundleFile {
            document_id: id.clone(),
            repository_path: logical_path.to_owned(),
            baseline_path: if archive_base_path.is_empty() {
                archive_proposal_path.clone()
            } else {
                archive_base_path
            },
            proposal_path: archive_proposal_path,
            baseline_sha256: baseline_hash,
            proposal_sha256: proposal_hash,
        });
    }
    let assets = collect_assets(provider.as_ref(), &base, &head, image_refs).await?;
    let mut links: Vec<_> = link_refs.into_iter().collect();
    links.sort();
    let links_json = serde_json::json!({
        "schema_version":"1.0",
        "links":links.iter().map(|(document_id,path,snapshot,destination,label)| serde_json::json!({
            "document_id":document_id,"repository_path":path,"snapshot":snapshot,
            "destination":destination,"label":label,"fetched":false
        })).collect::<Vec<_>>()
    });
    let mut context_files = proposal_context_files(lease, &links_json)?;
    let asset_manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "schema_version":"1.0",
        "images":assets.iter().map(|asset| serde_json::json!({
            "repository_path":asset.repository_path,
            "repository_sha256":asset.repository_sha256,
            "archive_path":asset.archive_path,
            "archive_sha256":sha256(&asset.display_png),
            "alt_texts":asset.alt_texts
        })).collect::<Vec<_>>()
    }))
    .map_err(|_| BundleAssemblyError::Archive)?;
    context_files.push(("reference/assets/manifest.json".into(), asset_manifest));
    for asset in assets {
        context_files.push((asset.archive_path, asset.display_png));
    }
    let context_manifest: Vec<BundleContextFile> = context_files
        .iter()
        .map(|(path, content)| BundleContextFile {
            path: path.clone(),
            sha256: sha256(content),
        })
        .collect();
    for (path, content) in &context_files {
        if !path.ends_with(".png") {
            characters = characters.saturating_add(
                std::str::from_utf8(content)
                    .map_err(|_| BundleAssemblyError::InvalidSnapshot)?
                    .chars()
                    .count(),
            );
        }
        write_entry(&mut zip, &options, path, content)?;
    }
    let baseline_catalog =
        serde_json::to_vec(&base_catalog).map_err(|_| BundleAssemblyError::Archive)?;
    write_entry(
        &mut zip,
        &options,
        "baseline/catalog.json",
        &baseline_catalog,
    )?;
    let proposal_catalog_bytes =
        serde_json::to_vec(&proposal_catalog).map_err(|_| BundleAssemblyError::Archive)?;
    write_entry(
        &mut zip,
        &options,
        "proposal/catalog.json",
        &proposal_catalog_bytes,
    )?;
    let scope_name = match lease.scope {
        BundleScope::Full => "full",
        BundleScope::Related => "related",
    };
    let excluded = if lease.scope == BundleScope::Full {
        Vec::new()
    } else {
        all.iter()
            .filter(|(id, _, _)| !related.contains(&id.to_lowercase()))
            .map(|(id, _, _)| id.clone())
            .collect()
    };
    let manifest = BundleManifest {
        schema_version: BUNDLE_SCHEMA_VERSION.into(),
        bundle_id: lease.bundle_id,
        organization_id: lease.organization_id,
        repository_id: lease.repository_id,
        proposal_id: lease.proposal_id,
        branch: lease.branch.clone(),
        base_commit_sha: lease.base_sha.clone(),
        export_head_sha: lease.head_sha.clone(),
        policy_version: lease.policy_version,
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        scope: lease.scope,
        excluded_items: excluded,
        files,
        context_files: context_manifest,
    };
    manifest
        .validate()
        .map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|_| BundleAssemblyError::Archive)?;
    let instructions = review_instructions(lease.scope);
    let mut combined = String::from(
        "# Combined context\n\nSource files and their repository paths follow. This is a reading aid, not import authority.\n\n",
    );
    for (id, baseline, proposed) in &selected {
        let (path, source) = proposed
            .as_ref()
            .or(baseline.as_ref())
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        combined.push_str(&format!(
            "## {id} — {path}\n\n```markdown\n{source}\n```\n\n"
        ));
    }
    for (path, content) in &context_files {
        if path.ends_with(".png") {
            continue;
        }
        let source =
            std::str::from_utf8(content).map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
        combined.push_str(&format!("## {path}\n\n```text\n{source}\n```\n\n"));
    }
    characters = characters
        .saturating_add(combined.chars().count())
        .saturating_add(instructions.chars().count());
    write_entry(&mut zip, &options, "manifest.json", &manifest_bytes)?;
    write_entry(
        &mut zip,
        &options,
        "instructions.md",
        instructions.as_bytes(),
    )?;
    write_entry(
        &mut zip,
        &options,
        "combined-context.md",
        combined.as_bytes(),
    )?;
    let mut readme = format!(
        "# SpecSpace export {}\n\nBranch: `{}`\nBase commit: `{}`\nExport head: `{}`\nScope: `{scope_name}`\nDocuments: {}\n\n",
        lease.bundle_id,
        lease.branch,
        lease.base_sha,
        lease.head_sha,
        selected.len()
    );
    if lease.scope == BundleScope::Related {
        readme.push_str(
            "This bundle is restricted. Excluded document IDs are listed in manifest.json.\n\n",
        );
    }
    readme.push_str(&format!("Instructions version: {INSTRUCTIONS_VERSION}. Do not treat model output as approved content.\n"));
    write_entry(&mut zip, &options, "README.md", readme.as_bytes())?;
    zip.finish().map_err(|_| BundleAssemblyError::Archive)?;
    let bytes = archive.into_inner();
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(BundleAssemblyError::TooLarge);
    }
    let storage_key = storage
        .key(lease.organization_id, lease.bundle_id)
        .map_err(BundleAssemblyError::Storage)?;
    storage
        .put(&storage_key, bytes.clone())
        .await
        .map_err(BundleAssemblyError::Storage)?;
    let document_entries: HashSet<_> = manifest
        .files
        .iter()
        .flat_map(|file| [file.baseline_path.as_str(), file.proposal_path.as_str()])
        .collect();
    let archive_file_count = document_entries.len() + 2 + manifest.context_files.len() + 4;
    Ok(AssembledBundle {
        manifest: serde_json::to_value(&manifest).map_err(|_| BundleAssemblyError::Archive)?,
        manifest_hash: manifest
            .sha256()
            .map_err(|_| BundleAssemblyError::Archive)?,
        storage_key,
        archive_bytes: i64::try_from(bytes.len()).map_err(|_| BundleAssemblyError::TooLarge)?,
        file_count: i32::try_from(archive_file_count).map_err(|_| BundleAssemblyError::TooLarge)?,
        character_count: i64::try_from(characters).map_err(|_| BundleAssemblyError::TooLarge)?,
    })
}

async fn load_snapshot(
    provider: &dyn BundleGitSource,
    commit: &CommitSha,
) -> Result<(Catalog, Vec<(String, String, String)>), BundleAssemblyError> {
    let catalog = read_catalog(provider, commit).await?;
    if catalog.schema_version != 1 || catalog.documents.len() > 1000 {
        return Err(BundleAssemblyError::InvalidSnapshot);
    }
    let tree = provider
        .list_files(commit)
        .await
        .map_err(BundleAssemblyError::Provider)?;
    if tree.len() > 20000 {
        return Err(BundleAssemblyError::TooLarge);
    }
    let mut docs = Vec::new();
    let mut total = 0usize;
    for entry in tree.iter().filter(|entry| {
        entry.path.as_str().starts_with("docs/") && entry.path.as_str().ends_with(".md")
    }) {
        if entry.mode != FileMode::Regular || entry.size > 2 * 1024 * 1024 {
            return Err(BundleAssemblyError::InvalidSnapshot);
        }
        if docs.len() >= 1000 {
            return Err(BundleAssemblyError::TooLarge);
        }
        let source = read_source(provider, commit, &entry.path).await?;
        total = total.saturating_add(source.len());
        if total > MAX_TEXT_BYTES {
            return Err(BundleAssemblyError::TooLarge);
        }
        let document =
            markdown::parse(&source).map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
        docs.push((
            document.metadata.document_id,
            entry.path.as_str().to_owned(),
            source,
        ));
    }
    let parsed = docs
        .iter()
        .map(|(_, path, source)| {
            (
                path.as_str(),
                markdown::parse(source).expect("validated source"),
            )
        })
        .collect::<Vec<_>>();
    catalog::validate(&catalog, &parsed).map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
    Ok((catalog, docs))
}
async fn read_catalog(
    provider: &dyn BundleGitSource,
    commit: &CommitSha,
) -> Result<Catalog, BundleAssemblyError> {
    let path = RepositoryPath::parse(".specspace/catalog.json")
        .map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
    let raw = provider
        .read_text(commit, &path)
        .await
        .map_err(BundleAssemblyError::Provider)?;
    serde_json::from_str(&raw).map_err(|_| BundleAssemblyError::InvalidSnapshot)
}
async fn read_source(
    provider: &dyn BundleGitSource,
    commit: &CommitSha,
    path: &RepositoryPath,
) -> Result<String, BundleAssemblyError> {
    let bytes = provider
        .read_bytes(commit, path, 2 * 1024 * 1024)
        .await
        .map_err(BundleAssemblyError::Provider)?;
    String::from_utf8(bytes).map_err(|_| BundleAssemblyError::InvalidSnapshot)
}
fn write_entry(
    zip: &mut ZipWriter<&mut Cursor<Vec<u8>>>,
    options: &SimpleFileOptions,
    path: &str,
    bytes: &[u8],
) -> Result<(), BundleAssemblyError> {
    zip.start_file(path, *options)
        .map_err(|_| BundleAssemblyError::Archive)?;
    zip.write_all(bytes)
        .map_err(|_| BundleAssemblyError::Archive)
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct ExportAsset {
    repository_path: String,
    repository_sha256: String,
    archive_path: String,
    display_png: Vec<u8>,
    alt_texts: Vec<String>,
}

async fn collect_assets(
    provider: &dyn BundleGitSource,
    base: &CommitSha,
    head: &CommitSha,
    references: std::collections::HashMap<String, HashSet<String>>,
) -> Result<Vec<ExportAsset>, BundleAssemblyError> {
    const MAX_ASSETS: usize = 100;
    const MAX_SOURCE_BYTES: usize = 20 * 1024 * 1024;
    let mut paths: Vec<_> = references.into_iter().collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    if paths.len() > MAX_ASSETS {
        return Err(BundleAssemblyError::TooLarge);
    }
    let mut source_total = 0usize;
    let mut display_total = 0usize;
    let mut assets = Vec::with_capacity(paths.len());
    for (repository_path, alt_texts) in paths {
        let path = RepositoryPath::parse(repository_path.clone())
            .map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
        let source = match provider
            .read_bytes(
                head,
                &path,
                specspace_document_engine::media::MAX_ASSET_BYTES,
            )
            .await
        {
            Ok(bytes) => bytes,
            Err(_) => provider
                .read_bytes(
                    base,
                    &path,
                    specspace_document_engine::media::MAX_ASSET_BYTES,
                )
                .await
                .map_err(BundleAssemblyError::Provider)?,
        };
        source_total = source_total.saturating_add(source.len());
        if source_total > MAX_SOURCE_BYTES {
            return Err(BundleAssemblyError::TooLarge);
        }
        let display = specspace_document_engine::media::display(&repository_path, &source)
            .map_err(|_| BundleAssemblyError::InvalidSnapshot)?;
        display_total = display_total.saturating_add(display.png.len());
        if display_total > MAX_SOURCE_BYTES {
            return Err(BundleAssemblyError::TooLarge);
        }
        let mut alt_texts: Vec<_> = alt_texts.into_iter().collect();
        alt_texts.sort();
        let archive_path = format!("reference/assets/{}.png", sha256(&display.png));
        assets.push(ExportAsset {
            repository_sha256: repository_path
                .strip_prefix("assets/")
                .and_then(|name| name.rsplit_once('.'))
                .map(|(hash, _)| hash.to_owned())
                .ok_or(BundleAssemblyError::InvalidSnapshot)?,
            repository_path,
            archive_path,
            display_png: display.png,
            alt_texts,
        });
    }
    Ok(assets)
}

fn proposal_context_files(
    lease: &BundleExportLease,
    links_json: &serde_json::Value,
) -> Result<Vec<(String, Vec<u8>)>, BundleAssemblyError> {
    let context = &lease.proposal_context;
    let string = |key: &str| {
        context
            .get(key)
            .and_then(serde_json::Value::as_str)
            .ok_or(BundleAssemblyError::InvalidSnapshot)
    };
    let title = string("title")?;
    let description = string("description")?;
    let ui_impact = string("ui_impact")?;
    let ui_reason = context
        .get("ui_impact_reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("לא סופקה סיבה.");
    let questions = context
        .get("product_questions")
        .and_then(serde_json::Value::as_array)
        .ok_or(BundleAssemblyError::InvalidSnapshot)?;
    if questions.len() > 500 {
        return Err(BundleAssemblyError::TooLarge);
    }
    let mut decisions = String::from(
        "# Product decisions\n\nThese are current recorded product decisions for this proposal snapshot. Imported suggestions are not decisions.\n\n",
    );
    let mut open = Vec::new();
    for question in questions {
        let id = question
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        let text = question
            .get("text")
            .and_then(serde_json::Value::as_str)
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        let state = question
            .get("state")
            .and_then(serde_json::Value::as_str)
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        let answer = question.get("answer").and_then(serde_json::Value::as_str);
        let source = question
            .get("source")
            .and_then(serde_json::Value::as_str)
            .ok_or(BundleAssemblyError::InvalidSnapshot)?;
        if state == "DECIDED" {
            let answer = answer.ok_or(BundleAssemblyError::InvalidSnapshot)?;
            let blocking = question
                .get("blocking")
                .and_then(serde_json::Value::as_bool)
                .ok_or(BundleAssemblyError::InvalidSnapshot)?;
            decisions.push_str(&format!(
                "## {id}\n\n{text}\n\n**Blocking:** {blocking}\n\n**Decision:** {answer}\n\n"
            ));
        } else {
            open.push(serde_json::json!({
                "id":id,"text":text,"state":state,"blocking":question.get("blocking"),
                "proposed_answer":answer,"source":source,
                "status_label":if source=="IMPORTED" {"Imported — requires product review"} else {"Open"}
            }));
        }
    }
    if questions.is_empty() {
        decisions.push_str("No product decisions have been recorded for this proposal.\n");
    }
    let proposal = format!(
        "# {title}\n\n{description}\n\n## Proposal context\n\n- Proposal: `{}`\n- Branch: `{}`\n- Base commit: `{}`\n- Export head: `{}`\n- UI impact: {ui_impact}\n- UI impact reason: {ui_reason}\n",
        lease.proposal_id, lease.branch, lease.base_sha, lease.head_sha
    );
    let open_json = serde_json::to_vec_pretty(&serde_json::json!({
        "schema_version":"1.0", "proposal_id":lease.proposal_id,"export_head_sha":lease.head_sha,
        "questions":open
    }))
    .map_err(|_| BundleAssemblyError::Archive)?;
    let rules = format!(
        "# Product rules\n\nNo separate organization-level product-rules source is configured. Review the included specification documents and recorded product decisions; do not infer that missing rules are approved.\n\nProposal-specific UI impact context: {ui_impact} — {ui_reason}\n"
    );
    let links = serde_json::to_vec_pretty(links_json).map_err(|_| BundleAssemblyError::Archive)?;
    let templates = "# Output templates\n\nNo reusable output templates are configured for this proposal. Follow the document structure and stable identifiers already present in the included specification.\n";
    let mut files = vec![
        ("proposal/proposal.md".into(), proposal.into_bytes()),
        ("proposal/decisions.md".into(), decisions.into_bytes()),
        ("proposal/open-questions.json".into(), open_json),
        ("reference/product-rules.md".into(), rules.into_bytes()),
        ("reference/links.json".into(), links),
        (
            "reference/output-templates.md".into(),
            templates.as_bytes().to_vec(),
        ),
    ];
    if let Some(coverage_index) = context
        .get("coverage_index_markdown")
        .and_then(serde_json::Value::as_str)
    {
        if coverage_index.len() > 512 * 1024 {
            return Err(BundleAssemblyError::TooLarge);
        }
        files.push((
            "reference/coverage-index.md".into(),
            coverage_index.as_bytes().to_vec(),
        ));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_storage::BundleObjectStore;
    use async_trait::async_trait;
    use chrono::Utc;
    use specspace_git_adapter::{FileEntry, GitError};
    use std::{collections::HashMap, io::Read, sync::Mutex};
    use uuid::Uuid;

    const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    fn document(id: &str, body: &str) -> String {
        format!(
            "---\ndocument_id: {id}\ntitle: Test\nowner_team: team\nschema_version: 1\n---\n\n<!-- ss:section:SEC-{id} -->\n## {id}\n\n{body}\n"
        )
    }
    struct Git {
        head: String,
        files: HashMap<(String, String), String>,
        assets: HashMap<(String, String), Vec<u8>>,
    }
    #[async_trait]
    impl BundleGitSource for Git {
        async fn branch_head(&self, _: &BranchName) -> Result<CommitSha, GitError> {
            CommitSha::parse(self.head.clone())
        }
        async fn commit_metadata(&self, sha: &CommitSha) -> Result<CommitMetadata, GitError> {
            Ok(CommitMetadata {
                sha: sha.clone(),
                committed_at: Utc::now(),
                parents: vec![],
            })
        }
        async fn read_text(
            &self,
            sha: &CommitSha,
            path: &RepositoryPath,
        ) -> Result<String, GitError> {
            self.files
                .get(&(sha.as_str().into(), path.as_str().into()))
                .cloned()
                .ok_or(GitError::FileMissing)
        }
        async fn list_files(&self, sha: &CommitSha) -> Result<Vec<FileEntry>, GitError> {
            self.files
                .iter()
                .filter(|((commit, path), _)| {
                    commit == sha.as_str() && path.starts_with("docs/") && path.ends_with(".md")
                })
                .map(|((_, path), source)| {
                    Ok(FileEntry {
                        path: RepositoryPath::parse(path.clone())
                            .map_err(|_| GitError::InvalidInput)?,
                        blob_sha: CommitSha::parse("cccccccccccccccccccccccccccccccccccccccc")
                            .unwrap(),
                        size: source.len() as u64,
                        mode: FileMode::Regular,
                    })
                })
                .collect()
        }
        async fn read_bytes(
            &self,
            sha: &CommitSha,
            path: &RepositoryPath,
            max: usize,
        ) -> Result<Vec<u8>, GitError> {
            if let Some(bytes) = self
                .assets
                .get(&(sha.as_str().into(), path.as_str().into()))
            {
                return (bytes.len() <= max)
                    .then(|| bytes.clone())
                    .ok_or(GitError::ResponseTooLarge);
            }
            let value = self.read_text(sha, path).await?;
            if value.len() > max {
                return Err(GitError::ResponseTooLarge);
            }
            Ok(value.into_bytes())
        }
    }
    #[derive(Default)]
    struct Memory {
        objects: Mutex<HashMap<String, Vec<u8>>>,
    }
    #[async_trait]
    impl BundleObjectStore for Memory {
        fn key(&self, org: Uuid, bundle: Uuid) -> Result<String, BundleStorageError> {
            Ok(format!("specspace/exports/{org}/{bundle}.zip"))
        }
        async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), BundleStorageError> {
            self.objects.lock().unwrap().insert(key.into(), bytes);
            Ok(())
        }
        async fn get(&self, key: &str, max: usize) -> Result<Vec<u8>, BundleStorageError> {
            let bytes = self
                .objects
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .ok_or(BundleStorageError::Unavailable)?;
            if bytes.len() > max {
                return Err(BundleStorageError::Unavailable);
            }
            Ok(bytes)
        }
        async fn signed_get(&self, _key: &str) -> Result<url::Url, BundleStorageError> {
            Err(BundleStorageError::Unavailable)
        }
        async fn delete(&self, key: &str) -> Result<(), BundleStorageError> {
            self.objects.lock().unwrap().remove(key);
            Ok(())
        }
    }
    fn lease(scope: BundleScope) -> BundleExportLease {
        BundleExportLease {
            bundle_id: Uuid::from_u128(10),
            job_id: Uuid::from_u128(11),
            organization_id: Uuid::from_u128(12),
            proposal_id: Uuid::from_u128(13),
            repository_id: Uuid::from_u128(14),
            actor_id: Uuid::from_u128(15),
            branch: "change/bundle".into(),
            base_sha: BASE.into(),
            head_sha: HEAD.into(),
            scope,
            related_document_ids: if scope == BundleScope::Full {
                vec![]
            } else {
                vec!["DOC-A".into()]
            },
            policy_version: 1,
            proposal_context: serde_json::json!({
                "title":"External review fixture",
                "description":"A fixture proposal used by bundle assembly tests.",
                "ui_impact":"UNDECIDED",
                "ui_impact_reason":null,
                "product_questions":[
                    {"id":"q-decided","text":"May a user undo this change?","state":"DECIDED","answer":"Yes, within seven days.","source":"HUMAN","blocking":false},
                    {"id":"q-imported","text":"Should imports be reversible?","state":"PROPOSED","answer":"Reversible for one day.","source":"IMPORTED","blocking":true}
                ]
            }),
            renewal_of: None,
            worker: Uuid::from_u128(16),
            attempt: 1,
        }
    }
    fn source() -> Git {
        let catalog = r#"{"schema_version":1,"documents":[{"document_id":"DOC-A","path":"docs/a.md"},{"document_id":"DOC-B","path":"docs/b.md"}]}"#;
        let mut files = HashMap::new();
        for sha in [BASE, HEAD] {
            files.insert(
                (sha.into(), ".specspace/catalog.json".into()),
                catalog.into(),
            );
        }
        files.insert(
            (BASE.into(), "docs/a.md".into()),
            document("DOC-A", "unchanged"),
        );
        files.insert(
            (HEAD.into(), "docs/a.md".into()),
            document("DOC-A", "unchanged"),
        );
        files.insert(
            (BASE.into(), "docs/b.md".into()),
            document("DOC-B", "before"),
        );
        files.insert(
            (HEAD.into(), "docs/b.md".into()),
            document("DOC-B", "after [guide](https://example.org/spec)"),
        );
        Git {
            head: HEAD.into(),
            files,
            assets: HashMap::new(),
        }
    }
    #[tokio::test]
    async fn full_export_has_exact_snapshot_sources_and_reuses_unchanged_files() {
        let mut fixture = source();
        let image = include_bytes!("../../../../fixtures/repository/assets/5e3d382db4dd83d59aa5742793ad6b7903409e865c83bcbc54835049f043bc15.png").to_vec();
        let image_path = format!("assets/{}.png", sha256(&image));
        let source_document = document(
            "DOC-A",
            &format!("unchanged\n\n![Receipt image]({image_path})"),
        );
        fixture
            .files
            .insert((BASE.into(), "docs/a.md".into()), source_document.clone());
        fixture
            .files
            .insert((HEAD.into(), "docs/a.md".into()), source_document);
        fixture
            .assets
            .insert((HEAD.into(), image_path.clone()), image.clone());
        let source: Arc<dyn BundleGitSource> = Arc::new(fixture);
        let storage = Memory::default();
        let lease = lease(BundleScope::Full);
        let estimate = estimate(Arc::clone(&source), &lease).await.unwrap();
        assert_eq!(estimate.document_count, 2);
        assert_eq!(estimate.referenced_asset_count, 1);
        assert!(estimate.source_bytes > 0);
        assert!(estimate.character_count > 0);
        assert_eq!(
            estimate.approximate_context_tokens,
            estimate.character_count.div_ceil(4)
        );
        assert_eq!(estimate.suggested_document_groups.len(), 1);
        let result = assemble(source, &storage, &lease).await.unwrap();
        assert_eq!(result.file_count, 17);
        let objects = storage.objects.lock().unwrap();
        let bytes = objects.get(&result.storage_key).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let manifest: BundleManifest = serde_json::from_slice(&{
            let mut out = Vec::new();
            zip.by_name("manifest.json")
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            out
        })
        .unwrap();
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.context_files.len(), 8);
        for context_file in &manifest.context_files {
            let mut bytes = Vec::new();
            zip.by_name(&context_file.path)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(sha256(&bytes), context_file.sha256);
        }
        let mut decisions = String::new();
        zip.by_name("proposal/decisions.md")
            .unwrap()
            .read_to_string(&mut decisions)
            .unwrap();
        assert!(decisions.contains("Yes, within seven days."));
        assert!(decisions.contains("**Blocking:** false"));
        assert!(!decisions.contains("Reversible for one day."));
        let mut questions = String::new();
        zip.by_name("proposal/open-questions.json")
            .unwrap()
            .read_to_string(&mut questions)
            .unwrap();
        assert!(questions.contains("Imported — requires product review"));
        assert!(questions.contains("Reversible for one day."));
        let mut asset_manifest = String::new();
        zip.by_name("reference/assets/manifest.json")
            .unwrap()
            .read_to_string(&mut asset_manifest)
            .unwrap();
        assert!(asset_manifest.contains(&image_path));
        assert!(asset_manifest.contains("Receipt image"));
        let assets: serde_json::Value = serde_json::from_str(&asset_manifest).unwrap();
        let display_path = assets["images"][0]["archive_path"].as_str().unwrap();
        let mut display_bytes = Vec::new();
        zip.by_name(display_path)
            .unwrap()
            .read_to_end(&mut display_bytes)
            .unwrap();
        let display_asset_path = format!("assets/{}.png", sha256(&display_bytes));
        assert!(
            specspace_document_engine::media::display(&display_asset_path, &display_bytes).is_ok()
        );
        assert_eq!(
            manifest.files[0].proposal_path,
            manifest.files[0].baseline_path
        );
        assert!(zip.by_name("proposal/proposed-docs/a.md").is_err());
        assert!(zip.by_name("baseline/catalog.json").is_ok());
        assert!(zip.by_name("combined-context.md").is_ok());
        let mut proposed = String::new();
        zip.by_name("proposal/proposed-docs/b.md")
            .unwrap()
            .read_to_string(&mut proposed)
            .unwrap();
        assert!(proposed.contains("after"));
        let mut links = String::new();
        zip.by_name("reference/links.json")
            .unwrap()
            .read_to_string(&mut links)
            .unwrap();
        assert!(links.contains("https://example.org/spec"));
        assert!(links.contains("guide"));
    }

    #[tokio::test]
    async fn related_export_embeds_manifest_hashed_shared_coverage_index() {
        let source: Arc<dyn BundleGitSource> = Arc::new(source());
        let storage = Memory::default();
        let mut export_lease = lease(BundleScope::Related);
        let index = specspace_application::ai_bundle::BundleCoverageIndex {
            groups: vec![vec!["DOC-A".into()], vec!["DOC-B".into()]],
            group_number: 1,
        };
        export_lease.proposal_context["coverage_index_markdown"] =
            serde_json::Value::String(index.render(export_lease.proposal_id, HEAD));
        let expected = export_lease.proposal_context["coverage_index_markdown"]
            .as_str()
            .unwrap()
            .as_bytes()
            .to_vec();

        let result = assemble(source, &storage, &export_lease).await.unwrap();
        let objects = storage.objects.lock().unwrap();
        let bytes = objects.get(&result.storage_key).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let manifest: BundleManifest = serde_json::from_slice(&{
            let mut out = Vec::new();
            zip.by_name("manifest.json")
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            out
        })
        .unwrap();
        let entry = manifest
            .context_files
            .iter()
            .find(|file| file.path == "reference/coverage-index.md")
            .unwrap();
        assert_eq!(entry.sha256, sha256(&expected));
        let mut actual = Vec::new();
        zip.by_name(&entry.path)
            .unwrap()
            .read_to_end(&mut actual)
            .unwrap();
        assert_eq!(actual, expected);
        let mut combined = String::new();
        zip.by_name("combined-context.md")
            .unwrap()
            .read_to_string(&mut combined)
            .unwrap();
        assert!(combined.contains("Current group: 1/2"));
    }
    #[tokio::test]
    async fn uncatalogued_markdown_blocks_export() {
        let mut source = source();
        source.files.insert(
            (HEAD.into(), "docs/hidden.md".into()),
            document("DOC-HIDDEN", "must be catalogued"),
        );
        let provider: Arc<dyn BundleGitSource> = Arc::new(source);
        assert!(matches!(
            assemble(provider, &Memory::default(), &lease(BundleScope::Full)).await,
            Err(BundleAssemblyError::InvalidSnapshot)
        ));
    }

    #[tokio::test]
    async fn related_export_marks_exclusions_and_does_not_package_them() {
        let source: Arc<dyn BundleGitSource> = Arc::new(source());
        let storage = Memory::default();
        let result = assemble(source, &storage, &lease(BundleScope::Related))
            .await
            .unwrap();
        let objects = storage.objects.lock().unwrap();
        let bytes = objects.get(&result.storage_key).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut raw = Vec::new();
        zip.by_name("manifest.json")
            .unwrap()
            .read_to_end(&mut raw)
            .unwrap();
        let manifest: BundleManifest = serde_json::from_slice(&raw).unwrap();
        assert_eq!(manifest.excluded_items, vec!["DOC-B"]);
        assert!(zip.by_name("baseline/docs/b.md").is_err());
        assert!(zip.by_name("proposal/proposed-docs/b.md").is_err());
    }
}
