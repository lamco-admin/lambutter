//! Crafted-image tests: each starts from a real `mkfs.btrfs` fixture and
//! changes bytes the way a damaged or hostile volume would differ from a good
//! one. Tree blocks are re-checksummed after a change, so a test reaches the
//! check it's about instead of failing on the checksum.

// Integration-test code: panicking on failure (unwrap/expect) is intended.
#![expect(clippy::unwrap_used, clippy::expect_used)]

use std::{fs::File, io::Read, path::PathBuf};

use lambutter::{Btrfs, Path};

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
