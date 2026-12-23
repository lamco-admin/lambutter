//! A filesystem with `EXTENT_TREE_V2` set (incompat bit 13) is refused like the
//! other layouts this crate doesn't read. No `mkfs.btrfs` build that
//! distributions ship can make one, so the bit is set by hand on a real image
//! and the superblock checksum is recomputed.
//!
//! The superblock flags that mark an offline conversion in flight (bits 35 to
//! 41) are read as they stand, though Linux refuses them: the same patching
//! shows lambutter opens and reads such an image.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code may panic on failure"
)]

use std::{fs::File, io::Read, path::PathBuf};

use lambutter::{Btrfs, Error};

const SUPERBLOCK: usize = 0x10000;
const INCOMPAT: usize = SUPERBLOCK + 188;
const FLAGS: usize = SUPERBLOCK + 56;

fn load_image(name: &str) -> Vec<u8> {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests/fixtures/data");
    p.push(format!("{name}.img.zst"));
    let mut out = Vec::new();
    zstd::stream::Decoder::new(File::open(p).expect("fixture"))
        .expect("decode fixture")
        .read_to_end(&mut out)
        .expect("read fixture");
    out
}

fn with_bit(mut img: Vec<u8>, at: usize, bit: u32) -> Vec<u8> {
    let flags = u64::from_le_bytes(img[at..at + 8].try_into().unwrap()) | 1 << bit;
    img[at..at + 8].copy_from_slice(&flags.to_le_bytes());
    let sum =
        crc::Crc::<u32>::new(&crc::CRC_32_ISCSI).checksum(&img[SUPERBLOCK + 32..SUPERBLOCK + 4096]);
    img[SUPERBLOCK..SUPERBLOCK + 4].copy_from_slice(&sum.to_le_bytes());
    img
}

fn with_incompat_bit(img: Vec<u8>, bit: u32) -> Vec<u8> {
    with_bit(img, INCOMPAT, bit)
}

#[test]
fn extent_tree_v2_is_refused_like_the_other_unfinished_layouts() {
    let img = with_incompat_bit(load_image("f1_single_uncompressed"), 13);
    let opened = Btrfs::open(img.as_slice(), img.len() as u64);
    assert!(
        matches!(
            opened,
            Err(Error::UnsupportedFeature("feat_extent_tree_v2"))
        ),
        "extent-tree-v2 was accepted: {:?}",
        opened.map(|_| ())
    );
}

#[test]
fn the_other_unfinished_layouts_keep_their_own_tokens() {
    for (bit, token) in [
        (12, "feat_zoned"),
        (14, "feat_raid_stripe_tree"),
        (17, "feat_remap_tree"),
        (18, "feat_unknown_incompat"),
    ] {
        let img = with_incompat_bit(load_image("f1_single_uncompressed"), bit);
        let opened = Btrfs::open(img.as_slice(), img.len() as u64);
        assert_eq!(
            opened.map(|_| ()),
            Err(Error::UnsupportedFeature(token)),
            "bit {bit}"
        );
    }
}

#[test]
fn in_flight_superblock_flags_are_read_as_is() {
    // Bits 35 to 41: changing fsid, changing block group tree, changing csums,
    // and the bits Linux reserves around them.
    for bit in 35..=41 {
        let img = with_bit(load_image("f1_single_uncompressed"), FLAGS, bit);
        let mut fs = Btrfs::open(img.as_slice(), img.len() as u64).expect("opens");
        assert!(!fs
            .read_dir(lambutter::Path::new(b"/").unwrap())
            .unwrap()
            .is_empty());
    }
}
