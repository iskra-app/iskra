use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom, Write},
};

use iskra_x_core::{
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

pub(super) fn write_header(mut output: impl Write, head: Head, count: u64) -> io::Result<u64> {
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

pub(super) fn write_entry(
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

/// Portable encrypted Vault package. Both the index and the blob data stay on disk.
pub struct VaultFile<R> {
    source: RefCell<R>,
    advertised: Head,
    count: u64,
    data_start: u64,
    file_end: u64,
}

impl<R: Read + Seek> VaultFile<R> {
    pub fn open(mut source: R) -> io::Result<Self> {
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
        if advertised.revision == 0 || count == 0 || count > file_end / (ENTRY_BYTES + 1) {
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
