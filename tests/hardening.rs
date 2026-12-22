//! Crafted-image tests: each starts from a real `mkfs.btrfs` fixture and
//! changes bytes the way a damaged or hostile volume would differ from a good
//! one. Tree blocks are re-checksummed after a change, so a test reaches the
//! check it's about instead of failing on the checksum.

// Integration-test code: panicking on failure (unwrap/expect) is intended.
#![expect(clippy::unwrap_used)]
// The allocation probe below wraps the system allocator.
#![expect(unsafe_code, reason = "a counting global allocator needs unsafe impls")]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    fs::File,
    io::Read,
    path::PathBuf,
};

use lambutter::{Btrfs, Path};

/// Records the largest single allocation each test thread asks for, and
/// refuses the absurd ones so a test can see the request without the machine
/// paying for it.
struct Probe;

thread_local! {
    static LARGEST_REQUEST: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: Every method forwards to `System` with the caller's layout, so the
// allocator contract is `System`'s. The thread-local access is a `Cell` with
// a const initializer, which neither allocates nor panics.
unsafe impl GlobalAlloc for Probe {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST_REQUEST.with(|c| c.set(c.get().max(layout.size())));
        if layout.size() > 1 << 36 {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LARGEST_REQUEST.with(|c| c.set(c.get().max(new_size)));
        if new_size > 1 << 36 {
            return std::ptr::null_mut();
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Probe = Probe;

const NODESIZE: usize = 16384;
const CSUM_LEN: usize = 32;
const HEADER_LEN: usize = 101;
const ITEM_LEN: usize = 25;
const EXTENT_DATA_KEY: u8 = 108;

fn load_image(name: &str) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.extend(["tests", "fixtures", "data", &format!("{name}.img.zst")]);
    let mut out = Vec::new();
    zstd::stream::Decoder::new(File::open(path).unwrap())
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn crc32c(bytes: &[u8]) -> u32 {
    crc::Crc::<u32>::new(&crc::CRC_32_ISCSI).checksum(bytes)
}

/// Store the checksum of the `len`-byte block at `at` in its first four bytes.
fn reseal(img: &mut [u8], at: usize, len: usize, csum_end: usize) {
    let sum = crc32c(&img[at + CSUM_LEN..at + len]);
    img[at..at + 4].copy_from_slice(&sum.to_le_bytes());
    img[at + 4..at + csum_end].fill(0);
}

/// Offsets of the node-sized blocks that are tree blocks: a good checksum
/// over a header that names its own level and item count.
fn tree_blocks(img: &[u8]) -> Vec<usize> {
    (0..img.len() / NODESIZE)
        .map(|i| i * NODESIZE)
        .filter(|&at| {
            let block = &img[at..at + NODESIZE];
            block[..4] == crc32c(&block[CSUM_LEN..]).to_le_bytes()
                && block[CSUM_LEN..].iter().any(|&b| b != 0)
        })
        .collect()
}

fn open(img: &[u8]) -> Result<Btrfs<&[u8]>, lambutter::Error> {
    Btrfs::open(img, img.len() as u64)
}

fn path(p: &str) -> Path<'_> {
    Path::new(p.as_bytes()).unwrap()
}

/// Give the leaf item with key `(objectid, item_type, from)` the offset `to`,
/// in every copy of the block that holds it.
fn move_item(img: &mut [u8], objectid: u64, item_type: u8, from: u64, to: u64) -> usize {
    let mut changed = 0;
    for at in tree_blocks(img) {
        let nritems = u32::from_le_bytes(img[at + 96..at + 100].try_into().unwrap()) as usize;
        if img[at + 100] != 0 || nritems == 0 || HEADER_LEN + nritems * ITEM_LEN > NODESIZE {
            continue;
        }
        for i in 0..nritems {
            let item = at + HEADER_LEN + i * ITEM_LEN;
            let key = (
                u64::from_le_bytes(img[item..item + 8].try_into().unwrap()),
                img[item + 8],
                u64::from_le_bytes(img[item + 9..item + 17].try_into().unwrap()),
            );
            if key == (objectid, item_type, from) {
                img[item + 9..item + 17].copy_from_slice(&to.to_le_bytes());
                reseal(img, at, NODESIZE, 4);
                changed += 1;
            }
        }
    }
    changed
}

#[test]
fn extent_past_the_size_ends_the_file_instead_of_failing_it() {
    // A file whose size ends in a hole, with space preallocated past the size
    // (truncate, then fallocate --keep-size), has an extent item that starts
    // at or past the size. Linux reads it, and so does read_file_at.
    let mut img = load_image("f1_single_uncompressed");
    let mut fs = open(&img).unwrap();
    let objectid = fs.resolve(path("/hello.txt")).unwrap().objectid();
    let size = fs.read_file(path("/hello.txt")).unwrap().len();
    drop(fs);

    assert!(move_item(&mut img, objectid, EXTENT_DATA_KEY, 0, 1 << 20) > 0);
    let mut fs = open(&img).unwrap();
    let data = fs.read_file(path("/hello.txt")).unwrap();
    assert_eq!(data, vec![0u8; size]);
}

/// Flip a byte in the body of a tree block, leaving its checksum stale.
fn damage(img: &mut [u8], at: usize) {
    img[at + 4096] ^= 0xFF;
}

/// Pairs of tree blocks with identical contents: DUP metadata keeps two
/// copies of every block, and mkfs writes the same bytes to both.
fn mirrored_blocks(img: &[u8]) -> Vec<(usize, usize)> {
    let mut by_content = std::collections::HashMap::<&[u8], Vec<usize>>::new();
    for at in tree_blocks(img) {
        by_content
            .entry(&img[at..at + NODESIZE])
            .or_default()
            .push(at);
    }
    let mut pairs: Vec<(usize, usize)> = by_content
        .into_values()
        .filter(|at| at.len() == 2)
        .map(|at| (at[0], at[1]))
        .collect();
    pairs.sort_unstable();
    pairs
}

fn read_everything(img: &[u8]) -> Result<Vec<Vec<u8>>, lambutter::Error> {
    let mut fs = open(img)?;
    Ok(vec![
        fs.read_file(path("/dup-test.txt"))?,
        fs.read_file(path("/sub/nested.txt"))?,
    ])
}

#[test]
fn a_damaged_copy_of_a_dup_block_falls_back_to_the_other() {
    let mut img = load_image("f5_dup_metadata");
    let good = read_everything(&img).unwrap();
    let pairs = mirrored_blocks(&img);
    assert!(
        pairs.len() > 3,
        "DUP metadata is mirrored: {} pairs",
        pairs.len()
    );

    // Damage one copy of every block. Whichever copy the reader tries first,
    // the other one is good.
    for &(first, _) in &pairs {
        damage(&mut img, first);
    }
    assert_eq!(read_everything(&img).unwrap(), good);
}

#[test]
fn a_block_damaged_in_every_copy_still_reports_the_checksum() {
    let mut img = load_image("f5_dup_metadata");
    for (first, second) in mirrored_blocks(&img) {
        damage(&mut img, first);
        damage(&mut img, second);
    }
    let err = read_everything(&img).unwrap_err();
    assert!(
        matches!(err, lambutter::Error::CsumMismatch { .. }),
        "{err:?}"
    );
}

const INODE_ITEM_KEY: u8 = 1;

/// Set the size in the inode item of `objectid`.
fn set_inode_size(img: &mut [u8], objectid: u64, size: u64) {
    let mut changed = 0;
    for at in tree_blocks(img) {
        let nritems = u32::from_le_bytes(img[at + 96..at + 100].try_into().unwrap()) as usize;
        if img[at + 100] != 0 || nritems == 0 || HEADER_LEN + nritems * ITEM_LEN > NODESIZE {
            continue;
        }
        for i in 0..nritems {
            let item = at + HEADER_LEN + i * ITEM_LEN;
            let id = u64::from_le_bytes(img[item..item + 8].try_into().unwrap());
            if (id, img[item + 8]) == (objectid, INODE_ITEM_KEY) {
                let data = u32::from_le_bytes(img[item + 17..item + 21].try_into().unwrap());
                let size_at = at + HEADER_LEN + data as usize + 16;
                img[size_at..size_at + 8].copy_from_slice(&size.to_le_bytes());
                reseal(img, at, NODESIZE, 4);
                changed += 1;
            }
        }
    }
    assert!(changed > 0, "the fixture holds the inode item");
}

/// Read `/hello.txt` after raising its size to `claim`, and report the result
/// with the largest single allocation the read asked for.
fn read_with_claimed_size(claim: u64) -> (Result<usize, lambutter::Error>, usize) {
    let mut img = load_image("f1_single_uncompressed");
    let objectid = open(&img)
        .unwrap()
        .resolve(path("/hello.txt"))
        .unwrap()
        .objectid();
    set_inode_size(&mut img, objectid, claim);
    let mut fs = open(&img).unwrap();
    LARGEST_REQUEST.with(|c| c.set(0));
    let read = fs.read_file(path("/hello.txt")).map(|data| data.len());
    (read, LARGEST_REQUEST.with(Cell::get))
}

#[test]
fn a_huge_claimed_size_doesnt_drive_the_up_front_reservation() {
    // A few bytes of inode make the size 244 GiB with one small extent to
    // back it. The reader used to reserve the whole claim before reading.
    let (read, largest) = read_with_claimed_size(261_977_014_271);
    assert!(read.is_err(), "{read:?}");
    assert!(largest < 1 << 22, "asked for {largest} bytes at once");
}

#[test]
fn a_moderate_claim_with_nothing_behind_it_is_refused_before_it_is_reserved() {
    // 200 MiB of zeros claimed by a file of a few bytes: below any cap on the
    // size alone, but nothing on disk backs it.
    let (read, largest) = read_with_claimed_size(200 << 20);
    assert!(read.is_err(), "{read:?}");
    assert!(largest < 1 << 22, "asked for {largest} bytes at once");
}
