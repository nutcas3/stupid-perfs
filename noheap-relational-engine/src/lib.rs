#![no_std]

//! A tiny, caller-backed slotted page for allocation-free key/value rows.
//!
//! The 16 KiB example uses a single page. It supports zero-copy reads and
//! predicate scans; it deliberately does not yet provide SQL or a B-tree.

const MAGIC: [u8; 2] = *b"R1";
const HEADER_SIZE: usize = 6;
const SLOT_SIZE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    ArenaTooSmall,
    ArenaTooLarge,
    Corrupt,
    DuplicateKey,
    Full,
    IndexFull,
}

mod btree;
pub use btree::BTreeIndex;

/// A database page stored entirely inside a caller-provided byte slice.
pub struct Page<'a> {
    bytes: &'a mut [u8],
}

impl<'a> Page<'a> {
    /// Formats `arena` as an empty page.
    pub fn format(arena: &'a mut [u8]) -> Result<Self, Error> {
        Self::check_arena_size(arena.len())?;
        arena.fill(0);
        arena[..2].copy_from_slice(&MAGIC);
        write_u16(arena, 2, 0);
        write_u16(arena, 4, arena.len() as u16);
        Ok(Self { bytes: arena })
    }

    /// Opens and validates a previously formatted page.
    pub fn open(arena: &'a mut [u8]) -> Result<Self, Error> {
        Self::check_arena_size(arena.len())?;
        if arena[..2] != MAGIC {
            return Err(Error::Corrupt);
        }
        let count = read_u16(arena, 2) as usize;
        let free_end = read_u16(arena, 4) as usize;
        let directory_end = HEADER_SIZE + count.saturating_mul(SLOT_SIZE);
        if directory_end > free_end || free_end > arena.len() {
            return Err(Error::Corrupt);
        }

        for i in 0..count {
            let (offset, len) = read_slot(arena, i);
            let end = offset.checked_add(len).ok_or(Error::Corrupt)?;
            if offset < free_end || end > arena.len() || len < 4 {
                return Err(Error::Corrupt);
            }
            let key_len = read_u16(arena, offset) as usize;
            let value_len = read_u16(arena, offset + 2) as usize;
            if key_len
                .checked_add(value_len)
                .and_then(|n| n.checked_add(4))
                != Some(len)
            {
                return Err(Error::Corrupt);
            }
            for j in 0..i {
                let (other_offset, other_len) = read_slot(arena, j);
                let other_end = other_offset.checked_add(other_len).ok_or(Error::Corrupt)?;
                if offset < other_end && other_offset < end {
                    return Err(Error::Corrupt);
                }
            }
        }

        Ok(Self { bytes: arena })
    }

    /// Inserts a unique key and its value. Both are stored in the page.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        if self.get(key)?.is_some() {
            return Err(Error::DuplicateKey);
        }
        let key_len = u16::try_from(key.len()).map_err(|_| Error::Full)?;
        let value_len = u16::try_from(value.len()).map_err(|_| Error::Full)?;
        let record_len = 4usize
            .checked_add(key.len())
            .and_then(|n| n.checked_add(value.len()))
            .ok_or(Error::Full)?;

        let count = read_u16(self.bytes, 2) as usize;
        let directory_end = HEADER_SIZE + (count + 1) * SLOT_SIZE;
        let free_end = read_u16(self.bytes, 4) as usize;
        if directory_end > free_end || record_len > free_end - directory_end {
            return Err(Error::Full);
        }

        let new_offset = free_end - record_len;
        write_u16(self.bytes, new_offset, key_len);
        write_u16(self.bytes, new_offset + 2, value_len);
        let key_start = new_offset + 4;
        self.bytes[key_start..key_start + key.len()].copy_from_slice(key);
        self.bytes[key_start + key.len()..key_start + key.len() + value.len()]
            .copy_from_slice(value);
        write_slot(self.bytes, count, new_offset as u16, record_len as u16);
        write_u16(self.bytes, 2, (count + 1) as u16);
        write_u16(self.bytes, 4, new_offset as u16);
        Ok(())
    }

    /// Returns a borrowed value for `key`, if present.
    pub fn get(&self, key: &[u8]) -> Result<Option<&[u8]>, Error> {
        let count = read_u16(self.bytes, 2) as usize;
        for i in 0..count {
            let (offset, len) = read_slot(self.bytes, i);
            if offset + len > self.bytes.len() || len < 4 {
                return Err(Error::Corrupt);
            }
            let key_len = read_u16(self.bytes, offset) as usize;
            let value_len = read_u16(self.bytes, offset + 2) as usize;
            if key_len + value_len + 4 != len {
                return Err(Error::Corrupt);
            }
            let key_start = offset + 4;
            if &self.bytes[key_start..key_start + key_len] == key {
                let value_start = key_start + key_len;
                return Ok(Some(&self.bytes[value_start..value_start + value_len]));
            }
        }
        Ok(None)
    }

    /// Visits rows whose borrowed key/value pair satisfies `predicate`.
    ///
    /// Returns the number of visited rows. Neither closure may retain the
    /// borrowed slices beyond its call.
    pub fn scan_where<P, F>(&self, mut predicate: P, mut visit: F) -> Result<usize, Error>
    where
        P: FnMut(&[u8], &[u8]) -> bool,
        F: FnMut(&[u8], &[u8]),
    {
        let count = read_u16(self.bytes, 2) as usize;
        let mut visited = 0;
        for i in 0..count {
            let (offset, len) = read_slot(self.bytes, i);
            if offset + len > self.bytes.len() || len < 4 {
                return Err(Error::Corrupt);
            }
            let key_len = read_u16(self.bytes, offset) as usize;
            let value_len = read_u16(self.bytes, offset + 2) as usize;
            if key_len + value_len + 4 != len {
                return Err(Error::Corrupt);
            }
            let key_start = offset + 4;
            let key = &self.bytes[key_start..key_start + key_len];
            let value = &self.bytes[key_start + key_len..key_start + key_len + value_len];
            if predicate(key, value) {
                visit(key, value);
                visited += 1;
            }
        }
        Ok(visited)
    }

    pub fn row_count(&self) -> usize {
        read_u16(self.bytes, 2) as usize
    }

    fn check_arena_size(size: usize) -> Result<(), Error> {
        if size < HEADER_SIZE + SLOT_SIZE {
            return Err(Error::ArenaTooSmall);
        }
        if size > u16::MAX as usize {
            return Err(Error::ArenaTooLarge);
        }
        Ok(())
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn read_slot(bytes: &[u8], index: usize) -> (usize, usize) {
    let offset = HEADER_SIZE + index * SLOT_SIZE;
    (
        read_u16(bytes, offset) as usize,
        read_u16(bytes, offset + 2) as usize,
    )
}

fn write_slot(bytes: &mut [u8], index: usize, offset: u16, len: u16) {
    let slot = HEADER_SIZE + index * SLOT_SIZE;
    write_u16(bytes, slot, offset);
    write_u16(bytes, slot + 2, len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_lookup_scan_and_reopen_in_16kib() {
        let mut arena = [0u8; 16 * 1024];
        {
            let mut page = Page::format(&mut arena).unwrap();
            page.insert(b"one", b"1").unwrap();
            page.insert(b"two", b"2").unwrap();
            assert_eq!(page.get(b"one").unwrap(), Some(&b"1"[..]));
            assert_eq!(page.get(b"missing").unwrap(), None);
            assert_eq!(page.insert(b"one", b"again"), Err(Error::DuplicateKey));

            let mut matches = 0;
            let found = page
                .scan_where(|key, _| key.starts_with(b"t"), |_, _| matches += 1)
                .unwrap();
            assert_eq!(found, 1);
            assert_eq!(matches, 1);
            assert_eq!(page.row_count(), 2);
        }
        let page = Page::open(&mut arena).unwrap();
        assert_eq!(page.get(b"two").unwrap(), Some(&b"2"[..]));
    }

    #[test]
    fn full_page_does_not_partially_insert() {
        let mut arena = [0u8; 32];
        let mut page = Page::format(&mut arena).unwrap();
        page.insert(b"k", b"v").unwrap();
        let count_before = page.row_count();
        assert_eq!(page.insert(b"large", &[0; 32]), Err(Error::Full));
        assert_eq!(page.row_count(), count_before);
        assert_eq!(page.get(b"k").unwrap(), Some(&b"v"[..]));
    }

    #[test]
    fn rejects_corrupt_header() {
        let mut arena = [0u8; 64];
        Page::format(&mut arena).unwrap();
        arena[0] = 0;
        assert!(matches!(Page::open(&mut arena), Err(Error::Corrupt)));
    }

    #[test]
    fn page_and_index_share_a_fixed_16kib_arena() {
        let mut arena = [0u8; 16 * 1024];
        let (page_bytes, index_bytes) = arena.split_at_mut(8 * 1024);
        let mut page = Page::format(page_bytes).unwrap();
        let mut index = BTreeIndex::format(index_bytes).unwrap();

        page.insert(b"sensor", b"42").unwrap();
        index.insert(7, 0).unwrap();

        assert_eq!(page.get(b"sensor").unwrap(), Some(&b"42"[..]));
        assert_eq!(index.get(7).unwrap(), Some(0));
    }
}
