use crate::Error;

const MAGIC: [u8; 2] = *b"BT";
const HEADER_SIZE: usize = 6;
const NODE_SIZE: usize = 34;
const MAX_KEYS: usize = 3;
const NONE: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Node {
    leaf: bool,
    len: usize,
    keys: [u32; MAX_KEYS],
    values: [u32; MAX_KEYS],
    children: [u16; MAX_KEYS + 1],
}

impl Node {
    const fn empty(leaf: bool) -> Self {
        Self {
            leaf,
            len: 0,
            keys: [0; MAX_KEYS],
            values: [0; MAX_KEYS],
            children: [NONE; MAX_KEYS + 1],
        }
    }
}

/// An arena-backed B-tree index from `u32` keys to `u32` row identifiers.
///
/// This index can share a caller's fixed RAM budget with [`crate::Page`] by
/// assigning each a disjoint region of the same backing array.
pub struct BTreeIndex<'a> {
    bytes: &'a mut [u8],
}

impl<'a> BTreeIndex<'a> {
    pub fn format(bytes: &'a mut [u8]) -> Result<Self, Error> {
        Self::check_capacity(bytes.len())?;
        bytes.fill(0);
        bytes[..2].copy_from_slice(&MAGIC);
        write_u16(bytes, 2, NONE);
        write_u16(bytes, 4, 0);
        Ok(Self { bytes })
    }

    pub fn open(bytes: &'a mut [u8]) -> Result<Self, Error> {
        Self::check_capacity(bytes.len())?;
        if bytes[..2] != MAGIC {
            return Err(Error::Corrupt);
        }
        let root = read_u16(bytes, 2);
        let next = read_u16(bytes, 4) as usize;
        if next > Self::capacity(bytes.len())
            || (root == NONE && next != 0)
            || (root != NONE && root as usize >= next)
        {
            return Err(Error::Corrupt);
        }
        Ok(Self { bytes })
    }

    pub fn get(&self, key: u32) -> Result<Option<u32>, Error> {
        let root = read_u16(self.bytes, 2);
        if root == NONE {
            return Ok(None);
        }
        let node_count = read_u16(self.bytes, 4) as usize;
        let mut index = root;
        for _ in 0..=node_count {
            let node = self.read_node(index)?;
            let mut position = 0;
            while position < node.len && key > node.keys[position] {
                position += 1;
            }
            if position < node.len && key == node.keys[position] {
                return Ok(Some(node.values[position]));
            }
            if node.leaf {
                return Ok(None);
            }
            index = node.children[position];
            if index == NONE || index as usize >= node_count {
                return Err(Error::Corrupt);
            }
        }
        Err(Error::Corrupt)
    }

    /// Inserts a unique key and its row identifier, splitting full nodes in
    /// place. No heap storage is used.
    pub fn insert(&mut self, key: u32, value: u32) -> Result<(), Error> {
        if self.get(key)?.is_some() {
            return Err(Error::DuplicateKey);
        }
        let root = read_u16(self.bytes, 2);
        if root == NONE {
            let root = self.allocate_node(true)?;
            let mut node = Node::empty(true);
            node.keys[0] = key;
            node.values[0] = value;
            node.len = 1;
            self.write_node(root, &node)?;
            write_u16(self.bytes, 2, root);
            return Ok(());
        }

        if self.read_node(root)?.len == MAX_KEYS {
            let used = read_u16(self.bytes, 4) as usize;
            if Self::capacity(self.bytes.len()) - used < 2 {
                return Err(Error::IndexFull);
            }
            let new_root = self.allocate_node(false)?;
            let mut parent = Node::empty(false);
            parent.children[0] = root;
            self.write_node(new_root, &parent)?;
            self.split_child(new_root, 0)?;
            write_u16(self.bytes, 2, new_root);
        }
        let root = read_u16(self.bytes, 2);
        self.insert_nonfull(root, key, value, 0)
    }

    pub fn node_count(&self) -> usize {
        read_u16(self.bytes, 4) as usize
    }

    fn insert_nonfull(
        &mut self,
        index: u16,
        key: u32,
        value: u32,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > self.node_count() {
            return Err(Error::Corrupt);
        }
        let mut node = self.read_node(index)?;
        let mut position = node.len;
        if node.leaf {
            while position > 0 && key < node.keys[position - 1] {
                node.keys[position] = node.keys[position - 1];
                node.values[position] = node.values[position - 1];
                position -= 1;
            }
            node.keys[position] = key;
            node.values[position] = value;
            node.len += 1;
            return self.write_node(index, &node);
        }

        while position > 0 && key < node.keys[position - 1] {
            position -= 1;
        }
        let mut child = node.children[position];
        if child == NONE {
            return Err(Error::Corrupt);
        }
        if self.read_node(child)?.len == MAX_KEYS {
            self.split_child(index, position)?;
            node = self.read_node(index)?;
            if key > node.keys[position] {
                position += 1;
            }
            child = node.children[position];
        }
        self.insert_nonfull(child, key, value, depth + 1)
    }

    fn split_child(&mut self, parent_index: u16, child_position: usize) -> Result<(), Error> {
        let mut parent = self.read_node(parent_index)?;
        let child_index = *parent.children.get(child_position).ok_or(Error::Corrupt)?;
        let mut left = self.read_node(child_index)?;
        if left.len != MAX_KEYS || parent.len >= MAX_KEYS || child_index == parent_index {
            return Err(Error::Corrupt);
        }
        if read_u16(self.bytes, 4) as usize >= Self::capacity(self.bytes.len()) {
            return Err(Error::IndexFull);
        }
        let right_index = self.allocate_node(left.leaf)?;
        let mut right = Node::empty(left.leaf);
        right.len = 1;
        right.keys[0] = left.keys[2];
        right.values[0] = left.values[2];
        if !left.leaf {
            right.children[0] = left.children[2];
            right.children[1] = left.children[3];
        }

        let median_key = left.keys[1];
        let median_value = left.values[1];
        left.len = 1;
        left.keys[1..].fill(0);
        left.values[1..].fill(0);
        if !left.leaf {
            left.children[2..].fill(NONE);
        }

        for slot in (child_position + 1..=parent.len).rev() {
            parent.children[slot + 1] = parent.children[slot];
        }
        parent.children[child_position + 1] = right_index;
        for slot in (child_position..parent.len).rev() {
            parent.keys[slot + 1] = parent.keys[slot];
            parent.values[slot + 1] = parent.values[slot];
        }
        parent.keys[child_position] = median_key;
        parent.values[child_position] = median_value;
        parent.len += 1;

        self.write_node(child_index, &left)?;
        self.write_node(right_index, &right)?;
        self.write_node(parent_index, &parent)
    }

    fn allocate_node(&mut self, leaf: bool) -> Result<u16, Error> {
        let next = read_u16(self.bytes, 4) as usize;
        if next >= Self::capacity(self.bytes.len()) || next >= NONE as usize {
            return Err(Error::IndexFull);
        }
        let index = next as u16;
        self.write_node(index, &Node::empty(leaf))?;
        write_u16(self.bytes, 4, (next + 1) as u16);
        Ok(index)
    }

    fn read_node(&self, index: u16) -> Result<Node, Error> {
        let node_count = read_u16(self.bytes, 4) as usize;
        if index == NONE || index as usize >= node_count {
            return Err(Error::Corrupt);
        }
        let base = HEADER_SIZE + index as usize * NODE_SIZE;
        let leaf = match self.bytes[base] {
            0 => false,
            1 => true,
            _ => return Err(Error::Corrupt),
        };
        let len = self.bytes[base + 1] as usize;
        if len > MAX_KEYS {
            return Err(Error::Corrupt);
        }
        let mut node = Node::empty(leaf);
        node.len = len;
        for i in 0..MAX_KEYS {
            node.keys[i] = read_u32(self.bytes, base + 2 + i * 4);
            node.values[i] = read_u32(self.bytes, base + 14 + i * 4);
        }
        for i in 0..MAX_KEYS + 1 {
            node.children[i] = read_u16(self.bytes, base + 26 + i * 2);
        }
        Ok(node)
    }

    fn write_node(&mut self, index: u16, node: &Node) -> Result<(), Error> {
        let node_count = read_u16(self.bytes, 4) as usize;
        if index == NONE || index as usize >= Self::capacity(self.bytes.len()) {
            return Err(Error::IndexFull);
        }
        if index as usize > node_count || node.len > MAX_KEYS {
            return Err(Error::Corrupt);
        }
        let base = HEADER_SIZE + index as usize * NODE_SIZE;
        self.bytes[base] = u8::from(node.leaf);
        self.bytes[base + 1] = node.len as u8;
        for i in 0..MAX_KEYS {
            write_u32(self.bytes, base + 2 + i * 4, node.keys[i]);
            write_u32(self.bytes, base + 14 + i * 4, node.values[i]);
        }
        for i in 0..MAX_KEYS + 1 {
            write_u16(self.bytes, base + 26 + i * 2, node.children[i]);
        }
        Ok(())
    }

    fn capacity(size: usize) -> usize {
        (size - HEADER_SIZE) / NODE_SIZE
    }

    fn check_capacity(size: usize) -> Result<(), Error> {
        if size < HEADER_SIZE + NODE_SIZE {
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

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_and_finds_through_multiple_splits() {
        let mut arena = [0u8; 8192];
        {
            let mut index = BTreeIndex::format(&mut arena).unwrap();
            for key in (0..100u32).rev() {
                index
                    .insert(key, key * 10)
                    .unwrap_or_else(|error| panic!("insert {key} failed: {error:?}"));
            }
            assert!(index.node_count() > 30);
            for key in 0..100u32 {
                assert_eq!(index.get(key).unwrap(), Some(key * 10));
            }
            assert_eq!(index.get(900).unwrap(), None);
            assert_eq!(index.insert(42, 0), Err(Error::DuplicateKey));
        }
        let index = BTreeIndex::open(&mut arena).unwrap();
        assert_eq!(index.get(23).unwrap(), Some(230));
    }

    #[test]
    fn exhausted_arena_returns_error() {
        let mut arena = [0u8; HEADER_SIZE + NODE_SIZE];
        let mut index = BTreeIndex::format(&mut arena).unwrap();
        index.insert(1, 10).unwrap();
        index.insert(2, 20).unwrap();
        index.insert(3, 30).unwrap();
        assert_eq!(index.insert(4, 40), Err(Error::IndexFull));
        assert_eq!(index.get(3).unwrap(), Some(30));
    }
}
