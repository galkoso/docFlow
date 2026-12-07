//! Bounded decoder for the documented AI result ZIP layout.
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use zip::ZipArchive;

const MAX_COMPRESSED: usize = 50 * 1024 * 1024;
const MAX_UNCOMPRESSED: usize = 100 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;
const MAX_RATIO: u64 = 100;

#[derive(Debug, PartialEq, Eq)]
pub enum ArchiveError {
    TooLarge,
    InvalidArchive,
    UnsafeEntry,
    DuplicateEntry,
    UnsupportedEntry,
    CompressionRatio,
    TooManyEntries,
    MissingRequired,
}

#[derive(Debug)]
pub struct ResultArchive {
    pub result_json: Vec<u8>,
    pub changes_json: Vec<u8>,
    pub files: HashMap<String, Vec<u8>>,
    pub archive_sha256: String,
}

pub fn decode(bytes: &[u8]) -> Result<ResultArchive, ArchiveError> {
    if bytes.len() > MAX_COMPRESSED {
        return Err(ArchiveError::TooLarge);
    }
    let archive_sha256 = format!("{:x}", sha2::Sha256::digest(bytes));
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|_| ArchiveError::InvalidArchive)?;
    if archive.is_empty() || archive.len() > MAX_ENTRIES {
        return Err(ArchiveError::TooManyEntries);
    }
    let mut names = HashSet::new();
    let mut files = HashMap::new();
    let mut result_json = None;
    let mut changes_json = None;
    let mut total = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| ArchiveError::InvalidArchive)?;
        let name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| ArchiveError::UnsafeEntry)?
            .to_owned();
        if !safe_name(&name) {
            return Err(ArchiveError::UnsafeEntry);
        }
        let key = name.to_lowercase();
        if !names.insert(key) {
            return Err(ArchiveError::DuplicateEntry);
        }
        if entry.is_dir() {
            continue;
        }
        if entry.encrypted() {
            return Err(ArchiveError::UnsupportedEntry);
        }
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
        {
            return Err(ArchiveError::UnsupportedEntry);
        }
        let declared = usize::try_from(entry.size()).map_err(|_| ArchiveError::TooLarge)?;
        if declared > MAX_UNCOMPRESSED
            || (declared > 0 && entry.compressed_size().saturating_mul(MAX_RATIO) < entry.size())
        {
            return Err(
                if declared > 0 && entry.compressed_size().saturating_mul(MAX_RATIO) < entry.size()
                {
                    ArchiveError::CompressionRatio
                } else {
                    ArchiveError::TooLarge
                },
            );
        }
        let mut content = Vec::with_capacity(declared.min(1024 * 1024));
        let mut limited = (&mut entry).take((MAX_UNCOMPRESSED + 1) as u64);
        limited
            .read_to_end(&mut content)
            .map_err(|_| ArchiveError::InvalidArchive)?;
        if content.len() != declared {
            return Err(ArchiveError::InvalidArchive);
        }
        total = total
            .checked_add(content.len())
            .ok_or(ArchiveError::TooLarge)?;
        if total > MAX_UNCOMPRESSED {
            return Err(ArchiveError::TooLarge);
        }
        match name.as_str() {
            "result.json" => result_json = Some(content),
            "changes.json" => changes_json = Some(content),
            "decisions.md" | "open-questions.json" => {
                files.insert(name, content);
            }
            path if path.starts_with("files/docs/") && path.ends_with(".md") => {
                files.insert(path.into(), content);
            }
            _ => return Err(ArchiveError::UnsupportedEntry),
        }
    }
    Ok(ResultArchive {
        result_json: result_json.ok_or(ArchiveError::MissingRequired)?,
        changes_json: changes_json.ok_or(ArchiveError::MissingRequired)?,
        files,
        archive_sha256,
    })
}

fn safe_name(name: &str) -> bool {
    let path = name.strip_suffix('/').unwrap_or(name);
    if path.is_empty()
        || path.len() > 240
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').count() > 10
        || specspace_domain::RepositoryPath::parse(path.to_owned()).is_err()
    {
        return false;
    }
    path.split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

use sha2::Digest;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in entries {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated)
                        .compression_level(Some(6)),
                )
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }
    #[test]
    fn accepts_exact_layout_and_rejects_traversal_or_unlisted_entries() {
        let bytes = zip(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/a.md", b"hello"),
        ]);
        assert_eq!(decode(&bytes).unwrap().files["files/docs/a.md"], b"hello");
        let unsafe_zip = zip(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/../secret.md", b"oops"),
        ]);
        assert_eq!(decode(&unsafe_zip).unwrap_err(), ArchiveError::UnsafeEntry);
        let extra = zip(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("README", b"extra"),
        ]);
        assert_eq!(decode(&extra).unwrap_err(), ArchiveError::UnsupportedEntry);
    }

    #[test]
    fn rejects_case_insensitive_duplicate_entries() {
        let duplicate = zip(&[
            ("result.json", b"{}"),
            ("RESULT.JSON", b"{}"),
            ("changes.json", b"{}"),
        ]);
        assert_eq!(
            decode(&duplicate).unwrap_err(),
            ArchiveError::DuplicateEntry
        );
    }

    #[test]
    fn rejects_non_nfc_unicode_paths_before_import_planning() {
        let decomposed = "files/docs/cafe\u{301}.md";
        let archive = zip(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            (decomposed, b"content"),
        ]);
        assert_eq!(decode(&archive).unwrap_err(), ArchiveError::UnsafeEntry);
        assert!(!safe_name(decomposed));
        assert!(safe_name("files/docs/café.md"));
    }

    #[test]
    fn rejects_symlink_entries() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in [
            ("result.json", b"{}".as_slice()),
            ("changes.json", b"{}".as_slice()),
        ] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer
            .add_symlink(
                "files/docs/link.md",
                "target.md",
                SimpleFileOptions::default(),
            )
            .unwrap();
        assert_eq!(
            decode(&writer.finish().unwrap().into_inner()).unwrap_err(),
            ArchiveError::UnsupportedEntry
        );
    }

    #[test]
    fn enforces_declared_import_archive_limits_and_path_bounds() {
        let path_at_depth_limit = format!("files/docs/{}.md", "a/".repeat(7) + "b");
        assert!(safe_name(&path_at_depth_limit));
        let path_over_depth_limit = format!("files/docs/{}.md", "a/".repeat(8) + "b");
        assert!(!safe_name(&path_over_depth_limit));
        assert!(safe_name(&format!("files/docs/{}.md", "a".repeat(226))));
        assert!(!safe_name(&format!("files/docs/{}.md", "a".repeat(227))));

        let content = vec![b'x'; 2 * 1024 * 1024];
        let mut oversized_entry = zip_stored(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/large.md", &content),
        ]);
        assert!(oversized_entry.len() <= MAX_COMPRESSED);
        let local = oversized_entry
            .windows(4)
            .position(|window| window == b"PK\x03\x04")
            .unwrap();
        let central = oversized_entry
            .windows(4)
            .position(|window| window == b"PK\x01\x02")
            .unwrap();
        oversized_entry[local + 22..local + 26]
            .copy_from_slice(&((MAX_UNCOMPRESSED + 1) as u32).to_le_bytes());
        oversized_entry[local + 18..local + 22]
            .copy_from_slice(&((MAX_UNCOMPRESSED / 2) as u32).to_le_bytes());
        oversized_entry[central + 20..central + 24]
            .copy_from_slice(&((MAX_UNCOMPRESSED / 2) as u32).to_le_bytes());
        oversized_entry[central + 24..central + 28]
            .copy_from_slice(&((MAX_UNCOMPRESSED + 1) as u32).to_le_bytes());
        assert_eq!(
            decode(&oversized_entry).unwrap_err(),
            ArchiveError::TooLarge
        );

        assert_eq!(
            decode(&vec![0; MAX_COMPRESSED + 1]).unwrap_err(),
            ArchiveError::TooLarge
        );
    }

    fn zip_stored(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in entries {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn rejects_high_compression_ratio_and_excessive_entry_count() {
        let bomb = zip(&[
            ("result.json", b"{}"),
            ("changes.json", b"{}"),
            ("files/docs/a.md", &vec![b'a'; 32 * 1024]),
        ]);
        assert_eq!(decode(&bomb).unwrap_err(), ArchiveError::CompressionRatio);

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for index in 0..=MAX_ENTRIES {
            writer
                .start_file(
                    format!("files/docs/{index}.md"),
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"x").unwrap();
        }
        assert_eq!(
            decode(&writer.finish().unwrap().into_inner()).unwrap_err(),
            ArchiveError::TooManyEntries
        );
    }
}
