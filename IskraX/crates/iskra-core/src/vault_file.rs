use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom, Write},
};

use crate::{
    accounts::{Digest, recovery::MAX_KIT_BYTES},
    vault::{Head, Mirror},
};

const MAGIC: [u8; 8] = *b"ISKRVLT1";
const HEADER_BYTES: u64 = 56;
const ENTRY_BYTES: u64 = 44;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid encrypted Vault file")
}

fn read<const N: usize>(source: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buffer = [0; N];
    source.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// Write the portable file header and return the first object's offset.
pub fn write_header(mut output: impl Write, head: Head, count: u64) -> io::Result<u64> {
    let start = count
        .checked_mul(ENTRY_BYTES)
        .and_then(|index| HEADER_BYTES.checked_add(index))
        .ok_or_else(invalid)?;
    output.write_all(&MAGIC)?;
    output.write_all(&head.revision.to_be_bytes())?;
    output.write_all(&head.hash)?;
    output.write_all(&count.to_be_bytes())?;
    Ok(start)
}

/// Write one index entry and return the next object's offset.
pub fn write_entry(
    mut output: impl Write,
    hash: Digest,
    offset: u64,
    length: u32,
) -> io::Result<u64> {
    if length == 0 || length as usize > MAX_KIT_BYTES {
        return Err(invalid());
    }
    let end = offset.checked_add(u64::from(length)).ok_or_else(invalid)?;
    output.write_all(&hash)?;
    output.write_all(&offset.to_be_bytes())?;
    output.write_all(&length.to_be_bytes())?;
    Ok(end)
}

struct Entry {
    hash: Digest,
    offset: u64,
    length: usize,
}

impl Entry {
    fn read(source: &mut impl Read) -> io::Result<Self> {
        Ok(Self {
            hash: read(source)?,
            offset: u64::from_be_bytes(read(source)?),
            length: u32::from_be_bytes(read(source)?) as usize,
        })
    }
}

/// Portable encrypted Vault package. Index entries and objects are read on demand.
pub struct VaultFile<R> {
    source: RefCell<R>,
    advertised: Head,
    count: u64,
    data_start: u64,
    file_end: u64,
}

impl<R: Read + Seek> VaultFile<R> {
    pub fn open(source: R) -> io::Result<Self> {
        Self::open_with_max_entries(source, u64::MAX)
    }

    pub fn open_with_max_entries(mut source: R, max_entries: u64) -> io::Result<Self> {
        let file_end = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        if read(&mut source)? != MAGIC {
            return Err(invalid());
        }
        let advertised = Head {
            revision: u64::from_be_bytes(read(&mut source)?),
            hash: read(&mut source)?,
        };
        let count = u64::from_be_bytes(read(&mut source)?);
        if advertised.revision == 0
            || count == 0
            || count > max_entries
            || count > file_end / (ENTRY_BYTES + 1)
        {
            return Err(invalid());
        }
        let data_start = HEADER_BYTES + count * ENTRY_BYTES;
        let mut end = data_start;
        let mut previous = None;
        let mut has_head = false;
        for _ in 0..count {
            let entry = Entry::read(&mut source)?;
            if entry.offset != end
                || entry.length == 0
                || entry.length > MAX_KIT_BYTES
                || previous.is_some_and(|last| entry.hash <= last)
            {
                return Err(invalid());
            }
            end = end.checked_add(entry.length as u64).ok_or_else(invalid)?;
            previous = Some(entry.hash);
            has_head |= entry.hash == advertised.hash;
        }
        if !has_head || end != file_end {
            return Err(invalid());
        }
        Ok(Self {
            source: RefCell::new(source),
            advertised,
            count,
            data_start,
            file_end,
        })
    }

    /// The caller must compare this untrusted value with an independent checkpoint.
    pub fn advertised_head(&self) -> Head {
        self.advertised
    }
}

impl<R: Read + Seek> Mirror for VaultFile<R> {
    fn get(&self, hash: &Digest, limit: usize) -> Option<Vec<u8>> {
        use std::cmp::Ordering;

        let mut source = self.source.borrow_mut();
        let mut left = 0;
        let mut right = self.count;
        while left < right {
            let middle = left + (right - left) / 2;
            source
                .seek(SeekFrom::Start(HEADER_BYTES + middle * ENTRY_BYTES))
                .ok()?;
            let entry = Entry::read(&mut *source).ok()?;
            match entry.hash.cmp(hash) {
                Ordering::Less => left = middle + 1,
                Ordering::Greater => right = middle,
                Ordering::Equal => {
                    if entry.length == 0
                        || entry.length > limit.min(MAX_KIT_BYTES)
                        || entry.offset < self.data_start
                        || entry.offset.checked_add(entry.length as u64)? > self.file_end
                    {
                        return None;
                    }
                    source.seek(SeekFrom::Start(entry.offset)).ok()?;
                    let mut bytes = vec![0; entry.length];
                    source.read_exact(&mut bytes).ok()?;
                    return Some(bytes);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::vault::{MessageSnapshot, SnapshotValue, Vault};

    fn two_objects() -> Vec<u8> {
        let mut bytes = Vec::new();
        let head = Head {
            revision: 1,
            hash: [1; 32],
        };
        let start = write_header(&mut bytes, head, 2).unwrap();
        let second = write_entry(&mut bytes, [1; 32], start, 3).unwrap();
        write_entry(&mut bytes, [2; 32], second, 2).unwrap();
        bytes.extend_from_slice(b"abcde");
        bytes
    }

    #[test]
    fn validates_the_index_and_rejects_all_truncated_prefixes() {
        let fixture = two_objects();
        let file = VaultFile::open(Cursor::new(&fixture)).unwrap();
        assert_eq!(file.advertised_head().hash, [1; 32]);
        assert_eq!(file.get(&[1; 32], 3).as_deref(), Some(&b"abc"[..]));
        assert_eq!(file.get(&[2; 32], 2).as_deref(), Some(&b"de"[..]));
        assert!(file.get(&[1; 32], 2).is_none());
        assert!(file.get(&[3; 32], 2).is_none());
        assert!(VaultFile::open_with_max_entries(Cursor::new(&fixture), 2).is_ok());
        assert!(VaultFile::open_with_max_entries(Cursor::new(&fixture), 1).is_err());

        for end in 0..fixture.len() {
            assert!(
                VaultFile::open(Cursor::new(&fixture[..end])).is_err(),
                "{end}"
            );
        }
        let index = HEADER_BYTES as usize;
        let next = index + ENTRY_BYTES as usize;
        let edits = [
            (7, vec![b'2']),
            (8, vec![0; 8]),
            (16, vec![3; 32]),
            (48, u64::MAX.to_be_bytes().to_vec()),
            (index + 32, 0u64.to_be_bytes().to_vec()),
            (index + 40, u32::MAX.to_be_bytes().to_vec()),
            (next, vec![1; 32]),
            (next, vec![0; 32]),
        ];
        for (start, replacement) in edits {
            let mut mutated = fixture.clone();
            mutated[start..start + replacement.len()].copy_from_slice(&replacement);
            assert!(VaultFile::open(Cursor::new(mutated)).is_err(), "{start}");
        }
        let mut extended = fixture;
        extended.push(0);
        assert!(VaultFile::open(Cursor::new(extended)).is_err());
    }

    #[test]
    fn an_encrypted_segment_stays_unreadable_after_any_single_bit_change() {
        let vault = Vault::new([1; 32], [2; 32]);
        let message = MessageSnapshot {
            id: [3; 32],
            revision: 1,
            value: SnapshotValue::Text("Portable Vault fixture".into()),
        };
        let mut page = vault.append(None, vec![vec![message.clone()]]).unwrap();
        page.objects.sort_unstable_by_key(|(hash, _)| *hash);

        let mut bytes = Vec::new();
        let mut offset = write_header(&mut bytes, page.head, page.objects.len() as u64).unwrap();
        let mut segment = None;
        for (hash, object) in &page.objects {
            let end = write_entry(&mut bytes, *hash, offset, object.len() as u32).unwrap();
            if *hash != page.head.hash {
                segment = Some((*hash, offset as usize..end as usize));
            }
            offset = end;
        }
        for (_, object) in &page.objects {
            bytes.extend_from_slice(object);
        }

        let file = VaultFile::open(Cursor::new(&bytes)).unwrap();
        let restored = vault
            .restore(file.advertised_head(), page.head, &[&file])
            .unwrap();
        assert!(restored.missing.is_empty());
        assert!(restored.records().eq([&message]));

        let (segment_hash, segment_range) = segment.unwrap();
        for index in segment_range {
            for bit in 0..u8::BITS {
                bytes[index] ^= 1 << bit;
                let file = VaultFile::open(Cursor::new(&bytes)).unwrap();
                let restored = vault
                    .restore(file.advertised_head(), page.head, &[&file])
                    .unwrap();
                assert!(
                    restored.records().next().is_none(),
                    "byte {index}, bit {bit}"
                );
                assert!(restored.missing.iter().eq([&segment_hash]));
                bytes[index] ^= 1 << bit;
            }
        }
    }
}
