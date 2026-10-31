use crate::Error;

const MAGIC: [u8; 2] = *b"BT";
const HEADER_SIZE: usize = 6;
const NODE_SIZE: usize = 34;
const MAX_KEYS: usize = 3;
const NONE: u16 = u16::MAX;
const MAX_TREE_DEPTH: usize = 32;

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
        let index = Self { bytes };
        index.validate_tree()?;
        Ok(index)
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
        self.ensure_insert_available(key)?;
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

    pub fn entry_count(&self) -> Result<usize, Error> {
        let mut entries = 0usize;
        for index in 0..self.node_count() {
            entries = entries
                .checked_add(self.read_node(index as u16)?.len)
                .ok_or(Error::Corrupt)?;
        }
        Ok(entries)
    }

    pub(crate) fn ensure_insert_available(&self, key: u32) -> Result<(), Error> {
        if self.get(key)?.is_some() {
            return Err(Error::DuplicateKey);
        }
        let needed = self.nodes_needed_for_insert(key)?;
        let available = Self::capacity(self.bytes.len()).saturating_sub(self.node_count());
        if needed > available {
            return Err(Error::IndexFull);
        }
        Ok(())
    }

    fn nodes_needed_for_insert(&self, key: u32) -> Result<usize, Error> {
        let root = read_u16(self.bytes, 2);
        if root == NONE {
            return Ok(1);
        }

        let root_node = self.read_node(root)?;
        let mut needed = 0;
        let mut current;
        if root_node.len == MAX_KEYS {
            needed += 2;
            let Some(child) = split_path_child(&root_node, key) else {
                return Ok(needed);
            };
            current = child;
        } else if root_node.leaf {
            return Ok(needed);
        } else {
            let child_index = root_node.children[child_position(&root_node, key)];
            let child = self.read_node(child_index)?;
            if child.len == MAX_KEYS {
                needed += 1;
                let Some(next) = split_path_child(&child, key) else {
                    return Ok(needed);
                };
                current = next;
            } else {
                current = child_index;
            }
        }

        loop {
            let node = self.read_node(current)?;
            if node.leaf {
                return Ok(needed);
            }
            let child_index = node.children[child_position(&node, key)];
            let child = self.read_node(child_index)?;
            if child.len == MAX_KEYS {
                needed += 1;
                let Some(next) = split_path_child(&child, key) else {
                    return Ok(needed);
                };
                current = next;
            } else {
                current = child_index;
            }
        }
    }

    fn validate_tree(&self) -> Result<(), Error> {
        let root = read_u16(self.bytes, 2);
        let node_count = self.node_count();
        if root == NONE {
            return if node_count == 0 {
                Ok(())
            } else {
                Err(Error::Corrupt)
            };
        }

        for index in 0..node_count {
            let node = self.read_node(index as u16)?;
            if node.len == 0
                || node.keys[..node.len]
                    .windows(2)
                    .any(|pair| pair[0] >= pair[1])
            {
                return Err(Error::Corrupt);
            }
            if node.leaf {
                if node.children.iter().any(|child| *child != NONE) {
                    return Err(Error::Corrupt);
                }
            } else if node.children[..=node.len].contains(&NONE)
                || node.children[node.len + 1..]
                    .iter()
                    .any(|child| *child != NONE)
                || node.children[..=node.len]
                    .iter()
                    .any(|child| *child as usize >= node_count)
            {
                return Err(Error::Corrupt);
            }
        }

        for candidate in 0..node_count {
            let mut incoming = 0;
            for parent_index in 0..node_count {
                let parent = self.read_node(parent_index as u16)?;
                if !parent.leaf {
                    incoming += parent.children[..=parent.len]
                        .iter()
                        .filter(|child| **child as usize == candidate)
                        .count();
                }
            }
            let expected_incoming = usize::from(candidate != root as usize);
            if incoming != expected_incoming {
                return Err(Error::Corrupt);
            }
        }

        let mut visited = 0;
        let mut leaf_depth = None;
        self.validate_subtree(root, None, None, 0, &mut visited, &mut leaf_depth)?;
        if visited != node_count {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    fn validate_subtree(
        &self,
        index: u16,
        lower: Option<u32>,
        upper: Option<u32>,
        depth: usize,
        visited: &mut usize,
        leaf_depth: &mut Option<usize>,
    ) -> Result<(), Error> {
        if depth >= MAX_TREE_DEPTH {
            return Err(Error::Corrupt);
        }
        *visited = visited.checked_add(1).ok_or(Error::Corrupt)?;
        if *visited > self.node_count() {
            return Err(Error::Corrupt);
        }
        let node = self.read_node(index)?;
        for key in &node.keys[..node.len] {
            if lower.is_some_and(|bound| *key <= bound) || upper.is_some_and(|bound| *key >= bound)
            {
                return Err(Error::Corrupt);
            }
        }
        if node.leaf {
            if leaf_depth.is_some_and(|known| known != depth) {
                return Err(Error::Corrupt);
            }
            *leaf_depth = Some(depth);
            return Ok(());
        }

        for position in 0..=node.len {
            let child_lower = if position == 0 {
                lower
            } else {
                Some(node.keys[position - 1])
            };
            let child_upper = if position == node.len {
                upper
            } else {
                Some(node.keys[position])
            };
            self.validate_subtree(
                node.children[position],
                child_lower,
                child_upper,
                depth + 1,
                visited,
                leaf_depth,
            )?;
        }
        Ok(())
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

    pub(super) fn check_capacity(size: usize) -> Result<(), Error> {
        if size < HEADER_SIZE + NODE_SIZE {
            return Err(Error::ArenaTooSmall);
        }
        if size > u16::MAX as usize {
            return Err(Error::ArenaTooLarge);
        }
        Ok(())
    }
}

fn child_position(node: &Node, key: u32) -> usize {
    let mut position = 0;
    while position < node.len && key > node.keys[position] {
        position += 1;
    }
    position
}

fn split_path_child(node: &Node, key: u32) -> Option<u16> {
    if node.leaf {
        return None;
    }
    let median = node.keys[1];
    let child_position = if key < median {
        if key < node.keys[0] { 0 } else { 1 }
    } else if key < node.keys[2] {
        2
    } else {
        3
    };
    Some(node.children[child_position])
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
        let nodes_before = index.node_count();
        assert_eq!(index.insert(4, 40), Err(Error::IndexFull));
        assert_eq!(index.node_count(), nodes_before);
        assert_eq!(index.get(3).unwrap(), Some(30));
    }

    #[test]
    fn split_preflight_preserves_tree_when_a_deep_insert_wont_fit() {
        const NODES: usize = 8;
        let mut arena = [0u8; HEADER_SIZE + NODE_SIZE * NODES];
        let mut index = BTreeIndex::format(&mut arena).unwrap();
        let mut inserted = 0;

        for key in 0..100u32 {
            let nodes_before = index.node_count();
            match index.insert(key, key + 1000) {
                Ok(()) => inserted += 1,
                Err(Error::IndexFull) => {
                    assert_eq!(index.node_count(), nodes_before);
                    for existing in 0..inserted {
                        assert_eq!(index.get(existing).unwrap(), Some(existing + 1000));
                    }
                    return;
                }
                Err(error) => panic!("unexpected insert error: {error:?}"),
            }
        }
        panic!("expected the bounded index to fill");
    }

    #[test]
    fn open_rejects_invalid_node_ordering_and_child_links() {
        let mut arena = [0u8; 512];
        {
            let mut index = BTreeIndex::format(&mut arena).unwrap();
            for (key, value) in [(10, 100), (20, 200), (30, 300), (40, 400)] {
                index.insert(key, value).unwrap();
            }
        }
        let root = read_u16(&arena, 2) as usize;
        let root_base = HEADER_SIZE + root * NODE_SIZE;

        let mut bad_order = arena;
        write_u32(&mut bad_order, root_base + 2, 5);
        assert!(matches!(
            BTreeIndex::open(&mut bad_order),
            Err(Error::Corrupt)
        ));

        let mut bad_child = arena;
        write_u16(&mut bad_child, root_base + 26, NONE);
        assert!(matches!(
            BTreeIndex::open(&mut bad_child),
            Err(Error::Corrupt)
        ));
    }
}
