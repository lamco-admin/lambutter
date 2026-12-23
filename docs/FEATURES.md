# lambutter — Feature Inventory

**Purpose:** exhaustive, audit-friendly enumeration of what lambutter
implements, what it deliberately omits, and the rationale for each
choice. Update at every minor version bump.

**Current as of the 0.5 series plus the changes in `CHANGELOG.md` under `[Unreleased]`.** Companion to:
- `SPEC-LAMBUTTER.md` (design spec — what we *intend* to do)
- `SUPPORTED-SCENARIOS.md` (real-world btrfs config matrix — what
  *works* in practice)
- `TESTING-AND-FUZZING-PLAN.md` (test posture for each feature)

---

## 1. On-disk format coverage

### 1.1 Superblock

| Capability | Status | Implementation site |
|---|---|---|
| Parse all four canonical superblock locations (0x10000, 0x4000000, 0x4000000000, 0x4000000000000) | ✓ | `src/superblock.rs::load` |
| CRC32C body checksum verification | ✓ | `src/superblock.rs::load` |
| Highest-generation-among-valid-copies selection | ✓ | `src/superblock.rs::load` |
| Reject bad magic | ✓ | `BadSuperblock(BadMagic)` |
| Reject bad csum | ✓ | `BadSuperblock(BadCsum)` |
| Reject unsupported csum_type (xxhash / sha256 / blake2), read before the CRC32C check | ✓ | `UnsupportedChecksum("csum_xxhash" / "csum_sha256" / "csum_blake2")` |
| Reject unsupported INCOMPAT flags (ZONED, EXTENT_TREE_V2, RAID_STRIPE_TREE, REMAP_TREE) and any unknown bit | ✓ | `UnsupportedFeature("feat_zoned" / "feat_extent_tree_v2" / "feat_raid_stripe_tree" / "feat_remap_tree" / "feat_unknown_incompat")` |
| In-flight superblock flags (bits 35 to 41: changing fsid, block group tree, checksums) | read as they stand | Linux refuses these; lambutter opens them and reads the trees as they are on disk |
| Reject bad geometry (sectorsize / nodesize outside power-of-two range) | ✓ | `BadSuperblock(BadGeometry)` |
| Embedded `sys_chunk_array` bootstrap | ✓ | `src/chunk_tree.rs::parse_system_chunk_array` |

### 1.2 Chunk tree (logical → physical address resolution)

| Capability | Status | Notes |
|---|---|---|
| Two-phase bootstrap (sys_chunk_array first, then full chunk-tree walk) | ✓ | `src/chunk_tree.rs::populate_from_chunk_tree` |
| `SINGLE` profile | ✓ | `pick_stripe` |
| `DUP` profile | ✓ | mkfs.btrfs default for SSDs |
| `RAID1` profile | ✓ | The copy on the device being read (0.5.0) |
| `RAID1C3` profile | ✓ | 3-copy mirror |
| `RAID1C4` profile | ✓ | 4-copy mirror |
| `RAID0` profile | ✓ (rejected) | `UnsupportedProfile("prof_raid0")` |
| `RAID10` profile | ✓ (rejected) | `UnsupportedProfile("prof_raid10")` |
| `RAID5` profile | ✓ (rejected) | `UnsupportedProfile("prof_raid5")` |
| `RAID6` profile | ✓ (rejected) | `UnsupportedProfile("prof_raid6")` |
| Multi-device filesystems | ✓ (0.5.0) | Each chunk is read from the stripe whose `devid` matches the superblock's `dev_item.devid`; a chunk with no copy on this device is `UnsupportedProfile("prof_other_device")` |
| fscrypt markers | ✓ (rejected, 0.5.0) | An extent with a non-zero `encryption` byte or a directory entry with `BTRFS_FT_ENCRYPTED` is `UnsupportedFeature("feat_encryption")` |

### 1.3 B-tree walker (generic across chunk / root / fs / extent / log / csum / free-space / uuid / quota)

| Capability | Status | Notes |
|---|---|---|
| Interior node parsing (binary-search across child pointers) | ✓ | `src/btree.rs` |
| Leaf node parsing (binary-search across items) | ✓ | `src/btree.rs` |
| Metadata-block CRC32C verification on every read | ✓ | `src/btree.rs::read_tree_block` |
| Bounded recursion (`MAX_TREE_DEPTH = 16`) | ✓ | Protects against malformed-tree DOS |
| `find_exact` (exact-key match) | ✓ | `src/btree.rs::find_exact` |
| `find_first_ge` (first key >= target), continuing into the next leaf when the target sorts after every item in the leaf reached | ✓ | `src/btree.rs::find_first_ge` |
| Cross-leaf iteration (re-descend pattern) | ✓ | Three call sites: chunk_tree, dir, file. 0.3.1 and earlier stopped the search at a leaf end, so iteration ended early across a key gap (fixture F10) |

### 1.4 Root tree

| Capability | Status | Notes |
|---|---|---|
| ROOT_TREE walk | ✓ | `src/root_tree.rs::lookup_root_item` |
| OID-6 default-subvol DIR_ITEM `"default"` resolution | ✓ | The Snapper/openSUSE rollback path |
| Fallback to superblock `root_dir_objectid` | ✓ | When DIR_ITEM "default" missing |
| Fallback to `FS_TREE_OBJECTID` (= 5) | ✓ | Default-default subvolume |
| Open a chosen subvolume by id or path, as `subvolid=` and `subvol=` mount it | ✓ | `Btrfs::open_subvol_id`, `Btrfs::open_subvol_path`; fixture F12 |
| DIR_ITEM hash with seed 0xFFFF_FFFE | ✓ | `src/root_tree.rs::name_hash` — table-driven CRC32C with reflected seed |

### 1.5 FS tree (per-subvolume path resolution)

| Capability | Status | Notes |
|---|---|---|
| `/`-separated path component walking | ✓ | `src/resolve.rs::resolve_path` |
| DIR_ITEM lookup by `(parent_inode, DIR_ITEM_KEY, name_hash)` | ✓ | Standard btrfs name lookup |
| DIR_ITEM hash-collision handling (walk packed DirEntry tail) | ✓ | Real-world: collisions are rare but happen |
| INODE_ITEM parse | ✓ | `src/format/repr.rs::InodeItem` |
| Symlink target reading via `read_link` API | ✓ (v0.1.1) | `src/file.rs::read_link` |
| Symlink-follow during path resolution | ✗ (deliberate) | Caller's responsibility — see CONSUMER-GUIDE §3 |
| Cross into a subvolume a directory entry names (`ROOT_ITEM` location linked by `ROOT_REF`) | ✓ | `src/resolve.rs::entry_target`; paths and listings cross the way a Linux mount of the parent shows them (fixture F12) |
| A snapshot's copy of a nested subvolume's entry | ✓ | Reads as an empty directory, as Linux shows it (fixture F12) |

### 1.6 EXTENT_DATA (file content)

| Capability | Status | Notes |
|---|---|---|
| Inline extents | ✓ | Small files fit entirely in INODE_ITEM |
| Regular extents (incl. holes) | ✓ | `src/file.rs::apply_extent` |
| Prealloc extents (zero-fill) | ✓ | fallocate(2)-style preallocated ranges |
| `NO_HOLES` gap zero-fill | ✓ | Modern btrfs default; sparse-file handling |

### 1.7 Compression

| Algorithm | Status | Crate | Feature gate | Binary cost |
|---|---|---|---|---|
| zstd | ✓ | `ruzstd 0.9` (`no_std`) | `zstd` (default) | ~30 KiB |
| zlib | ✓ | `miniz_oxide 0.9` (`no_std`) | `zlib` | ~15 KiB |
| LZO (LZO1X-1) | ✓ (v0.1.1) | `lzokay 2.0` (`no_std`) | `lzo` | ~10 KiB |

Output is capped at `MAX_DECOMPRESSED_EXTENT_BYTES = 16 MiB` for any
single extent (DOS protection — a malformed compressed extent could
otherwise claim unbounded output size).

---

## 2. Public API surface

```rust
pub struct Btrfs<R: BlockRead> { /* opaque */ }

impl<R: BlockRead> Btrfs<R> {
    pub fn open(reader: R, device_size_bytes: u64) -> Result<Self>;
    pub fn open_subvol_id(reader: R, device_size_bytes: u64, id: u64) -> Result<Self>;
    pub fn open_subvol_path(reader: R, device_size_bytes: u64, path: Path<'_>) -> Result<Self>;
    pub fn subvolume(&self) -> u64;
    pub fn resolve(&mut self, path: Path<'_>) -> Result<Inode>;
    pub fn metadata(&mut self, inode: &Inode) -> Result<Metadata>;
    pub fn read_file(&mut self, path: Path<'_>) -> Result<Vec<u8>>;
    pub fn read_file_at(&mut self, inode: &Inode, offset: u64, buf: &mut [u8]) -> Result<usize>;
    pub fn read_link(&mut self, path: Path<'_>) -> Result<Vec<u8>>;
    pub fn read_dir(&mut self, path: Path<'_>) -> Result<Vec<DirEntry>>;
}

pub trait BlockRead {
    type Error: Debug;
    fn read_at(&mut self, offset_bytes: u64, buf: &mut [u8]) -> Result<(), Self::Error>;
}

pub struct Inode { /* opaque: subvolume and inode number */ }
impl Inode { pub fn objectid(&self) -> u64; pub fn subvolume(&self) -> u64; }
pub struct Metadata { pub size, pub nbytes, pub nlink, pub mode, pub uid, pub gid, pub generation }
#[non_exhaustive]
pub struct DirEntry { pub name: Vec<u8>, pub inode_number: u64, pub kind_byte: u8, pub inode: Inode }
pub struct Path<'a> { /* opaque */ }
#[non_exhaustive] pub enum Error { /* see error.rs */ }
#[non_exhaustive] pub enum SuperblockReason { /* sub-enum of Error::BadSuperblock */ }
#[non_exhaustive] pub enum SliceReadError { /* the `&[u8]` reader's errors */ }
```

Public API is `#[deny(missing_docs)]` — every public item has a doc
comment.

---

## 3. Error vocabulary

Every error variant carries a stable `&'static str` token for
log-grep consumers. The full vocabulary:

| Variant | Token(s) | Recoverable? |
|---|---|---|
| `Io { token, offset }` | `read_at_failed`, `out_of_bounds`, … (caller-defined via `BlockRead::Error`) | Caller-dependent |
| `BadSuperblock(BadMagic)` | — | Not recoverable on this volume |
| `BadSuperblock(BadCsum)` | — | All four copies corrupt |
| `BadSuperblock(GenerationSkew)` | — | Half-written superblock during prior crash |
| `BadSuperblock(NoValidCopy)` | — | Catastrophic |
| `BadSuperblock(UnsupportedCsumType)` | — | Use a newer lambutter (if added) or different volume |
| `BadSuperblock(UnsupportedIncompat)` | — | INCOMPAT flag we don't implement |
| `BadSuperblock(BadGeometry)` | — | sectorsize / nodesize outside supported range |
| `UnsupportedFeature(token)` | feature name (e.g. `"feat_zoned"`, `"feat_unknown_incompat"`) | Out of scope |
| `UnsupportedProfile(token)` | `prof_raid0`, `prof_raid10`, `prof_raid5`, `prof_raid6`, `prof_other_device`, `prof_no_stripes`, `prof_unknown` | By design |
| `UnsupportedChecksum(token)` | `csum_xxhash`, `csum_sha256`, `csum_blake2`, `csum_unknown` | By design: only crc32c is implemented |
| `CsumMismatch { logical }` | — | Disk corruption at that bytenr |
| `CorruptBtree { token, logical }` | `key_order`, `separator_mismatch`, `dir_entry_location`, `root_ref_short`, `item_region_overflow`, `child_count`, `depth_limit` | Disk corruption or malicious input |
| `NotFound` | — | Caller should check; not always an error |
| `NotARegularFile` | — | Path resolves to dir/symlink/special; caller should use the right API |
| `NotADirectory` | n/a | `read_dir` on a regular file, a symlink (even one that points at a directory) or a special file. Read the link with `read_link` and list its target |
| `NotASymlink` | — | `read_link` called on non-symlink |
| `NotASubvolume` | — | `open_subvol_path` given a path that isn't a subvolume root, which a `subvol=` mount refuses too |
| `BadCompression { algorithm }` | `comp_zlib`, `comp_lzo`, `comp_zstd` | Disk corruption or unsupported variant |
| `OutOfMemory { token }` | allocation-site name | Caller should report and degrade gracefully |

---

## 4. Non-features (deliberate omissions)

These are *not* bugs and will not be implemented in the 0.5.x line:

| Item | Why deferred / rejected |
|---|---|
| Write support | Crate is read-only by construction — non-negotiable design property |
| Snapshot enumeration (listing every subvolume) | Not needed to boot: open the one a `subvol=` or `subvolid=` names |
| Free-space-tree walk (FREE_SPACE_INFO) | Skipped — never needed for content reads |
| Log-tree replay | Not needed for a consistent read: after a crash the last committed tree is intact, and lambutter reads it, as `ro,rescue=nologreplay` does. Changes fsynced after that commit are not visible. A plain Linux `ro` mount refuses such a filesystem ("log replay required on RO media") |
| Checksum types other than crc32c | Refused (`csum_xxhash`, `csum_sha256`, `csum_blake2`). No installer or distribution default uses them |
| UUID-tree access | Not needed for read path |
| Quota-tree access | Not needed for read path |
| Data-block CSUM_TREE verification | Not implemented. Metadata-block checksums are verified; file data isn't, so a damaged data byte reads back as good data where Linux returns `EIO` |
| Hardware-accelerated CRC32C (SSE 4.2 / ARMv8 CRC) | Software-only by default; can be added behind a feature flag |
| Reading encrypted btrfs (`fscrypt` per-file encryption) | Not in mainline Linux; its markers are refused (0.5.0) |
| LZ4 / xz / brotli extent decoding | Not in btrfs format spec — only zstd/zlib/LZO are valid |
| Generic `BlockWrite` trait | Crate is read-only |
| File modification time / extended attributes (xattr) | Out of scope for v0.3.x — kernel-load consumers don't need them |
| ACL reading | Out of scope — same reason |

---

## 5. Resource bounds

All bounds are constants in `src/format/constants.rs` so an audit
reader can verify them in one place.

| Bound | Value | Purpose |
|---|---|---|
| `MAX_TREE_DEPTH` | 16 | DoS protection — malicious tree can't recurse unboundedly |
| `MAX_DECOMPRESSED_EXTENT_BYTES` | 16 MiB | DoS protection — claim-output-size-much-larger-than-input attack |
| Sectorsize range | 4 KiB ≤ N ≤ 65 KiB | Spec range; outside → `BadGeometry` |
| Nodesize range | 4 KiB ≤ N ≤ 65 KiB | Spec range; outside → `BadGeometry` |
| `name_hash` algorithm | CRC32C w/ seed `0xFFFF_FFFE`, reflected | Btrfs spec — hardcoded, not tunable |

---

## 6. Test posture

See `TESTING-AND-FUZZING-PLAN.md` for the full strategy. Summary:

| Layer | Coverage |
|---|---|
| A — Host unit tests | 36 tests, all modules |
| B — Fixture-based oracle | 10 `mkfs.btrfs`-generated fixtures (F1 SINGLE, F2 zstd, F3 zlib, F4 LZO, F5 DUP+SINGLE, F8 NO_HOLES, F9 symlinks, F10 multi-leaf extents and directory, F11 LZO segments, smoke) |
| C — Fuzz harnesses | 5 cargo-fuzz targets, 1-hour smoke run zero crashes |
| D — Live host validation | `examples/inspect.rs` against live openSUSE Tumbleweed sda2 — 6 paths, all sha256-byte-identical to kernel oracle |
| E — Embedded-context live validation | Linked into LamBoot v0.9.1; live UEFI boot of openSUSE Tumbleweed VM 102 with full boot-trust.log audit chain |

---

## 7. Audit hooks (downstream consumer interest)

For audit consumers needing reproducible-build-style attribution:

| Hook | Where |
|---|---|
| Source revision pin | `Cargo.toml` `version = "X.Y.Z"` + git tag |
| Crate version in trust logs | Downstream embeds via backend-tag string (e.g. LamBoot uses `lambutter@0.3.0-path`) |
| Per-extent compression algorithm | Surfaced in `Error::BadCompression { algorithm }` on decode failure; readable from EXTENT_DATA item field on success (not currently exposed via public API — could add for full audit if needed) |
| sha256 of file content | Caller's responsibility — lambutter only produces bytes |
| sha256 of metadata-block content | Internal — verified on read, not exposed |

---

## 8. Change log

- 2026-05-25: Initial features doc. Captures v0.1.1 + live-validation
  state (LamBoot integration through VM 102 case study).
