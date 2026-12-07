//! Strict, side-effect-free validation and planning for external AI results.
//!
//! ZIP decoding is handled by infrastructure. This module validates the result
//! protocol against the server-owned export manifest and a pinned proposal
//! snapshot; it never writes to Git.
use crate::ai_bundle::{BUNDLE_SCHEMA_VERSION, BundleManifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specspace_domain::product_question::QuestionText;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub const RESULT_SCHEMA_VERSION: &str = "1.0";
pub const MAX_RESULT_FILES: usize = 50;
pub const MAX_RESULT_BYTES: usize = 10 * 1024 * 1024;
const MAX_MARKDOWN_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResultManifest {
    pub schema_version: String,
    pub bundle_id: Uuid,
    pub export_head_sha: String,
    pub summary: String,
    pub reviewed_document_ids: Vec<String>,
    pub unreviewed_document_ids: Vec<String>,
    pub open_questions_file: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    pub operations: Vec<ChangeOperation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum ChangeOperation {
    #[serde(rename = "reorder_catalog")]
    ReorderCatalog {
        document_ids: Vec<String>,
        reason: String,
    },
    Create {
        path: String,
        document_id: String,
        expected_export_sha256: Option<String>,
        content_path: String,
        reason: String,
    },
    Update {
        path: String,
        document_id: String,
        expected_export_sha256: String,
        content_path: String,
        reason: String,
    },
    Delete {
        path: String,
        document_id: String,
        expected_export_sha256: String,
        reason: String,
    },
    Rename {
        from_path: String,
        path: String,
        document_id: String,
        expected_export_sha256: String,
        content_path: String,
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct CurrentDocument {
    pub document_id: String,
    pub path: String,
    pub sha256: String,
    pub markdown: String,
}

#[derive(Clone, Debug)]
pub struct ExportedDocument {
    pub document_id: String,
    pub path: String,
    pub sha256: String,
    pub markdown: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannedAction {
    ReorderCatalog {
        document_ids: Vec<String>,
    },
    Create {
        path: String,
        document_id: String,
        markdown: String,
    },
    Update {
        path: String,
        document_id: String,
        markdown: String,
    },
    Delete {
        path: String,
        document_id: String,
    },
    Rename {
        from_path: String,
        path: String,
        document_id: String,
        markdown: String,
    },
}

#[derive(Clone, Debug)]
pub struct ImportPlan {
    pub result_sha256: String,
    pub export_head_sha: String,
    pub actions: Vec<PlannedAction>,
    pub decisions_markdown: Option<String>,
    pub open_questions_json: Option<String>,
    pub imported_questions: Vec<ImportedQuestion>,
    pub summary: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportedQuestion {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub blocking: bool,
    pub proposed_answer: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionsFile {
    schema_version: String,
    proposal_id: Uuid,
    export_head_sha: String,
    questions: Vec<QuestionFileEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionFileEntry {
    id: String,
    text: String,
    #[serde(default)]
    state: Option<String>,
    blocking: bool,
    proposed_answer: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    status_label: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    UnsupportedSchema,
    InvalidIdentity,
    InvalidPath,
    ForbiddenPath,
    InvalidChanges,
    MissingFile(String),
    ExtraFile(String),
    HashMismatch(String),
    InvalidDocument(String),
    Conflict(String),
    TooLarge,
}

/// Validate data already extracted under strict archive limits. The input map
/// contains only regular UTF-8 files from the accepted result layout.
pub fn plan(
    bundle: &BundleManifest,
    result_bytes: &[u8],
    changes_bytes: &[u8],
    files: &HashMap<String, Vec<u8>>,
    current: &[CurrentDocument],
    exported_content: &[ExportedDocument],
    exported_catalog: &HashMap<String, String>,
) -> Result<ImportPlan, ImportError> {
    if result_bytes.len().saturating_add(changes_bytes.len()) > MAX_RESULT_BYTES
        || files.len() > MAX_RESULT_FILES
        || files.values().map(Vec::len).sum::<usize>() > MAX_RESULT_BYTES
    {
        return Err(ImportError::TooLarge);
    }
    let result: ResultManifest =
        serde_json::from_slice(result_bytes).map_err(|_| ImportError::InvalidChanges)?;
    if result.schema_version != RESULT_SCHEMA_VERSION {
        return Err(ImportError::UnsupportedSchema);
    }
    if result.summary.trim().is_empty() || result.summary.chars().count() > 10_000 {
        return Err(ImportError::InvalidChanges);
    }
    if bundle.schema_version != BUNDLE_SCHEMA_VERSION
        || result.bundle_id != bundle.bundle_id
        || result.export_head_sha != bundle.export_head_sha
        || !valid_git_sha(&result.export_head_sha)
    {
        return Err(ImportError::InvalidIdentity);
    }
    let changes: Changes =
        serde_json::from_slice(changes_bytes).map_err(|_| ImportError::InvalidChanges)?;
    if changes.operations.len() > MAX_RESULT_FILES {
        return Err(ImportError::TooLarge);
    }
    let mut exported = HashMap::new();
    let mut exported_ids = HashSet::new();
    for file in &bundle.files {
        if !crate::draft::valid_document_id(&file.document_id)
            || !safe_doc_path(&file.repository_path)
            || !exported_ids.insert(file.document_id.to_lowercase())
        {
            return Err(ImportError::InvalidIdentity);
        }
        exported.insert(file.document_id.as_str(), file);
    }
    let mut catalog_ids = HashSet::new();
    let mut catalog_paths = HashSet::new();
    for (id, path) in exported_catalog {
        if !crate::draft::valid_document_id(id)
            || !safe_doc_path(path)
            || !catalog_ids.insert(id.to_lowercase())
            || !catalog_paths.insert(path.to_lowercase())
        {
            return Err(ImportError::InvalidIdentity);
        }
    }
    let mut acknowledged = HashSet::new();
    for id in result
        .reviewed_document_ids
        .iter()
        .chain(&result.unreviewed_document_ids)
    {
        if !valid_id(id)
            || !exported.contains_key(id.as_str())
            || !acknowledged.insert(id.to_lowercase())
        {
            return Err(ImportError::InvalidIdentity);
        }
    }
    if acknowledged != exported_ids {
        return Err(ImportError::InvalidIdentity);
    }
    let mut live_by_id = HashMap::new();
    let mut live_paths = HashMap::new();
    for doc in current {
        if !crate::draft::valid_document_id(&doc.document_id)
            || !safe_doc_path(&doc.path)
            || live_by_id.insert(doc.document_id.as_str(), doc).is_some()
            || live_paths
                .insert(doc.path.to_lowercase(), doc.document_id.as_str())
                .is_some()
        {
            return Err(ImportError::InvalidIdentity);
        }
    }
    let mut exported_text = HashMap::new();
    let mut exported_paths = HashSet::new();
    for doc in exported_content {
        if !crate::draft::valid_document_id(&doc.document_id)
            || !safe_doc_path(&doc.path)
            || exported_text
                .insert(doc.document_id.as_str(), doc)
                .is_some()
            || !exported_paths.insert(doc.path.to_lowercase())
        {
            return Err(ImportError::InvalidIdentity);
        }
    }
    let mut seen_ids = HashSet::new();
    let mut seen_paths = HashSet::new();
    let mut used_files = HashSet::new();
    let mut actions = Vec::new();
    let mut catalog_order = None;
    for operation in changes.operations {
        let operation = match operation {
            ChangeOperation::ReorderCatalog {
                document_ids,
                reason,
            } => {
                if catalog_order.is_some()
                    || !valid_reason(&reason)
                    || document_ids.len() > 1000
                    || document_ids
                        .iter()
                        .any(|id| !crate::draft::valid_document_id(id))
                    || document_ids.iter().collect::<HashSet<_>>().len() != document_ids.len()
                {
                    return Err(ImportError::InvalidChanges);
                }
                catalog_order = Some(document_ids.clone());
                actions.push(PlannedAction::ReorderCatalog { document_ids });
                continue;
            }
            other => other,
        };
        let (id, path, from_path, content_path, expected, action) = match operation {
            ChangeOperation::ReorderCatalog { .. } => unreachable!("handled above"),
            ChangeOperation::Create {
                path,
                document_id,
                expected_export_sha256,
                content_path,
                reason,
            } => {
                if expected_export_sha256.is_some() || !valid_reason(&reason) {
                    return Err(ImportError::InvalidChanges);
                }
                (document_id, path, None, Some(content_path), None, 0)
            }
            ChangeOperation::Update {
                path,
                document_id,
                expected_export_sha256,
                content_path,
                reason,
            } => {
                if !valid_reason(&reason) {
                    return Err(ImportError::InvalidChanges);
                }
                (
                    document_id,
                    path,
                    None,
                    Some(content_path),
                    Some(expected_export_sha256),
                    1,
                )
            }
            ChangeOperation::Delete {
                path,
                document_id,
                expected_export_sha256,
                reason,
            } => {
                if !valid_reason(&reason) {
                    return Err(ImportError::InvalidChanges);
                }
                (
                    document_id,
                    path,
                    None,
                    None,
                    Some(expected_export_sha256),
                    2,
                )
            }
            ChangeOperation::Rename {
                from_path,
                path,
                document_id,
                expected_export_sha256,
                content_path,
                reason,
            } => {
                if !valid_reason(&reason) {
                    return Err(ImportError::InvalidChanges);
                }
                (
                    document_id,
                    path,
                    Some(from_path),
                    Some(content_path),
                    Some(expected_export_sha256),
                    3,
                )
            }
        };
        if !path.starts_with("docs/")
            || from_path
                .as_deref()
                .is_some_and(|source| !source.starts_with("docs/"))
        {
            return Err(ImportError::ForbiddenPath);
        }
        if !safe_doc_path(&path)
            || from_path
                .as_deref()
                .is_some_and(|source| !safe_doc_path(source))
        {
            return Err(ImportError::InvalidPath);
        }
        if !crate::draft::valid_document_id(&id) || !safe_doc_path(&path) {
            return Err(ImportError::InvalidPath);
        }
        if !seen_ids.insert(id.clone()) || !seen_paths.insert(path.to_lowercase()) {
            return Err(ImportError::InvalidPath);
        }
        if from_path
            .as_deref()
            .is_some_and(|source| !seen_paths.insert(source.to_lowercase()))
        {
            return Err(ImportError::InvalidChanges);
        }
        if action == 0
            && (exported.contains_key(id.as_str())
                || live_by_id.contains_key(id.as_str())
                || exported_catalog.contains_key(&id)
                || exported_catalog
                    .values()
                    .any(|p| p.eq_ignore_ascii_case(&path)))
        {
            return Err(ImportError::InvalidChanges);
        }
        let (export_path, export_hash) = if let Some(base) = exported.get(id.as_str()) {
            if let Some(from) = from_path.as_deref()
                && (!safe_doc_path(from) || base.repository_path != from)
            {
                return Err(ImportError::InvalidPath);
            }
            (base.repository_path.as_str(), base.proposal_sha256.as_str())
        } else if action == 0 {
            ("", "")
        } else {
            return Err(ImportError::InvalidChanges);
        };
        if let Some(expected) = expected
            && expected != export_hash
        {
            return Err(ImportError::HashMismatch(export_path.into()));
        }
        match action {
            0 => {
                if !export_path.is_empty() || live_paths.contains_key(&path.to_lowercase()) {
                    return Err(ImportError::Conflict(path));
                }
            }
            _ => {
                if export_path.is_empty() || export_path != from_path.as_deref().unwrap_or(&path) {
                    return Err(ImportError::InvalidPath);
                }
                let live = live_by_id
                    .get(id.as_str())
                    .ok_or_else(|| ImportError::Conflict(path.clone()))?;
                if action != 3 && live.path != path {
                    return Err(ImportError::Conflict(path));
                }
                let old = exported_text
                    .get(id.as_str())
                    .ok_or_else(|| ImportError::MissingFile(export_path.into()))?;
                if old.path != export_path || old.sha256 != export_hash {
                    return Err(ImportError::InvalidIdentity);
                }
                if action == 2 && live.markdown != old.markdown {
                    return Err(ImportError::Conflict(path));
                }
                if action == 3 && live_paths.contains_key(&path.to_lowercase()) {
                    return Err(ImportError::Conflict(path));
                }
            }
        }
        let markdown = if let Some(content_path) = content_path {
            if !safe_result_file(&content_path) {
                return Err(ImportError::InvalidPath);
            }
            let bytes = files
                .get(&content_path)
                .ok_or_else(|| ImportError::MissingFile(content_path.clone()))?;
            used_files.insert(content_path.clone());
            if bytes.len() > MAX_MARKDOWN_BYTES {
                return Err(ImportError::TooLarge);
            }
            let markdown = std::str::from_utf8(bytes)
                .map_err(|_| ImportError::InvalidDocument(path.clone()))?
                .to_owned();
            let markdown = validate_markdown(&markdown, &id)
                .map_err(|_| ImportError::InvalidDocument(path.clone()))?;
            let merged = if action == 0 {
                markdown
            } else {
                let old = exported_text
                    .get(id.as_str())
                    .ok_or_else(|| ImportError::MissingFile(export_path.into()))?;
                let live = live_by_id
                    .get(id.as_str())
                    .ok_or_else(|| ImportError::Conflict(path.clone()))?;
                three_way_merge(&old.markdown, &live.markdown, &markdown)
                    .ok_or_else(|| ImportError::Conflict(path.clone()))?
            };
            Some(merged)
        } else {
            None
        };
        actions.push(match (action, markdown) {
            (0, Some(markdown)) => PlannedAction::Create {
                path,
                document_id: id,
                markdown,
            },
            (1, Some(markdown)) => PlannedAction::Update {
                path,
                document_id: id,
                markdown,
            },
            (2, None) => PlannedAction::Delete {
                path,
                document_id: id,
            },
            (3, Some(markdown)) => PlannedAction::Rename {
                from_path: from_path.unwrap(),
                path,
                document_id: id,
                markdown,
            },
            _ => return Err(ImportError::InvalidChanges),
        });
    }
    if let Some(order) = catalog_order {
        let mut final_ids: HashSet<String> = current
            .iter()
            .map(|document| document.document_id.clone())
            .collect();
        for action in &actions {
            match action {
                PlannedAction::Create { document_id, .. } => {
                    final_ids.insert(document_id.clone());
                }
                PlannedAction::Delete { document_id, .. } => {
                    final_ids.remove(document_id);
                }
                _ => {}
            }
        }
        if order.iter().cloned().collect::<HashSet<_>>() != final_ids {
            return Err(ImportError::InvalidChanges);
        }
    }
    if let Some(extra) = files.keys().find(|path| {
        !used_files.contains(*path)
            && !matches!(path.as_str(), "decisions.md" | "open-questions.json")
    }) {
        return Err(ImportError::ExtraFile(extra.clone()));
    }
    if let Some(q) = result.open_questions_file.as_deref()
        && q != "open-questions.json"
    {
        return Err(ImportError::InvalidPath);
    }
    if result.open_questions_file.is_some() != files.contains_key("open-questions.json") {
        return Err(ImportError::InvalidChanges);
    }
    let decisions_markdown = files
        .get("decisions.md")
        .map(|b| {
            std::str::from_utf8(b)
                .map(str::to_owned)
                .map_err(|_| ImportError::InvalidDocument("decisions.md".into()))
        })
        .transpose()?;
    let mut imported_questions = if let Some(markdown) = decisions_markdown.as_deref() {
        parse_imported_decisions(markdown)?
    } else {
        Vec::new()
    };
    let open_questions_json = files
        .get("open-questions.json")
        .map(|b| {
            serde_json::from_slice::<serde_json::Value>(b)
                .map_err(|_| ImportError::InvalidDocument("open-questions.json".into()))?;
            std::str::from_utf8(b)
                .map(str::to_owned)
                .map_err(|_| ImportError::InvalidDocument("open-questions.json".into()))
        })
        .transpose()?;
    let mut question_suggestions = if let Some(raw) = open_questions_json.as_deref() {
        let questions: QuestionsFile = serde_json::from_str(raw)
            .map_err(|_| ImportError::InvalidDocument("open-questions.json".into()))?;
        if questions.schema_version != RESULT_SCHEMA_VERSION
            || questions.proposal_id != bundle.proposal_id
            || questions.export_head_sha != bundle.export_head_sha
            || questions.questions.len() > 500
        {
            return Err(ImportError::InvalidIdentity);
        }
        let mut seen = HashSet::new();
        let mut imported = Vec::with_capacity(questions.questions.len());
        for question in questions.questions {
            if !valid_id(&question.id)
                || question.id.trim() != question.id
                || !seen.insert(question.id.to_lowercase())
                || QuestionText::new(&question.text).is_err()
                || question
                    .proposed_answer
                    .as_deref()
                    .is_some_and(|answer| QuestionText::new(answer).is_err())
                || question
                    .state
                    .as_deref()
                    .is_some_and(|state| !matches!(state, "OPEN" | "PROPOSED"))
                || question
                    .source
                    .as_deref()
                    .is_some_and(|source| !matches!(source, "HUMAN" | "IMPORTED"))
                || question
                    .status_label
                    .as_deref()
                    .is_some_and(|label| label.chars().count() > 200)
            {
                return Err(ImportError::InvalidDocument("open-questions.json".into()));
            }
            imported.push(ImportedQuestion {
                id: question.id,
                kind: "QUESTION".into(),
                text: question.text,
                blocking: question.blocking,
                proposed_answer: question.proposed_answer,
            });
        }
        imported
    } else {
        Vec::new()
    };
    let mut seen_question_ids: HashSet<String> = imported_questions
        .iter()
        .map(|question| question.id.to_lowercase())
        .collect();
    if question_suggestions
        .iter()
        .any(|question| !seen_question_ids.insert(question.id.to_lowercase()))
    {
        return Err(ImportError::InvalidDocument(
            "duplicate imported question identity".into(),
        ));
    }
    imported_questions.append(&mut question_suggestions);
    let result_sha256 = format!(
        "{:x}",
        Sha256::digest([result_bytes, changes_bytes, files_digest(files).as_slice()].concat())
    );
    Ok(ImportPlan {
        result_sha256,
        export_head_sha: bundle.export_head_sha.clone(),
        actions,
        decisions_markdown,
        open_questions_json,
        imported_questions,
        summary: result.summary,
    })
}

fn parse_imported_decisions(markdown: &str) -> Result<Vec<ImportedQuestion>, ImportError> {
    let mut sections = Vec::<(Uuid, Vec<&str>)>::new();
    let mut current: Option<(Uuid, Vec<&str>)> = None;
    for line in markdown.lines() {
        if let Some(raw_id) = line.strip_prefix("## ") {
            let id = Uuid::parse_str(raw_id.trim())
                .map_err(|_| ImportError::InvalidDocument("decisions.md".into()))?;
            if let Some(section) = current.replace((id, Vec::new())) {
                sections.push(section);
            }
        } else if let Some((_, body)) = current.as_mut() {
            body.push(line);
        }
    }
    if let Some(section) = current {
        sections.push(section);
    }
    if sections.len() > 500 {
        return Err(ImportError::TooLarge);
    }
    let mut seen = HashSet::new();
    let mut suggestions = Vec::with_capacity(sections.len());
    for (id, lines) in sections {
        if !seen.insert(id) {
            return Err(ImportError::InvalidDocument(
                "duplicate decisions.md identity".into(),
            ));
        }
        let mut decision_line = None;
        let mut blocking = None;
        for (index, line) in lines.iter().enumerate() {
            if let Some(answer) = line.strip_prefix("**Decision:**")
                && decision_line.replace((index, answer.trim())).is_some()
            {
                return Err(ImportError::InvalidDocument("decisions.md".into()));
            }
            if let Some(value) = line.strip_prefix("**Blocking:**") {
                let parsed = value
                    .trim()
                    .parse::<bool>()
                    .map_err(|_| ImportError::InvalidDocument("decisions.md".into()))?;
                if blocking.replace(parsed).is_some() {
                    return Err(ImportError::InvalidDocument("decisions.md".into()));
                }
            }
        }
        let Some((decision_index, answer)) = decision_line else {
            return Err(ImportError::InvalidDocument("decisions.md".into()));
        };
        let text = lines[..decision_index]
            .iter()
            .filter(|line| !line.starts_with("**Blocking:**"))
            .copied()
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        if QuestionText::new(&text).is_err() || QuestionText::new(answer).is_err() {
            return Err(ImportError::InvalidDocument("decisions.md".into()));
        }
        suggestions.push(ImportedQuestion {
            id: format!("decision:{id}"),
            kind: "DECISION".into(),
            text,
            blocking: blocking.unwrap_or(true),
            proposed_answer: Some(answer.to_owned()),
        });
    }
    Ok(suggestions)
}

fn files_digest(files: &HashMap<String, Vec<u8>>) -> Vec<u8> {
    let mut keys: Vec<_> = files.keys().collect();
    keys.sort();
    let mut h = Sha256::new();
    for key in keys {
        h.update(key.as_bytes());
        h.update([0]);
        h.update(Sha256::digest(&files[key]));
    }
    h.finalize().to_vec()
}
fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
}
fn valid_git_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn safe_doc_path(path: &str) -> bool {
    path.starts_with("docs/") && path.ends_with(".md") && safe_result_file(path)
}
fn safe_result_file(path: &str) -> bool {
    specspace_domain::RepositoryPath::parse(path.to_owned()).is_ok()
}
fn validate_markdown(source: &str, id: &str) -> Result<String, ()> {
    let normalized =
        specspace_document_engine::save_validation::normalize(source).map_err(|_| ())?;
    let document = specspace_document_engine::markdown::parse(&normalized).map_err(|_| ())?;
    if document.metadata.document_id != id {
        return Err(());
    }
    Ok(normalized)
}
fn valid_reason(reason: &str) -> bool {
    !reason.trim().is_empty() && reason.chars().count() <= 10_000 && !reason.contains('\0')
}

/// Deterministic line-based three-way merge. Overlapping edits are explicit
/// conflicts; this deliberately refuses ambiguous insertions at the same point.
fn three_way_merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == base {
        return Some(theirs.to_owned());
    }
    if theirs == base || ours == theirs {
        return Some(ours.to_owned());
    }
    let b: Vec<&str> = base.lines().collect();
    let o: Vec<&str> = ours.lines().collect();
    let t: Vec<&str> = theirs.lines().collect();
    if b.len().saturating_mul(o.len().max(t.len())) > 4_000_000 {
        return None;
    }
    let oe = edits(&b, &o);
    let te = edits(&b, &t);
    for left in &oe {
        for right in &te {
            let overlap = if left.start == left.end && right.start == right.end {
                left.start == right.start
            } else {
                left.start < right.end && right.start < left.end
                    || (left.start == left.end
                        && left.start >= right.start
                        && left.start <= right.end)
                    || (right.start == right.end
                        && right.start >= left.start
                        && right.start <= left.end)
            };
            if overlap {
                return None;
            }
        }
    }
    let mut all = oe;
    all.extend(te);
    all.sort_by_key(|edit| (edit.start, edit.end));
    let mut result = Vec::new();
    let mut cursor = 0;
    for edit in all {
        if edit.start < cursor {
            return None;
        }
        result.extend_from_slice(&b[cursor..edit.start]);
        result.extend(edit.replacement);
        cursor = edit.end;
    }
    result.extend_from_slice(&b[cursor..]);
    let mut merged = result.join("\n");
    let base_has_final_newline = base.ends_with('\n');
    let ours_has_final_newline = ours.ends_with('\n');
    let theirs_has_final_newline = theirs.ends_with('\n');
    let merged_has_final_newline = if ours_has_final_newline == base_has_final_newline {
        theirs_has_final_newline
    } else {
        ours_has_final_newline
    };
    if merged_has_final_newline {
        merged.push('\n');
    }
    Some(merged)
}
struct Edit<'a> {
    start: usize,
    end: usize,
    replacement: Vec<&'a str>,
}
fn edits<'a>(base: &[&str], side: &'a [&'a str]) -> Vec<Edit<'a>> {
    let n = base.len();
    let m = side.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if base[i] == side[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = vec![];
    let (mut start, mut end, mut replacement) = (None, 0, vec![]);
    let flush = |start: &mut Option<usize>,
                 end: &mut usize,
                 replacement: &mut Vec<&'a str>,
                 out: &mut Vec<Edit<'a>>| {
        if let Some(from) = start.take() {
            out.push(Edit {
                start: from,
                end: *end,
                replacement: std::mem::take(replacement),
            });
        }
    };
    while i < n || j < m {
        if i < n && j < m && base[i] == side[j] {
            flush(&mut start, &mut end, &mut replacement, &mut out);
            i += 1;
            j += 1;
        } else if j < m && (i == n || dp[i][j + 1] > dp[i + 1][j]) {
            if start.is_none() {
                start = Some(i);
                end = i;
            }
            replacement.push(side[j]);
            j += 1;
        } else {
            if start.is_none() {
                start = Some(i);
            }
            i += 1;
            end = i;
        }
    }
    flush(&mut start, &mut end, &mut replacement, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_bundle::{BundleFile, BundleScope};

    fn bundle() -> BundleManifest {
        BundleManifest {
            schema_version: "1.0".into(),
            bundle_id: Uuid::from_u128(1),
            organization_id: Uuid::from_u128(2),
            repository_id: Uuid::from_u128(3),
            proposal_id: Uuid::from_u128(4),
            branch: "change/24-import-test".into(),
            base_commit_sha: "a".repeat(40),
            export_head_sha: "b".repeat(64),
            policy_version: 1,
            created_at: "2026-12-05T10:00:00Z".into(),
            scope: BundleScope::Full,
            excluded_items: vec![],
            files: vec![BundleFile {
                document_id: "DOC-A".into(),
                repository_path: "docs/a.md".into(),
                baseline_path: "baseline/docs/a.md".into(),
                proposal_path: "proposal/proposed-docs/a.md".into(),
                baseline_sha256: "c".repeat(64),
                proposal_sha256: "d".repeat(64),
            }],
            context_files: vec![],
        }
    }
    fn markdown(id: &str, title: &str) -> String {
        format!(
            "---\ndocument_id: {id}\ntitle: {title}\nowner_team: test\nschema_version: 1\n---\n\n## Body\n"
        )
    }
    fn result() -> &'static [u8] {
        br#"{"schema_version":"1.0","bundle_id":"00000000-0000-0000-0000-000000000001","export_head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","summary":"Update A","reviewed_document_ids":["DOC-A"],"unreviewed_document_ids":[],"open_questions_file":null}"#
    }
    fn run(
        changes: serde_json::Value,
        files: HashMap<String, Vec<u8>>,
    ) -> Result<ImportPlan, ImportError> {
        run_with_result(result(), changes, files)
    }
    fn run_with_result(
        result_bytes: &[u8],
        changes: serde_json::Value,
        files: HashMap<String, Vec<u8>>,
    ) -> Result<ImportPlan, ImportError> {
        let current = vec![CurrentDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported_content = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported_catalog = HashMap::from([("DOC-A".into(), "docs/a.md".into())]);
        plan(
            &bundle(),
            result_bytes,
            &serde_json::to_vec(&changes).unwrap(),
            &files,
            &current,
            &exported_content,
            &exported_catalog,
        )
    }
    fn changes(path: &str) -> serde_json::Value {
        serde_json::json!({"operations":[{"action":"update","path":path,"document_id":"DOC-A","expected_export_sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","content_path":"files/docs/a.md","reason":"Clarify flow"}]})
    }
    #[test]
    fn plans_update_and_rejects_unlisted_file() {
        let mut files = HashMap::new();
        files.insert(
            "files/docs/a.md".into(),
            markdown("DOC-A", "Changed").into_bytes(),
        );
        assert_eq!(
            run(changes("docs/a.md"), files.clone())
                .unwrap()
                .actions
                .len(),
            1
        );
        files.insert("files/docs/surprise.md".into(), b"surprise".to_vec());
        assert!(matches!(
            run(changes("docs/a.md"), files),
            Err(ImportError::ExtraFile(_))
        ));
    }

    #[test]
    fn rejects_import_result_file_and_byte_quota_overruns() {
        let oversized = HashMap::from([(
            "files/docs/large.md".into(),
            vec![b'x'; MAX_RESULT_BYTES + 1],
        )]);
        assert_eq!(
            run(serde_json::json!({"operations": []}), oversized).unwrap_err(),
            ImportError::TooLarge
        );

        let oversized_document =
            HashMap::from([("files/docs/a.md".into(), vec![b'x'; MAX_MARKDOWN_BYTES + 1])]);
        assert_eq!(
            run(changes("docs/a.md"), oversized_document).unwrap_err(),
            ImportError::TooLarge
        );

        let too_many_files = (0..=MAX_RESULT_FILES)
            .map(|index| (format!("files/docs/{index}.md"), Vec::new()))
            .collect();
        assert_eq!(
            run(serde_json::json!({"operations": []}), too_many_files).unwrap_err(),
            ImportError::TooLarge
        );
    }

    #[test]
    fn rejects_unknown_result_and_operation_schema_fields() {
        let mut result_with_extra = serde_json::json!(
            {"schema_version":"1.0","bundle_id":"00000000-0000-0000-0000-000000000001","export_head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","summary":"Update A","reviewed_document_ids":["DOC-A"],"unreviewed_document_ids":[],"open_questions_file":null,"ignored":true}
        );
        let result_bytes = serde_json::to_vec(&result_with_extra).unwrap();
        assert_eq!(
            run_with_result(
                &result_bytes,
                serde_json::json!({"operations":[]}),
                HashMap::new()
            )
            .unwrap_err(),
            ImportError::InvalidChanges
        );

        result_with_extra.as_object_mut().unwrap().remove("ignored");
        let result_bytes = serde_json::to_vec(&result_with_extra).unwrap();
        let mut update_with_extra = changes("docs/a.md");
        update_with_extra["operations"][0]["document_id_typo"] = serde_json::json!("DOC-A");
        assert_eq!(
            run_with_result(&result_bytes, update_with_extra, HashMap::new()).unwrap_err(),
            ImportError::InvalidChanges
        );
    }

    #[test]
    fn requires_a_nonempty_bounded_result_summary() {
        let mut manifest: serde_json::Value = serde_json::from_slice(result()).unwrap();
        let overlong_summary = "x".repeat(10_001);
        for summary in ["", " \n\t", overlong_summary.as_str()] {
            manifest["summary"] = serde_json::Value::String(summary.into());
            let result_bytes = serde_json::to_vec(&manifest).unwrap();
            assert_eq!(
                run_with_result(
                    &result_bytes,
                    serde_json::json!({"operations": []}),
                    HashMap::new()
                )
                .unwrap_err(),
                ImportError::InvalidChanges
            );
        }
        manifest["summary"] = serde_json::Value::String("A meaningful change".into());
        let result_bytes = serde_json::to_vec(&manifest).unwrap();
        assert!(
            run_with_result(
                &result_bytes,
                serde_json::json!({"operations": []}),
                HashMap::new()
            )
            .is_ok()
        );
    }

    #[test]
    fn accepts_only_complete_valid_catalog_reorders() {
        let valid = serde_json::json!({
            "operations": [{
                "action": "reorder_catalog",
                "document_ids": ["DOC-A"],
                "reason": "Keep the requested reading sequence"
            }]
        });
        assert!(matches!(
            run(valid, HashMap::new()).unwrap().actions.as_slice(),
            [PlannedAction::ReorderCatalog { document_ids }] if document_ids == &["DOC-A"]
        ));
        for document_ids in [
            serde_json::json!(["DOC-MISSING"]),
            serde_json::json!(["DOC-A", "DOC-A"]),
            serde_json::json!(["doc-a"]),
        ] {
            let invalid = serde_json::json!({
                "operations": [{
                    "action": "reorder_catalog",
                    "document_ids": document_ids,
                    "reason": "Keep the requested reading sequence"
                }]
            });
            assert_eq!(
                run(invalid, HashMap::new()).unwrap_err(),
                ImportError::InvalidChanges
            );
        }
    }

    #[test]
    fn catalog_reorder_tracks_documents_created_by_the_same_result() {
        let new_document = markdown("DOC-B", "B");
        let files = HashMap::from([("files/docs/b.md".into(), new_document.clone().into_bytes())]);
        let create_and_order = serde_json::json!({
            "operations": [
                {
                    "action": "create",
                    "path": "docs/b.md",
                    "document_id": "DOC-B",
                    "expected_export_sha256": null,
                    "content_path": "files/docs/b.md",
                    "reason": "Add the related section"
                },
                {
                    "action": "reorder_catalog",
                    "document_ids": ["DOC-B", "DOC-A"],
                    "reason": "Place the new section before access rules"
                }
            ]
        });
        assert!(matches!(
            run(create_and_order, files.clone()).unwrap().actions.as_slice(),
            [
                PlannedAction::Create { document_id, .. },
                PlannedAction::ReorderCatalog { document_ids }
            ] if document_id == "DOC-B" && document_ids == &["DOC-B", "DOC-A"]
        ));

        let incomplete_order = serde_json::json!({
            "operations": [
                {
                    "action": "create",
                    "path": "docs/b.md",
                    "document_id": "DOC-B",
                    "expected_export_sha256": null,
                    "content_path": "files/docs/b.md",
                    "reason": "Add the related section"
                },
                {
                    "action": "reorder_catalog",
                    "document_ids": ["DOC-A"],
                    "reason": "Place the new section before access rules"
                }
            ]
        });
        assert_eq!(
            run(incomplete_order, files).unwrap_err(),
            ImportError::InvalidChanges
        );
    }

    #[test]
    fn rejects_colliding_rename_sources_and_destinations() {
        let current = vec![
            CurrentDocument {
                document_id: "DOC-A".into(),
                path: "docs/a.md".into(),
                sha256: "d".repeat(64),
                markdown: markdown("DOC-A", "A"),
            },
            CurrentDocument {
                document_id: "DOC-B".into(),
                path: "docs/b.md".into(),
                sha256: "e".repeat(64),
                markdown: markdown("DOC-B", "B"),
            },
        ];
        let mut manifest = bundle();
        manifest.files.push(BundleFile {
            document_id: "DOC-B".into(),
            repository_path: "docs/b.md".into(),
            baseline_path: "baseline/docs/b.md".into(),
            proposal_path: "proposal/proposed-docs/b.md".into(),
            baseline_sha256: "f".repeat(64),
            proposal_sha256: "e".repeat(64),
        });
        let exported = vec![
            ExportedDocument {
                document_id: "DOC-A".into(),
                path: "docs/a.md".into(),
                sha256: "d".repeat(64),
                markdown: markdown("DOC-A", "A"),
            },
            ExportedDocument {
                document_id: "DOC-B".into(),
                path: "docs/b.md".into(),
                sha256: "e".repeat(64),
                markdown: markdown("DOC-B", "B"),
            },
        ];
        let result = serde_json::json!({
            "schema_version":"1.0", "bundle_id":manifest.bundle_id,
            "export_head_sha":manifest.export_head_sha, "summary":"Rename documents",
            "reviewed_document_ids":["DOC-A", "DOC-B"], "unreviewed_document_ids":[],
            "open_questions_file":null
        });
        let operations = serde_json::json!({"operations":[
            {"action":"rename", "from_path":"docs/a.md", "path":"docs/c.md", "document_id":"DOC-A", "expected_export_sha256":"d".repeat(64), "content_path":"files/docs/a.md", "reason":"Move A"},
            {"action":"rename", "from_path":"docs/c.md", "path":"docs/b.md", "document_id":"DOC-B", "expected_export_sha256":"e".repeat(64), "content_path":"files/docs/b.md", "reason":"Move B"}
        ]});
        let files = HashMap::from([
            (
                "files/docs/a.md".into(),
                markdown("DOC-A", "A").into_bytes(),
            ),
            (
                "files/docs/b.md".into(),
                markdown("DOC-B", "B").into_bytes(),
            ),
        ]);
        assert_eq!(
            plan(
                &manifest,
                &serde_json::to_vec(&result).unwrap(),
                &serde_json::to_vec(&operations).unwrap(),
                &files,
                &current,
                &exported,
                &HashMap::from([
                    ("DOC-A".into(), "docs/a.md".into()),
                    ("DOC-B".into(), "docs/b.md".into()),
                ]),
            )
            .unwrap_err(),
            ImportError::InvalidChanges
        );
    }

    #[test]
    fn rejects_duplicate_live_or_exported_snapshot_identities() {
        let current = vec![
            CurrentDocument {
                document_id: "DOC-A".into(),
                path: "docs/a.md".into(),
                sha256: "d".repeat(64),
                markdown: markdown("DOC-A", "A"),
            },
            CurrentDocument {
                document_id: "DOC-A".into(),
                path: "docs/duplicate.md".into(),
                sha256: "e".repeat(64),
                markdown: markdown("DOC-A", "Duplicate"),
            },
        ];
        let exported = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        assert_eq!(
            plan(
                &bundle(),
                result(),
                br#"{"operations":[]}"#,
                &HashMap::new(),
                &current,
                &exported,
                &HashMap::from([("DOC-A".into(), "docs/a.md".into())]),
            )
            .unwrap_err(),
            ImportError::InvalidIdentity
        );

        let current = vec![current[0].clone()];
        let mut duplicate_exported = exported.clone();
        duplicate_exported.push(ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/another.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        });
        assert_eq!(
            plan(
                &bundle(),
                result(),
                br#"{"operations":[]}"#,
                &HashMap::new(),
                &current,
                &duplicate_exported,
                &HashMap::from([("DOC-A".into(), "docs/a.md".into())]),
            )
            .unwrap_err(),
            ImportError::InvalidIdentity
        );
    }

    #[test]
    fn requires_reviewed_and_unreviewed_ids_to_partition_exported_documents() {
        let current = vec![CurrentDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported_content = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported_catalog = HashMap::from([("DOC-A".into(), "docs/a.md".into())]);
        let mut manifest: serde_json::Value = serde_json::from_slice(result()).unwrap();
        manifest["reviewed_document_ids"] = serde_json::json!([]);
        assert_eq!(
            plan(
                &bundle(),
                &serde_json::to_vec(&manifest).unwrap(),
                br#"{"operations":[]}"#,
                &HashMap::new(),
                &current,
                &exported_content,
                &exported_catalog,
            )
            .unwrap_err(),
            ImportError::InvalidIdentity
        );
    }
    #[test]
    fn validates_open_questions_as_pending_import_suggestions() {
        let result = br#"{"schema_version":"1.0","bundle_id":"00000000-0000-0000-0000-000000000001","export_head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","summary":"Review questions","reviewed_document_ids":["DOC-A"],"unreviewed_document_ids":[],"open_questions_file":"open-questions.json"}"#;
        let questions = serde_json::json!({
            "schema_version":"1.0",
            "proposal_id":Uuid::from_u128(4),
            "export_head_sha":"b".repeat(64),
            "questions":[{"id":"q-1","text":"Should access expire?","state":"PROPOSED","blocking":true,"proposed_answer":"After 24 hours.","source":"IMPORTED","status_label":"Imported — requires product review"}]
        });
        let files = HashMap::from([(
            "open-questions.json".into(),
            serde_json::to_vec(&questions).unwrap(),
        )]);
        let current = vec![CurrentDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let valid_plan = plan(
            &bundle(),
            result,
            br#"{"operations":[]}"#,
            &files,
            &current,
            &exported,
            &HashMap::from([("DOC-A".into(), "docs/a.md".into())]),
        )
        .unwrap();
        assert_eq!(
            valid_plan.imported_questions,
            vec![ImportedQuestion {
                id: "q-1".into(),
                kind: "QUESTION".into(),
                text: "Should access expire?".into(),
                blocking: true,
                proposed_answer: Some("After 24 hours.".into())
            }]
        );
        let invalid = serde_json::json!({"schema_version":"1.0","proposal_id":Uuid::from_u128(4),"export_head_sha":"b".repeat(64),"questions":[{"id":"q-1","text":"Question?","state":"DECIDED","blocking":false,"proposed_answer":"Answer."}]});
        let files = HashMap::from([(
            "open-questions.json".into(),
            serde_json::to_vec(&invalid).unwrap(),
        )]);
        assert!(matches!(
            plan(
                &bundle(),
                result,
                br#"{"operations":[]}"#,
                &files,
                &current,
                &exported,
                &HashMap::from([("DOC-A".into(), "docs/a.md".into())])
            ),
            Err(ImportError::InvalidDocument(_))
        ));
    }
    #[test]
    fn parses_decision_markdown_as_pending_product_suggestions() {
        let question_id = Uuid::from_u128(9);
        let decisions = format!(
            "# Product decisions\n\n## {question_id}\n\nShould access expire?\n\n**Blocking:** false\n\n**Decision:** After 24 hours.\n"
        );
        let files = HashMap::from([
            (
                "files/docs/a.md".into(),
                markdown("DOC-A", "Changed").into_bytes(),
            ),
            ("decisions.md".into(), decisions.into_bytes()),
        ]);
        let plan = run(changes("docs/a.md"), files).unwrap();
        assert_eq!(
            plan.imported_questions,
            vec![ImportedQuestion {
                id: format!("decision:{question_id}"),
                kind: "DECISION".into(),
                text: "Should access expire?".into(),
                blocking: false,
                proposed_answer: Some("After 24 hours.".into()),
            }]
        );
        let malformed = HashMap::from([
            (
                "files/docs/a.md".into(),
                markdown("DOC-A", "Changed").into_bytes(),
            ),
            (
                "decisions.md".into(),
                format!("## {question_id}\n\nMissing decision marker.").into_bytes(),
            ),
        ]);
        assert!(matches!(
            run(changes("docs/a.md"), malformed),
            Err(ImportError::InvalidDocument(_))
        ));
    }
    #[test]
    fn rejects_traversal_and_conflicts_with_current_changes() {
        let files = HashMap::from([(
            "files/docs/a.md".into(),
            markdown("DOC-A", "Changed").into_bytes(),
        )]);
        assert!(matches!(
            run(changes("docs/../secret.md"), files.clone()),
            Err(ImportError::InvalidPath)
        ));
        let changed = vec![CurrentDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "e".repeat(64),
            markdown: markdown("DOC-A", "Newer"),
        }];
        let exported_content = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: "d".repeat(64),
            markdown: markdown("DOC-A", "A"),
        }];
        let exported_catalog = HashMap::from([("DOC-A".into(), "docs/a.md".into())]);
        assert!(matches!(
            plan(
                &bundle(),
                result(),
                &serde_json::to_vec(&changes("docs/a.md")).unwrap(),
                &files,
                &changed,
                &exported_content,
                &exported_catalog
            ),
            Err(ImportError::Conflict(_))
        ));
    }

    #[test]
    fn rejects_duplicate_action_identities_and_case_insensitive_destinations() {
        let files = HashMap::from([(
            "files/docs/a.md".into(),
            markdown("DOC-A", "Changed").into_bytes(),
        )]);
        let duplicate_id = serde_json::json!({
            "operations": [
                {
                    "action": "update",
                    "path": "docs/a.md",
                    "document_id": "DOC-A",
                    "expected_export_sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                    "content_path": "files/docs/a.md",
                    "reason": "Update the document"
                },
                {
                    "action": "delete",
                    "path": "docs/a.md",
                    "document_id": "DOC-A",
                    "expected_export_sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                    "reason": "Remove the document"
                }
            ]
        });
        assert_eq!(
            run(duplicate_id, files).unwrap_err(),
            ImportError::InvalidPath
        );

        let case_collision = serde_json::json!({
            "operations": [
                {
                    "action": "create",
                    "path": "docs/new-section.md",
                    "document_id": "DOC-B",
                    "expected_export_sha256": null,
                    "content_path": "files/docs/b.md",
                    "reason": "Add a new section"
                },
                {
                    "action": "create",
                    "path": "docs/NEW-SECTION.md",
                    "document_id": "DOC-C",
                    "expected_export_sha256": null,
                    "content_path": "files/docs/c.md",
                    "reason": "Add another section"
                }
            ]
        });
        let files = HashMap::from([
            (
                "files/docs/b.md".into(),
                markdown("DOC-B", "B").into_bytes(),
            ),
            (
                "files/docs/c.md".into(),
                markdown("DOC-C", "C").into_bytes(),
            ),
        ]);
        assert_eq!(
            run(case_collision, files).unwrap_err(),
            ImportError::InvalidPath
        );
    }

    #[test]
    fn merges_disjoint_line_edits_but_reports_overlapping_edits() {
        let base = "a\nb\nc\n";
        let ours = "a\nB\nc\n";
        let theirs = "a\nb\nC\n";
        assert_eq!(three_way_merge(base, ours, theirs).unwrap(), "a\nB\nC\n");
        assert!(three_way_merge(base, "a\nB\nc\n", "a\nOther\nc\n").is_none());
    }

    #[test]
    fn plan_merges_stale_ai_edit_with_disjoint_live_edit() {
        let exported_markdown = format!("{}\nfirst line\nsecond line\n", markdown("DOC-A", "A"));
        let current_markdown = exported_markdown.replacen("first line", "user's note", 1);
        let proposed_markdown = exported_markdown.replacen("second line", "AI's note", 1);
        let exported = vec![ExportedDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: format!("{:x}", Sha256::digest(exported_markdown.as_bytes())),
            markdown: exported_markdown,
        }];
        let current = vec![CurrentDocument {
            document_id: "DOC-A".into(),
            path: "docs/a.md".into(),
            sha256: format!("{:x}", Sha256::digest(current_markdown.as_bytes())),
            markdown: current_markdown,
        }];
        let files = HashMap::from([("files/docs/a.md".into(), proposed_markdown.into_bytes())]);
        let mut manifest = bundle();
        manifest.files[0].proposal_sha256 = exported[0].sha256.clone();
        let mut change = changes("docs/a.md");
        change["operations"][0]["expected_export_sha256"] =
            serde_json::Value::String(exported[0].sha256.clone());
        let planned = plan(
            &manifest,
            result(),
            &serde_json::to_vec(&change).unwrap(),
            &files,
            &current,
            &exported,
            &HashMap::from([("DOC-A".into(), "docs/a.md".into())]),
        )
        .unwrap();
        assert!(matches!(
            &planned.actions[..],
            [PlannedAction::Update { markdown, .. }]
                if markdown.contains("user's note") && markdown.contains("AI's note")
        ));
    }

    #[test]
    fn three_way_merge_preserves_unrelated_final_newline_changes() {
        let base = "a\nb\nc\n";
        assert_eq!(
            three_way_merge(base, "a\nB\nc", "a\nb\nC\n").unwrap(),
            "a\nB\nC"
        );
        assert_eq!(
            three_way_merge(base, "a\nB\nc\n", "a\nb\nC").unwrap(),
            "a\nB\nC"
        );
    }
}
