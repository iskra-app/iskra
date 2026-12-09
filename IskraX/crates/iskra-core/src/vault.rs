//! Confidential incremental Vault pages and an authenticated projection merge.
//! Inputs are history projections accepted by the messaging engine. Archive
//! data is not an authority for joining chats or creating message events.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::accounts::{
    Digest, digest, random,
    recovery::{ArchiveReader, ArchiveSegment, MAX_KIT_BYTES},
};

const FORMAT: u8 = 1;
const MAX_PAGE: usize = 1024 * 1024;
const MAX_SEGMENTS_PER_PAGE: usize = 2048;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub revision: u64,
    pub hash: Digest,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MessageSnapshot {
    pub id: Digest,
    /// The revision comes from the authenticated history, never from a timestamp.
    pub revision: u64,
    pub value: SnapshotValue,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SnapshotValue {
    Text(String),
    Deleted,
    ViewOnce,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Page {
    format: u8,
    revision: u64,
    parent: Option<Head>,
    segments: Vec<Digest>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "object", rename_all = "snake_case", deny_unknown_fields)]
enum Object {
    Page(Page),
    Segment { records: Vec<MessageSnapshot> },
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum VaultError {
    #[error("the Vault page is invalid or too large")]
    Format,
    #[error("the Vault object could not be authenticated")]
    Authentication,
    #[error("the Vault head does not match the trusted checkpoint")]
    Checkpoint,
    #[error("history has conflicting values at the same revision")]
    Conflict,
}

/// Blob stores use only SHA-256 addresses of sealed objects. Selection accepts
/// the first copy whose exact bytes match its authenticated address.
pub trait Mirror {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>>;
}

pub struct Vault {
    account: Digest,
    key: Zeroizing<Digest>,
}

pub struct PageExport {
    pub head: Head,
    pub objects: Vec<(Digest, Vec<u8>)>,
}

#[derive(Default)]
pub struct Archive {
    messages: BTreeMap<Digest, MessageSnapshot>,
    pub missing: BTreeSet<Digest>,
}

impl Vault {
    pub fn new(account: Digest, key: Digest) -> Self {
        Self {
            account,
            key: Zeroizing::new(key),
        }
    }

    fn seal(&self, object: &Object) -> Result<(Digest, Vec<u8>), VaultError> {
        let plaintext = Zeroizing::new(serde_json::to_vec(object).map_err(|_| VaultError::Format)?);
        if plaintext.len() > MAX_PAGE {
            return Err(VaultError::Format);
        }
        let sealed = ArchiveSegment::seal(
            self.account,
            &self.key,
            random().map_err(|_| VaultError::Authentication)?,
            &plaintext,
        )
        .map_err(|_| VaultError::Authentication)?;
        let bytes = serde_json::to_vec(&sealed).map_err(|_| VaultError::Format)?;
        Ok((digest(&bytes), bytes))
    }

    pub fn append(
        &self,
        parent: Option<Head>,
        batches: Vec<Vec<MessageSnapshot>>,
    ) -> Result<PageExport, VaultError> {
        let mut objects = Vec::new();
        let head = self.append_to(parent, batches, |hash, bytes| {
            objects.push((hash, bytes));
            Ok::<(), VaultError>(())
        })?;
        Ok(PageExport { head, objects })
    }

    /// Seal one segment at a time, then the page that refers to them. The
    /// caller commits the objects and returned head as one durable change.
    pub fn append_to<E: From<VaultError>>(
        &self,
        parent: Option<Head>,
        batches: impl IntoIterator<Item = Vec<MessageSnapshot>>,
        mut store: impl FnMut(Digest, Vec<u8>) -> Result<(), E>,
    ) -> Result<Head, E> {
        if parent.is_some_and(|head| head.revision == 0) {
            return Err(VaultError::Checkpoint.into());
        }
        let revision = parent
            .map_or(Some(1), |p| p.revision.checked_add(1))
            .ok_or(VaultError::Format)?;
        let mut segments = Vec::new();
        for (index, mut records) in batches.into_iter().enumerate() {
            if index >= MAX_SEGMENTS_PER_PAGE {
                return Err(VaultError::Format.into());
            }
            records.retain(|record| record.value != SnapshotValue::ViewOnce);
            if !records.is_empty() {
                let (hash, bytes) = self.seal(&Object::Segment { records })?;
                store(hash, bytes)?;
                segments.push(hash);
            }
        }
        let page = Object::Page(Page {
            format: FORMAT,
            revision,
            parent,
            segments,
        });
        let (hash, bytes) = self.seal(&page)?;
        store(hash, bytes)?;
        Ok(Head { revision, hash })
    }

    /// The advertised head needs an external trust decision. A copy of the
    /// same digest on another mirror does not make an older page current.
    pub fn restore(
        &self,
        advertised: Head,
        trusted: Head,
        mirrors: &[&dyn Mirror],
    ) -> Result<Archive, VaultError> {
        self.restore_extending(advertised, trusted, None, mirrors)
    }

    /// Require the new exact head to descend from the separately stored local
    /// floor. Missing pages above that floor cannot prove ancestry.
    pub fn restore_extending(
        &self,
        advertised: Head,
        trusted: Head,
        floor: Option<Head>,
        mirrors: &[&dyn Mirror],
    ) -> Result<Archive, VaultError> {
        ArchiveReader::for_account(self.account, *self.key)
            .restore_vault(advertised, trusted, floor, mirrors)
    }
}

impl ArchiveReader {
    fn load_vault_object(
        &self,
        hash: &Digest,
        mirrors: &[&dyn Mirror],
    ) -> Result<Option<Object>, VaultError> {
        let Some(bytes) = mirrors
            .iter()
            .filter_map(|mirror| mirror.get(hash, MAX_KIT_BYTES))
            .find(|bytes| bytes.len() <= MAX_KIT_BYTES && digest(bytes) == *hash)
        else {
            return Ok(None);
        };
        let sealed: ArchiveSegment =
            serde_json::from_slice(&bytes).map_err(|_| VaultError::Format)?;
        let plaintext = self
            .read_segment(&sealed)
            .map_err(|_| VaultError::Authentication)?;
        if plaintext.len() > MAX_PAGE {
            return Err(VaultError::Format);
        }
        Ok(Some(
            serde_json::from_slice(&plaintext).map_err(|_| VaultError::Format)?,
        ))
    }

    /// Recover verified history without disclosing the Vault key or authorizing a device.
    pub fn restore_vault(
        &self,
        advertised: Head,
        trusted: Head,
        floor: Option<Head>,
        mirrors: &[&dyn Mirror],
    ) -> Result<Archive, VaultError> {
        if advertised != trusted
            || trusted.revision == 0
            || floor.is_some_and(|prior| prior.revision == 0 || prior.revision > trusted.revision)
        {
            return Err(VaultError::Checkpoint);
        }
        let mut archive = Archive::default();
        let mut head = Some(trusted);
        let mut complete_prefix = true;
        let mut floor_pending = floor;
        while let Some(current) = head {
            if let Some(prior) = floor_pending
                && current.revision == prior.revision
            {
                if current != prior {
                    return Err(VaultError::Checkpoint);
                }
                floor_pending = None;
            }
            let Some(object) = self.load_vault_object(&current.hash, mirrors)? else {
                archive.missing.insert(current.hash);
                break;
            };
            let Object::Page(page) = object else {
                return Err(VaultError::Format);
            };
            if page.format != FORMAT
                || page.revision != current.revision
                || page.segments.len() > MAX_SEGMENTS_PER_PAGE
            {
                return Err(VaultError::Format);
            }
            match page.parent {
                Some(parent) if parent.revision > 0 && parent.revision == current.revision - 1 => {}
                None if current.revision == 1 => {}
                _ => return Err(VaultError::Checkpoint),
            }
            let mut records_in_page = Vec::new();
            for hash in page.segments {
                match self.load_vault_object(&hash, mirrors)? {
                    Some(Object::Segment { records }) if complete_prefix => {
                        records_in_page.push(records)
                    }
                    Some(Object::Segment { .. }) => {}
                    Some(Object::Page(_)) => return Err(VaultError::Format),
                    None => {
                        archive.missing.insert(hash);
                        complete_prefix = false;
                    }
                }
            }
            // A missing newer segment could contain a tombstone. Return the
            // coverage gap without exposing any possibly superseded history.
            if complete_prefix {
                for records in records_in_page {
                    archive.merge(records)?;
                }
            }
            head = page.parent;
        }
        if floor_pending.is_some() {
            return Err(VaultError::Checkpoint);
        }
        Ok(archive)
    }
}

impl Archive {
    pub fn merge(&mut self, incoming: Vec<MessageSnapshot>) -> Result<(), VaultError> {
        let mut candidate = BTreeMap::<Digest, MessageSnapshot>::new();
        for record in incoming {
            if record.value == SnapshotValue::ViewOnce {
                continue;
            }
            if let Some(old) = candidate
                .get(&record.id)
                .or_else(|| self.messages.get(&record.id))
            {
                match (&old.value, &record.value) {
                    (SnapshotValue::Deleted, SnapshotValue::Text(_)) => continue,
                    (SnapshotValue::Text(_), SnapshotValue::Deleted) => {}
                    _ if record.revision < old.revision || record == *old => continue,
                    _ if record.revision == old.revision => return Err(VaultError::Conflict),
                    _ => {}
                }
            }
            candidate.insert(record.id, record);
        }
        self.messages.extend(candidate);
        Ok(())
    }

    pub fn records(&self) -> impl Iterator<Item = &MessageSnapshot> {
        self.messages.values()
    }

    pub fn export_json(&self) -> Result<Vec<u8>, VaultError> {
        let mut output = Vec::new();
        self.write_json(&mut output)?;
        Ok(output)
    }

    pub fn write_json(&self, output: impl io::Write) -> Result<(), VaultError> {
        #[derive(Serialize)]
        struct Export<'a> {
            format: u8,
            missing: &'a BTreeSet<Digest>,
            messages: Vec<&'a MessageSnapshot>,
        }
        serde_json::to_writer(
            output,
            &Export {
                format: FORMAT,
                missing: &self.missing,
                messages: self.records().collect(),
            },
        )
        .map_err(|_| VaultError::Format)
    }

    pub fn export_html(&self) -> String {
        VaultHtml(self).to_string()
    }

    pub fn write_html(&self, mut output: impl io::Write) -> io::Result<()> {
        write!(output, "{}", VaultHtml(self))
    }
}

struct VaultHtml<'a>(&'a Archive);

impl fmt::Display for VaultHtml<'_> {
    fn fmt(&self, html: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write;

        html.write_str(
            "<!doctype html><meta charset=\"utf-8\">\
             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; base-uri 'none'\">\
             <title>Iskra Vault</title>",
        )?;
        if !self.0.missing.is_empty() {
            write!(
                html,
                "<p>Archive incomplete. Missing encrypted objects: {}.</p>",
                self.0.missing.len()
            )?;
        }
        html.write_str("<ul>")?;
        for message in self.0.records() {
            if let SnapshotValue::Text(text) = &message.value {
                html.write_str("<li>")?;
                for character in text.chars() {
                    match character {
                        '&' => html.write_str("&amp;"),
                        '<' => html.write_str("&lt;"),
                        '>' => html.write_str("&gt;"),
                        '"' => html.write_str("&quot;"),
                        '\'' => html.write_str("&#39;"),
                        other => html.write_char(other),
                    }?;
                }
                html.write_str("</li>")?;
            }
        }
        html.write_str("</ul>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Mirror for BTreeMap<Digest, Vec<u8>> {
        fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
            self.get(hash).filter(|bytes| bytes.len() <= limit).cloned()
        }
    }

    fn record(id: u8, value: SnapshotValue) -> MessageSnapshot {
        MessageSnapshot {
            id: [id; 32],
            revision: 1,
            value,
        }
    }

    #[test]
    fn mirrors_fill_gaps_without_resurrecting_deleted_or_archiving_view_once() {
        let archive = Vault::new([1; 32], [2; 32]);
        let first = archive
            .append(
                None,
                vec![vec![
                    record(3, SnapshotValue::Text("earlier".into())),
                    record(4, SnapshotValue::ViewOnce),
                ]],
            )
            .unwrap();
        let second = archive
            .append(
                Some(first.head),
                vec![vec![
                    record(3, SnapshotValue::Deleted),
                    record(5, SnapshotValue::Text("<script>bad()</script>".into())),
                ]],
            )
            .unwrap();
        let backup: BTreeMap<_, _> = first.objects.into_iter().collect();
        let mut primary: BTreeMap<_, _> = second.objects.into_iter().collect();
        primary.insert(first.head.hash, vec![0; 32]);
        assert!(matches!(
            archive.restore(first.head, second.head, &[&primary, &backup]),
            Err(VaultError::Checkpoint)
        ));
        let partial = archive
            .restore(second.head, second.head, &[&primary])
            .unwrap();
        assert_eq!(partial.missing.len(), 1);
        assert!(
            partial
                .export_html()
                .contains("Missing encrypted objects: 1.")
        );
        let recovered = archive
            .restore(second.head, second.head, &[&primary, &backup])
            .unwrap();
        assert!(recovered.missing.is_empty());
        assert_eq!(recovered.records().count(), 2);
        assert_eq!(
            recovered.records().next().unwrap().value,
            SnapshotValue::Deleted
        );
        let html = recovered.export_html();
        assert!(!html.contains("Archive incomplete"));
        assert!(html.contains("default-src 'none'"));
        assert!(html.contains("&lt;script&gt;bad()&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        assert!(
            !String::from_utf8(recovered.export_json().unwrap())
                .unwrap()
                .contains("earlier")
        );
    }
}
