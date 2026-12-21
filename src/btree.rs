// Copyright 2025-2026 Lamco Development LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! Generic B-tree walker.
//!
//! Walks any btrfs B-tree given its root logical bytenr and level.
//! Algorithm (per BTRFS-FORMAT-READONLY-REFERENCE §3):
//!
//! - At each interior node, binary-search the keyptr array for the rightmost
//!   key `<= target` and descend into that child.
//! - At a leaf, binary-search the item array for the first key `>= target`.
//!
//! Every block read goes through `read_tree_block`, which:
//!   1. resolves the logical bytenr via the chunk map,
//!   2. fetches `nodesize` bytes via the underlying `BlockRead`,
//!   3. verifies the metadata CRC32C in the block header against the body.
//!
//! The walker is invoked through `Btrfs<R>` which owns the reader, chunk map,
//! and superblock. The walker itself is stateless.

use alloc::{vec, vec::Vec};

use crate::{
    block_read::BlockRead,
    checksum::verify_crc32c,
    chunk_tree::ChunkMap,
    error::{Error, Result},
    format::{
        constants::{CSUM_LEN, MAX_TREE_DEPTH},
        repr::{DiskKey, Header, KeyPtr, LeafItem},
    },
};

/// One tree block in memory: parsed header + the raw bytes (so callers can
/// slice item-data tails out of the body without re-reading).
pub(crate) struct TreeBlock {
    pub(crate) header: Header,
    pub(crate) body: Vec<u8>,
}

impl TreeBlock {
    /// Parse a leaf item at index `i`. Caller must have verified
    /// `header.level == 0`.
    pub(crate) fn leaf_item(&self, i: u32) -> Result<LeafItem> {
        if i >= self.header.nritems {
            return Err(Error::CorruptBtree {
                token: "leaf_item_oob",
                logical: self.header.bytenr,
            });
        }
        let at = Header::SIZE + (i as usize) * LeafItem::SIZE;
        if at + LeafItem::SIZE > self.body.len() {
            return Err(Error::CorruptBtree {
                token: "leaf_item_short",
                logical: self.header.bytenr,
            });
        }
        Ok(LeafItem::parse(&self.body, at))
    }

    /// Borrow the data tail of a leaf item.
    pub(crate) fn leaf_item_data(&self, item: LeafItem) -> Result<&[u8]> {
        let start = Header::SIZE + item.offset as usize;
        let end = start
            .checked_add(item.size as usize)
            .ok_or(Error::CorruptBtree {
                token: "item_overflow",
                logical: self.header.bytenr,
            })?;
        if end > self.body.len() {
            return Err(Error::CorruptBtree {
                token: "item_oob",
                logical: self.header.bytenr,
            });
        }
        Ok(&self.body[start..end])
    }

    /// Parse an interior keyptr at index `i`. Caller must have verified
    /// `header.level > 0`.
    pub(crate) fn key_ptr(&self, i: u32) -> Result<KeyPtr> {
        if i >= self.header.nritems {
            return Err(Error::CorruptBtree {
                token: "keyptr_oob",
                logical: self.header.bytenr,
            });
        }
        let at = Header::SIZE + (i as usize) * KeyPtr::SIZE;
        if at + KeyPtr::SIZE > self.body.len() {
            return Err(Error::CorruptBtree {
                token: "keyptr_short",
                logical: self.header.bytenr,
            });
        }
        Ok(KeyPtr::parse(&self.body, at))
    }
}

/// Read a tree block from disk. Verifies metadata CRC32C and (sanity)
/// the bytenr embedded in the block matches the requested logical address.
///
/// A DUP or RAID1 chunk holds the block more than once. When a copy can't be
/// read or fails its checks, the next copy on the device is tried, as Linux
/// does, and the first copy's error is returned only if none of them is good.
pub(crate) fn read_tree_block<R: BlockRead>(
    reader: &mut R,
    chunk_map: &ChunkMap,
    nodesize: u32,
    logical: u64,
) -> Result<TreeBlock> {
    let first = match read_tree_block_copy(reader, chunk_map, nodesize, logical, 0) {
        Ok(Some(block)) => return Ok(block),
        Ok(None) => {
            return Err(Error::CorruptBtree {
                token: "chunk_unmapped",
                logical,
            })
        }
        Err(e) => e,
    };
    for copy in 1..MAX_COPIES {
        match read_tree_block_copy(reader, chunk_map, nodesize, logical, copy) {
            Ok(Some(block)) => return Ok(block),
            Ok(None) => break,
            Err(_) => {}
        }
    }
    Err(first)
}

/// The most copies of a block any profile keeps (RAID1C4).
const MAX_COPIES: usize = 4;

/// One copy of the block, or `None` when the chunk has no `copy`th copy.
fn read_tree_block_copy<R: BlockRead>(
    reader: &mut R,
    chunk_map: &ChunkMap,
    nodesize: u32,
    logical: u64,
    copy: usize,
) -> Result<Option<TreeBlock>> {
    let mut remaining = nodesize as u64;
    let mut cursor = logical;
    let mut body = vec![0u8; nodesize as usize];

    let mut written: usize = 0;
    while remaining > 0 {
        let Some(resolved) = chunk_map.resolve_copy(cursor, copy)? else {
            return Ok(None);
        };
        let take = remaining.min(resolved.contiguous_bytes);
        let take_usize: usize = take.try_into().map_err(|_| Error::CorruptBtree {
            token: "read_chunk_too_large",
            logical,
        })?;
        reader
            .read_at(resolved.physical, &mut body[written..written + take_usize])
            .map_err(|_| Error::Io {
                token: "tree_block_read",
                offset: resolved.physical,
            })?;
        written += take_usize;
        cursor += take;
        remaining -= take;
    }

    let header = Header::parse(&body).ok_or(Error::CorruptBtree {
        token: "header_short",
        logical,
    })?;

    // Csum body covers everything after the 32-byte csum field.
    if !verify_crc32c(&body[CSUM_LEN..], &header.csum) {
        return Err(Error::CsumMismatch { logical });
    }

    if header.bytenr != logical {
        return Err(Error::CorruptBtree {
            token: "bytenr_mismatch",
            logical,
        });
    }

    let block = TreeBlock { header, body };
    validate_keys_strictly_ascending(&block)?;
    Ok(Some(block))
}

/// Validate that the keys in a tree block are in strict ascending order.
/// Runs once when the block is loaded so all subsequent binary-searches can
/// trust the invariant. Cost is O(nritems) parses per block load — typical
/// btrfs leaves carry ~200–300 items, so this is microseconds per block.
fn validate_keys_strictly_ascending(block: &TreeBlock) -> Result<()> {
    let n = block.header.nritems;
    if n < 2 {
        return Ok(());
    }
    if block.header.level == 0 {
        let mut prev = block.leaf_item(0)?.key;
        for i in 1..n {
            let cur = block.leaf_item(i)?.key;
            if prev >= cur {
                return Err(Error::CorruptBtree {
                    token: "key_order",
                    logical: block.header.bytenr,
                });
            }
            prev = cur;
        }
    } else {
        let mut prev = block.key_ptr(0)?.key;
        for i in 1..n {
            let cur = block.key_ptr(i)?.key;
            if prev >= cur {
                return Err(Error::CorruptBtree {
                    token: "key_order",
                    logical: block.header.bytenr,
                });
            }
            prev = cur;
        }
    }
    Ok(())
}

/// Find the leaf item with key `target`, exact-match.
/// Returns `Ok(Some((TreeBlock, item_index)))` on success, `Ok(None)` if
/// the target key is absent, and `Err` on corruption / I/O failure.
pub(crate) fn find_exact<R: BlockRead>(
    reader: &mut R,
    chunk_map: &ChunkMap,
    nodesize: u32,
    root_logical: u64,
    target: &DiskKey,
) -> Result<Option<(TreeBlock, u32)>> {
    let (leaf, _) = descend_to_leaf(reader, chunk_map, nodesize, root_logical, target)?;

    if leaf.header.nritems == 0 {
        return Ok(None);
    }

    let idx = match binary_search_leaf(&leaf, target)? {
        Some(i) => i,
        None => return Ok(None),
    };
    let item = leaf.leaf_item(idx)?;
    if &item.key == target {
        Ok(Some((leaf, idx)))
    } else {
        Ok(None)
    }
}

/// Find the first leaf item with key `>= target`, suitable as the start of
/// an iteration. Returns `Ok(Some((leaf, item_index)))`, or `Ok(None)` if
/// the target is past the last item in the tree.
///
/// The leaf a descent reaches holds the greatest key `<= target`, so when
/// every item in it is smaller, the answer is the first item of the next
/// leaf, whose first key is the separator to the right of the path taken.
pub(crate) fn find_first_ge<R: BlockRead>(
    reader: &mut R,
    chunk_map: &ChunkMap,
    nodesize: u32,
    root_logical: u64,
    target: &DiskKey,
) -> Result<Option<(TreeBlock, u32)>> {
    let (leaf, next_key) = descend_to_leaf(reader, chunk_map, nodesize, root_logical, target)?;

    if let Some(idx) = binary_search_leaf(&leaf, target)? {
        return Ok(Some((leaf, idx)));
    }
    let Some(next_key) = next_key else {
        return Ok(None);
    };
    // Every key in the next subtree is >= its separator, which is > target,
    // so the answer is that leaf's first item.
    let (next, _) = descend_to_leaf(reader, chunk_map, nodesize, root_logical, &next_key)?;
    if next.header.nritems == 0 || next.leaf_item(0)?.key <= *target {
        return Err(Error::CorruptBtree {
            token: "separator_mismatch",
            logical: next.header.bytenr,
        });
    }
    Ok(Some((next, 0)))
}

/// Descend from a tree root to the leaf that should contain `target`. Also
/// returns the nearest separator key to the right of the path taken, the
/// first key of the following leaf, or `None` on the tree's rightmost path.
fn descend_to_leaf<R: BlockRead>(
    reader: &mut R,
    chunk_map: &ChunkMap,
    nodesize: u32,
    root_logical: u64,
    target: &DiskKey,
) -> Result<(TreeBlock, Option<DiskKey>)> {
    let mut current = read_tree_block(reader, chunk_map, nodesize, root_logical)?;
    let mut next_key = None;
    let mut depth: u8 = 0;
    while current.header.level > 0 {
        depth = depth.saturating_add(1);
        if depth > MAX_TREE_DEPTH {
            return Err(Error::CorruptBtree {
                token: "infinite_recursion",
                logical: current.header.bytenr,
            });
        }
        if current.header.nritems == 0 {
            return Err(Error::CorruptBtree {
                token: "interior_empty",
                logical: current.header.bytenr,
            });
        }
        let child_idx = binary_search_interior(&current, target)?;
        if child_idx + 1 < current.header.nritems {
            next_key = Some(current.key_ptr(child_idx + 1)?.key);
        }
        let kp = current.key_ptr(child_idx)?;
        current = read_tree_block(reader, chunk_map, nodesize, kp.blockptr)?;
    }
    Ok((current, next_key))
}

/// Binary search the interior node for the rightmost keyptr whose key is
/// `<= target`. Returns the index to descend into. If `target` is less than
/// the first key, returns 0 (we still descend into the leftmost child since
/// per spec the first child of an interior node carries items strictly less
/// than `keys[1]`, including those less than `keys[0]`).
fn binary_search_interior(block: &TreeBlock, target: &DiskKey) -> Result<u32> {
    let n = block.header.nritems;
    if n == 0 {
        return Err(Error::CorruptBtree {
            token: "interior_empty",
            logical: block.header.bytenr,
        });
    }

    let mut lo: u32 = 0;
    let mut hi: u32 = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kp = block.key_ptr(mid)?;
        if kp.key <= *target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }

    // lo is now the count of keys <= target. Descend into child[lo - 1] when
    // lo > 0; if lo == 0 (target less than first key), descend into child[0]
    // anyway — the leftmost subtree may still contain target if it lives at
    // the very left edge of the keyspace.
    Ok(lo.saturating_sub(1))
}

/// Binary search the leaf for the first item whose key is `>= target`.
/// Returns `Ok(Some(idx))` if such an item exists, `Ok(None)` if every item
/// is strictly less than `target`. Leaf ordering is validated upstream
/// in [`read_tree_block`] so the search itself can trust strict ascending.
fn binary_search_leaf(block: &TreeBlock, target: &DiskKey) -> Result<Option<u32>> {
    let n = block.header.nritems;
    if n == 0 {
        return Ok(None);
    }

    let mut lo: u32 = 0;
    let mut hi: u32 = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let item = block.leaf_item(mid)?;
        if item.key < *target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == n {
        Ok(None)
    } else {
        Ok(Some(lo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{checksum::crc32c, format::constants::UUID_LEN};

    /// Build a minimal valid leaf containing a sequence of (key, data) pairs.
    /// Items are placed in the post-header area; their data tails grow from
    /// the end of the block backwards.
    fn build_leaf(nodesize: u32, bytenr: u64, items: &[(DiskKey, &[u8])]) -> Vec<u8> {
        let mut block = vec![0u8; nodesize as usize];

        // Header
        // csum (32) — fill last after computing
        // fsid (16) — zeros for tests
        // bytenr (8)
        block[48..56].copy_from_slice(&bytenr.to_le_bytes());
        // flags (8) — 0
        // chunk_tree_uuid (16) — zeros
        // generation (8)
        block[80..88].copy_from_slice(&1u64.to_le_bytes());
        // owner (8)
        block[88..96].copy_from_slice(&1u64.to_le_bytes());
        // nritems (4)
        let nritems = items.len() as u32;
        block[96..100].copy_from_slice(&nritems.to_le_bytes());
        // level (1)
        block[100] = 0;

        // Items: place LeafItem entries starting at HEADER_END = 101.
        // Place item data at the END of the block growing leftward.
        let mut data_end = nodesize as usize;
        let item_array_start = Header::SIZE;
        for (i, (key, data)) in items.iter().enumerate() {
            data_end -= data.len();
            let data_offset_from_header_end = (data_end - Header::SIZE) as u32;
            let item_at = item_array_start + i * LeafItem::SIZE;
            // key
            block[item_at..item_at + 8].copy_from_slice(&key.objectid.to_le_bytes());
            block[item_at + 8] = key.item_type;
            block[item_at + 9..item_at + 17].copy_from_slice(&key.offset.to_le_bytes());
            // offset
            block[item_at + 17..item_at + 21]
                .copy_from_slice(&data_offset_from_header_end.to_le_bytes());
            // size
            block[item_at + 21..item_at + 25].copy_from_slice(&(data.len() as u32).to_le_bytes());
            // copy data
            block[data_end..data_end + data.len()].copy_from_slice(data);
        }

        // Csum body
        let body_csum = crc32c(&block[CSUM_LEN..]);
        block[0..4].copy_from_slice(&body_csum.to_le_bytes());

        block
    }

    /// Wrap a leaf as a synthetic single-chunk volume so the walker can read
    /// it via the chunk map. Returns (chunk_map, device_bytes, root_logical).
    fn synth_volume(nodesize: u32, leaf: &[u8], root_logical: u64) -> (ChunkMap, Vec<u8>) {
        // Place the leaf at physical offset == root_logical for simplicity.
        let mut device = vec![0u8; (root_logical as usize) + leaf.len()];
        device[root_logical as usize..].copy_from_slice(leaf);

        let mut map = ChunkMap::default();
        // Build a system chunk array entry covering [root_logical, root_logical + nodesize).
        let mut entry = Vec::new();
        entry.extend_from_slice(&3u64.to_le_bytes());
        entry.push(crate::format::constants::CHUNK_ITEM_KEY);
        entry.extend_from_slice(&root_logical.to_le_bytes());
        entry.extend_from_slice(&(nodesize as u64).to_le_bytes()); // length
        entry.extend_from_slice(&3u64.to_le_bytes()); // owner
        entry.extend_from_slice(&65536u64.to_le_bytes()); // stripe_len
        entry.extend_from_slice(&0u64.to_le_bytes()); // ty = SINGLE
        entry.extend_from_slice(&4096u32.to_le_bytes());
        entry.extend_from_slice(&4096u32.to_le_bytes());
        entry.extend_from_slice(&4096u32.to_le_bytes());
        entry.extend_from_slice(&1u16.to_le_bytes()); // num_stripes
        entry.extend_from_slice(&0u16.to_le_bytes()); // sub_stripes
        entry.extend_from_slice(&1u64.to_le_bytes()); // devid
        entry.extend_from_slice(&root_logical.to_le_bytes()); // physical = logical for the test
        entry.extend_from_slice(&[0u8; UUID_LEN]);

        let used = entry.len();
        entry.resize(2048, 0);
        map.parse_system_chunk_array(&entry, used).unwrap();
        (map, device)
    }

    #[test]
    fn find_exact_in_single_leaf() {
        let nodesize = 4096u32;
        let root = 0x10_0000u64;
        let key_a = DiskKey {
            objectid: 1,
            item_type: 1,
            offset: 0,
        };
        let key_b = DiskKey {
            objectid: 2,
            item_type: 2,
            offset: 0,
        };
        let key_c = DiskKey {
            objectid: 3,
            item_type: 3,
            offset: 0,
        };
        let leaf = build_leaf(
            nodesize,
            root,
            &[(key_a, b"AAAA"), (key_b, b"BB"), (key_c, b"CCCCCC")],
        );
        let (map, device) = synth_volume(nodesize, &leaf, root);
        let mut reader: &[u8] = &device;

        let result = find_exact(&mut reader, &map, nodesize, root, &key_b)
            .unwrap()
            .expect("key_b exists");
        let item = result.0.leaf_item(result.1).unwrap();
        let data = result.0.leaf_item_data(item).unwrap();
        assert_eq!(data, b"BB");
    }

    #[test]
    fn find_exact_returns_none_for_absent_key() {
        let nodesize = 4096u32;
        let root = 0x10_0000u64;
        let key_a = DiskKey {
            objectid: 1,
            item_type: 1,
            offset: 0,
        };
        let leaf = build_leaf(nodesize, root, &[(key_a, b"X")]);
        let (map, device) = synth_volume(nodesize, &leaf, root);
        let mut reader: &[u8] = &device;

        let absent = DiskKey {
            objectid: 99,
            item_type: 1,
            offset: 0,
        };
        let result = find_exact(&mut reader, &map, nodesize, root, &absent).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn find_first_ge_matches_target_or_above() {
        let nodesize = 4096u32;
        let root = 0x10_0000u64;
        let keys = [
            DiskKey {
                objectid: 1,
                item_type: 1,
                offset: 0,
            },
            DiskKey {
                objectid: 5,
                item_type: 1,
                offset: 0,
            },
            DiskKey {
                objectid: 9,
                item_type: 1,
                offset: 0,
            },
        ];
        let leaf = build_leaf(
            nodesize,
            root,
            &[(keys[0], b"a"), (keys[1], b"b"), (keys[2], b"c")],
        );
        let (map, device) = synth_volume(nodesize, &leaf, root);
        let mut reader: &[u8] = &device;

        let target = DiskKey {
            objectid: 4,
            item_type: 0,
            offset: 0,
        };
        let result = find_first_ge(&mut reader, &map, nodesize, root, &target)
            .unwrap()
            .expect("should match keys[1]");
        let item = result.0.leaf_item(result.1).unwrap();
        assert_eq!(item.key, keys[1]);
    }

    fn key(objectid: u64) -> DiskKey {
        DiskKey {
            objectid,
            item_type: 1,
            offset: 0,
        }
    }

    /// An interior node at `level` pointing at `ptrs` (separator, child).
    fn build_node(nodesize: u32, bytenr: u64, level: u8, ptrs: &[(DiskKey, u64)]) -> Vec<u8> {
        let mut block = vec![0u8; nodesize as usize];
        block[48..56].copy_from_slice(&bytenr.to_le_bytes());
        block[80..88].copy_from_slice(&1u64.to_le_bytes());
        block[88..96].copy_from_slice(&1u64.to_le_bytes());
        block[96..100].copy_from_slice(&(ptrs.len() as u32).to_le_bytes());
        block[100] = level;
        for (i, (k, child)) in ptrs.iter().enumerate() {
            let at = Header::SIZE + i * KeyPtr::SIZE;
            block[at..at + 8].copy_from_slice(&k.objectid.to_le_bytes());
            block[at + 8] = k.item_type;
            block[at + 9..at + 17].copy_from_slice(&k.offset.to_le_bytes());
            block[at + 17..at + 25].copy_from_slice(&child.to_le_bytes());
            block[at + 25..at + 33].copy_from_slice(&1u64.to_le_bytes());
        }
        let body_csum = crc32c(&block[CSUM_LEN..]);
        block[0..4].copy_from_slice(&body_csum.to_le_bytes());
        block
    }

    /// Lay `blocks` out back to back from `base` in one identity-mapped chunk.
    fn synth_tree(base: u64, blocks: &[Vec<u8>]) -> (ChunkMap, Vec<u8>) {
        let joined = blocks.concat();
        synth_volume(joined.len() as u32, &joined, base)
    }

    /// Root at `base`, leaves A [1, 2] and B [5, 6] behind it.
    fn two_leaf_tree(nodesize: u32, base: u64) -> (ChunkMap, Vec<u8>) {
        let n = u64::from(nodesize);
        let root = build_node(
            nodesize,
            base,
            1,
            &[(key(1), base + n), (key(5), base + 2 * n)],
        );
        let a = build_leaf(nodesize, base + n, &[(key(1), b"1"), (key(2), b"2")]);
        let b = build_leaf(nodesize, base + 2 * n, &[(key(5), b"5"), (key(6), b"6")]);
        synth_tree(base, &[root, a, b])
    }

    #[test]
    fn find_first_ge_moves_to_the_next_leaf() {
        let nodesize = 4096u32;
        let base = 0x10_0000u64;
        let (map, device) = two_leaf_tree(nodesize, base);
        let mut reader: &[u8] = &device;

        // 3 sorts after everything in leaf A, so the answer opens leaf B.
        let (leaf, idx) = find_first_ge(&mut reader, &map, nodesize, base, &key(3))
            .unwrap()
            .expect("key 5 follows");
        assert_eq!(leaf.leaf_item(idx).unwrap().key, key(5));

        let (leaf, idx) = find_first_ge(&mut reader, &map, nodesize, base, &key(2))
            .unwrap()
            .unwrap();
        assert_eq!(leaf.leaf_item(idx).unwrap().key, key(2));

        assert!(find_first_ge(&mut reader, &map, nodesize, base, &key(7))
            .unwrap()
            .is_none());
        assert!(find_exact(&mut reader, &map, nodesize, base, &key(3))
            .unwrap()
            .is_none());
    }

    #[test]
    fn find_first_ge_takes_the_separator_from_a_higher_level() {
        // root [1 -> X, 10 -> Y]; X [1 -> A, 5 -> B]; Y [10 -> C]. Leaf B is
        // the last child of X, so the following leaf comes from the root.
        let nodesize = 4096u32;
        let base = 0x10_0000u64;
        let at = |slot: u64| base + slot * u64::from(nodesize);
        let blocks = [
            build_node(nodesize, base, 2, &[(key(1), at(1)), (key(10), at(2))]),
            build_node(nodesize, at(1), 1, &[(key(1), at(3)), (key(5), at(4))]),
            build_node(nodesize, at(2), 1, &[(key(10), at(5))]),
            build_leaf(nodesize, at(3), &[(key(1), b"1")]),
            build_leaf(nodesize, at(4), &[(key(5), b"5"), (key(6), b"6")]),
            build_leaf(nodesize, at(5), &[(key(10), b"10")]),
        ];
        let (map, device) = synth_tree(base, &blocks);
        let mut reader: &[u8] = &device;

        let (leaf, idx) = find_first_ge(&mut reader, &map, nodesize, base, &key(7))
            .unwrap()
            .expect("key 10 follows");
        assert_eq!(leaf.leaf_item(idx).unwrap().key, key(10));
    }

    #[test]
    fn find_first_ge_refuses_a_separator_that_lies() {
        // The root says leaf B starts at 5, but B holds 2: following it would
        // hand back a key below the target.
        let nodesize = 4096u32;
        let base = 0x10_0000u64;
        let n = u64::from(nodesize);
        let root = build_node(
            nodesize,
            base,
            1,
            &[(key(1), base + n), (key(5), base + 2 * n)],
        );
        let a = build_leaf(nodesize, base + n, &[(key(1), b"1")]);
        let b = build_leaf(nodesize, base + 2 * n, &[(key(2), b"2")]);
        let (map, device) = synth_tree(base, &[root, a, b]);
        let mut reader: &[u8] = &device;

        assert!(matches!(
            find_first_ge(&mut reader, &map, nodesize, base, &key(3)),
            Err(Error::CorruptBtree {
                token: "separator_mismatch",
                ..
            })
        ));
    }

    #[test]
    fn binary_search_leaf_detects_disordered_adjacent_keys() {
        // Build a leaf where keys[0] > keys[1] — a corruption that the
        // pre-B5 binary search would silently traverse. The fix should
        // surface CorruptBtree { token: "key_order" } when the search
        // visits the disordered pair.
        let nodesize = 4096u32;
        let root = 0x10_0000u64;
        let big = DiskKey {
            objectid: 99,
            item_type: 1,
            offset: 0,
        };
        let small = DiskKey {
            objectid: 1,
            item_type: 1,
            offset: 0,
        };
        let leaf = build_leaf(nodesize, root, &[(big, b"X"), (small, b"Y")]);
        let (map, device) = synth_volume(nodesize, &leaf, root);
        let mut reader: &[u8] = &device;

        // Any search that visits both items must trip the order check.
        let probe = DiskKey {
            objectid: 50,
            item_type: 1,
            offset: 0,
        };
        let result = find_exact(&mut reader, &map, nodesize, root, &probe);
        assert!(matches!(
            result,
            Err(Error::CorruptBtree {
                token: "key_order",
                ..
            })
        ));
    }

    #[test]
    fn rejects_corrupted_csum() {
        let nodesize = 4096u32;
        let root = 0x10_0000u64;
        let key_a = DiskKey {
            objectid: 1,
            item_type: 1,
            offset: 0,
        };
        let mut leaf = build_leaf(nodesize, root, &[(key_a, b"X")]);
        // Flip a body byte without updating the csum
        leaf[200] ^= 0xFF;
        let (map, device) = synth_volume(nodesize, &leaf, root);
        let mut reader: &[u8] = &device;

        let result = find_exact(&mut reader, &map, nodesize, root, &key_a);
        assert!(matches!(result, Err(Error::CsumMismatch { .. })));
    }
}
