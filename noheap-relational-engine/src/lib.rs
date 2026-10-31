#![no_std]

//! A tiny, caller-backed slotted page for allocation-free key/value rows.
//!
//! The page and index are building blocks for a small append-only relational
//! store; the crate does not provide SQL or row deletion.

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
    DeletionUnsupported,
}

pub type Row<'a> = (&'a [u8], &'a [u8]);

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
        self.insert_with_row_id(key, value).map(|_| ())
    }

    /// Inserts a row and returns its stable slot-based row identifier.
    pub fn insert_with_row_id(&mut self, key: &[u8], value: &[u8]) -> Result<u32, Error> {
        self.ensure_insert_capacity(key, value)?;
        let key_len = u16::try_from(key.len()).map_err(|_| Error::Full)?;
        let value_len = u16::try_from(value.len()).map_err(|_| Error::Full)?;
        let record_len = 4usize
            .checked_add(key.len())
            .and_then(|n| n.checked_add(value.len()))
            .ok_or(Error::Full)?;

        let count = read_u16(self.bytes, 2) as usize;
        let free_end = read_u16(self.bytes, 4) as usize;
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
        Ok(count as u32)
    }

    fn ensure_insert_capacity(&self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        if self.get(key)?.is_some() {
            return Err(Error::DuplicateKey);
        }
        u16::try_from(key.len()).map_err(|_| Error::Full)?;
        u16::try_from(value.len()).map_err(|_| Error::Full)?;
        let record_len = 4usize
            .checked_add(key.len())
            .and_then(|n| n.checked_add(value.len()))
            .ok_or(Error::Full)?;
        let count = read_u16(self.bytes, 2) as usize;
        let directory_end = HEADER_SIZE
            .checked_add((count + 1).checked_mul(SLOT_SIZE).ok_or(Error::Full)?)
            .ok_or(Error::Full)?;
        let free_end = read_u16(self.bytes, 4) as usize;
        if directory_end > free_end || record_len > free_end - directory_end {
            return Err(Error::Full);
        }
        Ok(())
    }

    /// Returns a borrowed value for `key`, if present.
    pub fn get(&self, key: &[u8]) -> Result<Option<&[u8]>, Error> {
        let count = read_u16(self.bytes, 2) as usize;
        for i in 0..count {
            let (stored_key, value) = self.read_row(i)?;
            if stored_key == key {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// Returns the key and value for a stable append-only row identifier.
    pub fn get_row(&self, row_id: u32) -> Result<Option<Row<'_>>, Error> {
        let row_id = usize::try_from(row_id).map_err(|_| Error::Corrupt)?;
        if row_id >= self.row_count() {
            return Ok(None);
        }
        self.read_row(row_id).map(Some)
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
            let (key, value) = self.read_row(i)?;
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

    fn read_row(&self, index: usize) -> Result<Row<'_>, Error> {
        let (offset, len) = read_slot(self.bytes, index);
        let end = offset.checked_add(len).ok_or(Error::Corrupt)?;
        if offset < HEADER_SIZE || end > self.bytes.len() || len < 4 {
            return Err(Error::Corrupt);
        }
        let key_len = read_u16(self.bytes, offset) as usize;
        let value_len = read_u16(self.bytes, offset + 2) as usize;
        if key_len
            .checked_add(value_len)
            .and_then(|n| n.checked_add(4))
            != Some(len)
        {
            return Err(Error::Corrupt);
        }
        let key_start = offset + 4;
        let value_start = key_start + key_len;
        Ok((
            &self.bytes[key_start..value_start],
            &self.bytes[value_start..end],
        ))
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

/// An append-only key/value table with a B-tree from `u32` keys to stable row
/// identifiers. The page and index occupy disjoint slices of one arena.
pub struct Database<'a> {
    page: Page<'a>,
    index: BTreeIndex<'a>,
}

impl<'a> Database<'a> {
    /// Formats an arena split evenly between row storage and the index.
    pub fn format(arena: &'a mut [u8]) -> Result<Self, Error> {
        Self::format_with_index_bytes(arena, arena.len() / 2)
    }

    /// Formats the arena with an explicit index-region size.
    pub fn format_with_index_bytes(arena: &'a mut [u8], index_bytes: usize) -> Result<Self, Error> {
        let page_bytes = Self::page_region_size(arena.len(), index_bytes)?;
        let (page_region, index_region) = arena.split_at_mut(page_bytes);
        Ok(Self {
            page: Page::format(page_region)?,
            index: BTreeIndex::format(index_region)?,
        })
    }

    /// Opens and cross-validates a previously formatted database.
    pub fn open(arena: &'a mut [u8]) -> Result<Self, Error> {
        Self::open_with_index_bytes(arena, arena.len() / 2)
    }

    /// Opens a database using the same index-region size used when formatting.
    pub fn open_with_index_bytes(arena: &'a mut [u8], index_bytes: usize) -> Result<Self, Error> {
        let page_bytes = Self::page_region_size(arena.len(), index_bytes)?;
        let (page_region, index_region) = arena.split_at_mut(page_bytes);
        let database = Self {
            page: Page::open(page_region)?,
            index: BTreeIndex::open(index_region)?,
        };
        database.validate_rows()?;
        Ok(database)
    }

    /// Appends a row and indexes its key. Capacity is checked in both regions
    /// before either one is modified.
    pub fn insert(&mut self, key: u32, value: &[u8]) -> Result<u32, Error> {
        let key_bytes = key.to_le_bytes();
        self.page.ensure_insert_capacity(&key_bytes, value)?;
        self.index.ensure_insert_available(key)?;
        let row_id = u32::try_from(self.page.row_count()).map_err(|_| Error::Full)?;

        self.index.insert(key, row_id)?;
        let inserted_row_id = self.page.insert_with_row_id(&key_bytes, value)?;
        if inserted_row_id != row_id {
            return Err(Error::Corrupt);
        }
        Ok(row_id)
    }

    /// Looks up a value through the index and verifies its row key.
    pub fn get(&self, key: u32) -> Result<Option<&[u8]>, Error> {
        let Some(row_id) = self.index.get(key)? else {
            return Ok(None);
        };
        let (stored_key, value) = self.page.get_row(row_id)?.ok_or(Error::Corrupt)?;
        if stored_key != key.to_le_bytes() {
            return Err(Error::Corrupt);
        }
        Ok(Some(value))
    }

    /// Deletion is intentionally unsupported: slot-based row IDs remain stable
    /// and this MVP has no page compaction or B-tree deletion implementation.
    pub fn remove(&mut self, _key: u32) -> Result<(), Error> {
        Err(Error::DeletionUnsupported)
    }

    pub fn row_count(&self) -> usize {
        self.page.row_count()
    }

    fn validate_rows(&self) -> Result<(), Error> {
        let row_count = self.page.row_count();
        if self.index.entry_count()? != row_count {
            return Err(Error::Corrupt);
        }
        for row_id in 0..row_count {
            let (key_bytes, _) = self.page.get_row(row_id as u32)?.ok_or(Error::Corrupt)?;
            let key_bytes: [u8; 4] = key_bytes.try_into().map_err(|_| Error::Corrupt)?;
            let key = u32::from_le_bytes(key_bytes);
            if self.index.get(key)? != Some(row_id as u32) {
                return Err(Error::Corrupt);
            }
        }
        Ok(())
    }

    fn page_region_size(arena_size: usize, index_bytes: usize) -> Result<usize, Error> {
        if index_bytes > arena_size {
            return Err(Error::ArenaTooSmall);
        }
        let page_bytes = arena_size - index_bytes;
        Page::check_arena_size(page_bytes)?;
        BTreeIndex::check_capacity(index_bytes)?;
        Ok(page_bytes)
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
    fn database_keeps_page_and_index_consistent_across_reopen() {
        let mut arena = [0u8; 16 * 1024];
        {
            let mut database = Database::format(&mut arena).unwrap();
            for key in [17u32, 4, 99, 12, 1, 47, 2, 81] {
                let value = key.to_le_bytes();
                database.insert(key, &value).unwrap();
            }
            assert_eq!(database.row_count(), 8);
            for key in [17, 4, 99, 12, 1, 47, 2, 81] {
                assert_eq!(database.get(key).unwrap(), Some(&key.to_le_bytes()[..]));
            }
            assert_eq!(database.get(500).unwrap(), None);
            assert_eq!(database.remove(17), Err(Error::DeletionUnsupported));
            assert_eq!(database.get(17).unwrap(), Some(&17u32.to_le_bytes()[..]));
        }
        let database = Database::open(&mut arena).unwrap();
        assert_eq!(database.row_count(), 8);
        assert_eq!(database.get(99).unwrap(), Some(&99u32.to_le_bytes()[..]));
    }

    #[test]
    fn database_index_exhaustion_does_not_append_a_row() {
        let mut arena = [0u8; 256];
        let mut database = Database::format_with_index_bytes(&mut arena, 40).unwrap();
        for key in 1..=3 {
            database.insert(key, b"value").unwrap();
        }
        let rows_before = database.row_count();
        assert_eq!(database.insert(4, b"value"), Err(Error::IndexFull));
        assert_eq!(database.row_count(), rows_before);
        for key in 1..=3 {
            assert_eq!(database.get(key).unwrap(), Some(&b"value"[..]));
        }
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
