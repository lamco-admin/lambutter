// Copyright 2025-2026 Lamco Development LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! Superblock loader + validator.
//!
//! Reads all four canonical superblock locations, validates each, and
//! selects the highest-generation valid copy. spec: BTRFS-FORMAT-READONLY-
//! REFERENCE §4.

use alloc::vec;

use crate::{
    block_read::BlockRead,
    checksum::verify_crc32c,
    error::{Error, Result, SuperblockReason},
    format::{
        constants::{
            BTRFS_MAGIC, CSUM_TYPE_BLAKE2, CSUM_TYPE_CRC32C, CSUM_TYPE_SHA256, CSUM_TYPE_XXHASH,
            MAX_NODE_SIZE, MAX_SECTOR_SIZE, MIN_NODE_SIZE, MIN_SECTOR_SIZE, SUPERBLOCK_OFFSETS,
            SUPERBLOCK_PRIMARY_OFFSET, SUPERBLOCK_SIZE,
        },
        flags::IncompatFlags,
        repr::Superblock,
    },
};

/// Outcome of attempting to load and validate the superblock from a single
/// canonical location.
#[derive(Debug)]
enum CopyOutcome {
    Valid(Superblock),
    BadMagic,
    BadCsum,
    UnsupportedCsumType(&'static str),
    UnsupportedIncompat(&'static str),
    BadGeometry,
    IoError,
}

/// Load and validate the superblock by trying each canonical location and
/// picking the highest-generation valid copy.
pub(crate) fn load<R: BlockRead>(reader: &mut R, device_size_bytes: u64) -> Result<Superblock> {
    let mut last_specific_reason: Option<SuperblockReason> = None;
    let mut unsupported_csum: Option<&'static str> = None;
    let mut best: Option<Superblock> = None;

    for offset in SUPERBLOCK_OFFSETS {
        // Per spec §4: the third and fourth copies are present only if the
        // device is large enough. Don't probe past EOD; that's a normal
        // condition, not an error.
        if offset >= device_size_bytes {
            continue;
        }

        match try_load_one(reader, offset) {
            // A valid primary is the filesystem. A copy can outlive the
            // filesystem that wrote it: reformatting a device leaves the
            // old far copies behind, and their generation can be higher.
            CopyOutcome::Valid(sb) if offset == SUPERBLOCK_PRIMARY_OFFSET => return Ok(sb),
            CopyOutcome::Valid(sb) => match &best {
                None => best = Some(sb),
                Some(current) if sb.generation > current.generation => best = Some(sb),
                _ => {}
            },
            CopyOutcome::BadMagic => {
                last_specific_reason.get_or_insert(SuperblockReason::BadMagic);
            }
            CopyOutcome::BadCsum => {
                last_specific_reason.get_or_insert(SuperblockReason::BadCsum);
            }
            CopyOutcome::UnsupportedCsumType(token) => {
                // Every copy of a real xxhash/sha256/blake2 filesystem says
                // the same, so this surfaces below. A damaged csum_type field
                // in one copy can't be verified either, so a valid crc32c copy
                // elsewhere still wins.
                unsupported_csum.get_or_insert(token);
            }
            CopyOutcome::UnsupportedIncompat(token) => {
                return Err(Error::UnsupportedFeature(token));
            }
            CopyOutcome::BadGeometry => {
                last_specific_reason.get_or_insert(SuperblockReason::BadGeometry);
            }
            CopyOutcome::IoError => {
                // Continue to the next copy on transient I/O.
            }
        }
    }

    if let Some(sb) = best {
        return Ok(sb);
    }
    if let Some(token) = unsupported_csum {
        return Err(Error::UnsupportedChecksum(token));
    }
    Err(Error::BadSuperblock(
        last_specific_reason.unwrap_or(SuperblockReason::NoValidCopy),
    ))
}

fn try_load_one<R: BlockRead>(reader: &mut R, offset: u64) -> CopyOutcome {
    let mut buf = vec![0u8; SUPERBLOCK_SIZE];
    if reader.read_at(offset, &mut buf).is_err() {
        return CopyOutcome::IoError;
    }

    let Some(sb) = Superblock::parse(&buf) else {
        return CopyOutcome::BadMagic;
    };

    if sb.magic != BTRFS_MAGIC {
        return CopyOutcome::BadMagic;
    }

    // The superblock's own checksum uses csum_type, so the type comes first:
    // a CRC32C check of an xxhash, sha256 or blake2 superblock always fails.
    match sb.csum_type {
        CSUM_TYPE_CRC32C => {}
        CSUM_TYPE_XXHASH => return CopyOutcome::UnsupportedCsumType("csum_xxhash"),
        CSUM_TYPE_SHA256 => return CopyOutcome::UnsupportedCsumType("csum_sha256"),
        CSUM_TYPE_BLAKE2 => return CopyOutcome::UnsupportedCsumType("csum_blake2"),
        _ => return CopyOutcome::UnsupportedCsumType("csum_unknown"),
    }

    // Csum verification covers everything past the 32-byte csum field.
    let body_offset = Superblock::body_offset_for_csum();
    if !verify_crc32c(&buf[body_offset..], &sb.csum) {
        return CopyOutcome::BadCsum;
    }

    if sb.incompat_flags & !IncompatFlags::all().bits() != 0 {
        return CopyOutcome::UnsupportedIncompat("feat_unknown_incompat");
    }
    let rejected =
        IncompatFlags::from_bits_retain(sb.incompat_flags).intersection(IncompatFlags::rejected());
    if rejected.contains(IncompatFlags::ZONED) {
        return CopyOutcome::UnsupportedIncompat("feat_zoned");
    }
    if rejected.contains(IncompatFlags::EXTENT_TREE_V2) {
        return CopyOutcome::UnsupportedIncompat("feat_extent_tree_v2");
    }
    if rejected.contains(IncompatFlags::RAID_STRIPE_TREE) {
        return CopyOutcome::UnsupportedIncompat("feat_raid_stripe_tree");
    }
    if rejected.contains(IncompatFlags::REMAP_TREE) {
        return CopyOutcome::UnsupportedIncompat("feat_remap_tree");
    }

    if !is_pow2_in_range(sb.sectorsize, MIN_SECTOR_SIZE, MAX_SECTOR_SIZE)
        || !is_pow2_in_range(sb.nodesize, MIN_NODE_SIZE, MAX_NODE_SIZE)
    {
        return CopyOutcome::BadGeometry;
    }

    // Each copy records where it lives. One that names another place was
    // copied there, not written there.
    if sb.bytenr != offset {
        return CopyOutcome::BadGeometry;
    }

    // The array is a fixed 2,048 bytes, and the size says how much is used.
    if sb.sys_chunk_array_size as usize > sb.sys_chunk_array.len() {
        return CopyOutcome::BadGeometry;
    }

    CopyOutcome::Valid(sb)
}

#[inline]
fn is_pow2_in_range(value: u32, min: u32, max: u32) -> bool {
    value >= min && value <= max && value.is_power_of_two()
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::{
        block_read::BlockRead,
        checksum::crc32c,
        format::constants::{CSUM_LEN, FSID_LEN, SUPERBLOCK_PRIMARY_OFFSET},
    };

    fn build_minimal_valid_sb() -> [u8; SUPERBLOCK_SIZE] {
        let mut sb = [0u8; SUPERBLOCK_SIZE];

        // fsid (any non-zero value)
        sb[CSUM_LEN..CSUM_LEN + FSID_LEN].copy_from_slice(&[0xAA; FSID_LEN]);

        // bytenr: where this SB lives on disk
        sb[48..56].copy_from_slice(&SUPERBLOCK_PRIMARY_OFFSET.to_le_bytes());

        // magic
        sb[64..72].copy_from_slice(&BTRFS_MAGIC.to_le_bytes());

        // generation
        sb[72..80].copy_from_slice(&1u64.to_le_bytes());

        // root, chunk_root, log_root: any non-zero
        sb[80..88].copy_from_slice(&0x10_0000u64.to_le_bytes());
        sb[88..96].copy_from_slice(&0x20_0000u64.to_le_bytes());
        sb[96..104].copy_from_slice(&0u64.to_le_bytes());

        // total_bytes (just needs to be plausible)
        sb[112..120].copy_from_slice(&(1u64 << 30).to_le_bytes());
        sb[120..128].copy_from_slice(&(1u64 << 20).to_le_bytes());

        // root_dir_objectid = 6 (BTRFS_ROOT_TREE_DIR_OBJECTID)
        sb[128..136].copy_from_slice(&6u64.to_le_bytes());

        // num_devices = 1
        sb[136..144].copy_from_slice(&1u64.to_le_bytes());

        // sectorsize, nodesize, leafsize, stripesize: 4096
        sb[144..148].copy_from_slice(&4096u32.to_le_bytes());
        sb[148..152].copy_from_slice(&16384u32.to_le_bytes());
        sb[152..156].copy_from_slice(&16384u32.to_le_bytes());
        sb[156..160].copy_from_slice(&4096u32.to_le_bytes());

        // sys_chunk_array_size = 0 (we'll populate when chunk tree work begins)
        sb[160..164].copy_from_slice(&0u32.to_le_bytes());

        // chunk_root_generation = 1
        sb[164..172].copy_from_slice(&1u64.to_le_bytes());

        // compat_flags / compat_ro_flags / incompat_flags = 0 (all-tolerable)
        sb[172..180].copy_from_slice(&0u64.to_le_bytes());
        sb[180..188].copy_from_slice(&0u64.to_le_bytes());
        sb[188..196].copy_from_slice(&0u64.to_le_bytes());

        // csum_type = CRC32C (= 0); already zero-initialized.

        // root_level / chunk_root_level / log_root_level = 0; already zero.

        // Compute and write csum over body (everything past the 32-byte csum field)
        let body_csum = crc32c(&sb[CSUM_LEN..]);
        sb[0..4].copy_from_slice(&body_csum.to_le_bytes());
        // Bytes 4..32 of csum field stay zero (CRC32C uses only the first 4)

        sb
    }

    #[test]
    fn loads_minimal_valid_sb_from_primary() {
        let sb_bytes = build_minimal_valid_sb();
        // Synthesize a "device" with the SB at the primary offset.
        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        let sb = load(&mut reader, device_size).expect("valid superblock should load");
        assert_eq!(sb.magic, BTRFS_MAGIC);
        assert_eq!(sb.sectorsize, 4096);
        assert_eq!(sb.nodesize, 16384);
        assert_eq!(sb.csum_type, CSUM_TYPE_CRC32C);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut sb_bytes = build_minimal_valid_sb();
        sb_bytes[64..72].copy_from_slice(&0xDEAD_BEEF_DEAD_BEEFu64.to_le_bytes());
        // Re-csum
        let body_csum = crc32c(&sb_bytes[CSUM_LEN..]);
        sb_bytes[0..4].copy_from_slice(&body_csum.to_le_bytes());

        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        assert!(matches!(
            load(&mut reader, device_size),
            Err(Error::BadSuperblock(SuperblockReason::BadMagic))
        ));
    }

    #[test]
    fn rejects_bad_csum() {
        let mut sb_bytes = build_minimal_valid_sb();
        sb_bytes[100] ^= 0xFF; // perturb body without re-csum

        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        assert!(matches!(
            load(&mut reader, device_size),
            Err(Error::BadSuperblock(SuperblockReason::BadCsum))
        ));
    }

    #[test]
    fn system_chunk_array_size_past_the_array_is_refused() {
        // A valid checksum over a size the 2,048-byte array can't hold. The
        // chunk parser used to take it as the bound for each entry's stripes.
        let mut sb_bytes = build_minimal_valid_sb();
        sb_bytes[160..164].copy_from_slice(&0xFFFFu32.to_le_bytes());
        let body_csum = crc32c(&sb_bytes[CSUM_LEN..]);
        sb_bytes[0..4].copy_from_slice(&body_csum.to_le_bytes());

        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        assert!(matches!(
            load(&mut reader, device_size),
            Err(Error::BadSuperblock(SuperblockReason::BadGeometry))
        ));
    }

    #[test]
    fn rejects_unsupported_csum_type() {
        let mut sb_bytes = build_minimal_valid_sb();
        sb_bytes[196..198].copy_from_slice(&CSUM_TYPE_SHA256.to_le_bytes());
        let body_csum = crc32c(&sb_bytes[CSUM_LEN..]);
        sb_bytes[0..4].copy_from_slice(&body_csum.to_le_bytes());

        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        assert!(matches!(
            load(&mut reader, device_size),
            Err(Error::UnsupportedChecksum("csum_sha256"))
        ));
    }

    #[test]
    fn rejects_zoned_incompat() {
        let mut sb_bytes = build_minimal_valid_sb();
        let zoned = IncompatFlags::ZONED.bits();
        sb_bytes[188..196].copy_from_slice(&zoned.to_le_bytes());
        let body_csum = crc32c(&sb_bytes[CSUM_LEN..]);
        sb_bytes[0..4].copy_from_slice(&body_csum.to_le_bytes());

        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(&sb_bytes);

        let mut reader: &[u8] = &device;
        let device_size = device.len() as u64;
        assert!(matches!(
            load(&mut reader, device_size),
            Err(Error::UnsupportedFeature("feat_zoned"))
        ));
    }

    fn device_with_primary(sb_bytes: &[u8]) -> Vec<u8> {
        let mut device = vec![0u8; SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize..].copy_from_slice(sb_bytes);
        device
    }

    fn with_incompat(bits: u64) -> [u8; SUPERBLOCK_SIZE] {
        let mut sb_bytes = build_minimal_valid_sb();
        sb_bytes[188..196].copy_from_slice(&bits.to_le_bytes());
        let body_csum = crc32c(&sb_bytes[CSUM_LEN..]);
        sb_bytes[0..4].copy_from_slice(&body_csum.to_le_bytes());
        sb_bytes
    }

    #[test]
    fn rejects_unknown_incompat_bits() {
        for bit in [15u32, 18, 40, 63] {
            let device = device_with_primary(&with_incompat(1u64 << bit));
            let mut reader: &[u8] = &device;
            assert!(
                matches!(
                    load(&mut reader, device.len() as u64),
                    Err(Error::UnsupportedFeature("feat_unknown_incompat"))
                ),
                "incompat bit {bit}"
            );
        }
    }

    #[test]
    fn rejects_extent_tree_v2_incompat() {
        let device = device_with_primary(&with_incompat(IncompatFlags::EXTENT_TREE_V2.bits()));
        let mut reader: &[u8] = &device;
        assert!(matches!(
            load(&mut reader, device.len() as u64),
            Err(Error::UnsupportedFeature("feat_extent_tree_v2"))
        ));
    }

    #[test]
    fn rejects_remap_tree_incompat() {
        let device = device_with_primary(&with_incompat(IncompatFlags::REMAP_TREE.bits()));
        let mut reader: &[u8] = &device;
        assert!(matches!(
            load(&mut reader, device.len() as u64),
            Err(Error::UnsupportedFeature("feat_remap_tree"))
        ));
    }

    #[test]
    fn accepts_known_tolerated_incompat_bits() {
        let stock = IncompatFlags::MIXED_BACKREF
            | IncompatFlags::BIG_METADATA
            | IncompatFlags::EXTENDED_IREF
            | IncompatFlags::SKINNY_METADATA
            | IncompatFlags::NO_HOLES
            | IncompatFlags::COMPRESS_ZSTD
            | IncompatFlags::SIMPLE_QUOTA;
        let device = device_with_primary(&with_incompat(stock.bits()));
        let mut reader: &[u8] = &device;
        assert!(load(&mut reader, device.len() as u64).is_ok());
    }

    #[test]
    fn non_crc32c_superblock_reports_its_csum_type() {
        // A real xxhash superblock carries an xxhash checksum, which never
        // passes a CRC32C check, so the type has to be read first.
        for (csum_type, token) in [
            (CSUM_TYPE_XXHASH, "csum_xxhash"),
            (CSUM_TYPE_SHA256, "csum_sha256"),
            (CSUM_TYPE_BLAKE2, "csum_blake2"),
        ] {
            let mut sb_bytes = build_minimal_valid_sb();
            sb_bytes[196..198].copy_from_slice(&csum_type.to_le_bytes());
            sb_bytes[0..32].copy_from_slice(&[0x5A; 32]);
            let device = device_with_primary(&sb_bytes);
            let mut reader: &[u8] = &device;
            assert!(
                matches!(
                    load(&mut reader, device.len() as u64),
                    Err(Error::UnsupportedChecksum(t)) if t == token
                ),
                "{token}"
            );
        }
    }

    #[test]
    fn damaged_csum_type_in_primary_falls_back_to_a_valid_copy() {
        let mut primary = build_minimal_valid_sb();
        primary[196..198].copy_from_slice(&CSUM_TYPE_SHA256.to_le_bytes());
        let backup = sb_copy(1, SUPERBLOCK_OFFSETS[1]);

        let secondary = SUPERBLOCK_OFFSETS[1] as usize;
        let mut device = vec![0u8; secondary + SUPERBLOCK_SIZE];
        device[SUPERBLOCK_PRIMARY_OFFSET as usize
            ..SUPERBLOCK_PRIMARY_OFFSET as usize + SUPERBLOCK_SIZE]
            .copy_from_slice(&primary);
        device[secondary..].copy_from_slice(&backup);

        let mut reader: &[u8] = &device;
        let sb = load(&mut reader, device.len() as u64).expect("backup copy is valid");
        assert_eq!(sb.csum_type, CSUM_TYPE_CRC32C);
    }

    /// A device that holds superblocks at a few offsets and fails to read
    /// anywhere else.
    struct Copies(Vec<(u64, [u8; SUPERBLOCK_SIZE])>);

    impl BlockRead for Copies {
        type Error = ();
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> core::result::Result<(), ()> {
            let (_, sb) = self.0.iter().find(|(at, _)| *at == offset).ok_or(())?;
            buf.copy_from_slice(sb);
            Ok(())
        }
    }

    /// A valid superblock for `generation`, naming `bytenr` as where it lives.
    fn sb_copy(generation: u64, bytenr: u64) -> [u8; SUPERBLOCK_SIZE] {
        let mut sb = build_minimal_valid_sb();
        sb[48..56].copy_from_slice(&bytenr.to_le_bytes());
        sb[72..80].copy_from_slice(&generation.to_le_bytes());
        let csum = crc32c(&sb[CSUM_LEN..]);
        sb[0..4].copy_from_slice(&csum.to_le_bytes());
        sb
    }

    fn load_copies(copies: Vec<(u64, [u8; SUPERBLOCK_SIZE])>) -> Result<Superblock> {
        load(&mut Copies(copies), 1 << 40)
    }

    #[test]
    fn a_valid_primary_wins_over_a_newer_copy() {
        // A copy left behind by an earlier filesystem on the same device can
        // carry a higher generation than the live one. Linux uses the
        // primary when it's valid.
        let [primary, mirror, ..] = SUPERBLOCK_OFFSETS;
        let sb = load_copies(vec![
            (primary, sb_copy(100, primary)),
            (mirror, sb_copy(900, mirror)),
        ])
        .unwrap();
        assert_eq!(sb.generation, 100);
    }

    #[test]
    fn the_newest_copy_wins_when_the_primary_is_damaged() {
        let [primary, mirror, third, _] = SUPERBLOCK_OFFSETS;
        let mut damaged = sb_copy(300, primary);
        damaged[100] ^= 0xFF;
        let sb = load_copies(vec![
            (primary, damaged),
            (mirror, sb_copy(200, mirror)),
            (third, sb_copy(250, third)),
        ])
        .unwrap();
        assert_eq!(sb.generation, 250);
    }

    #[test]
    fn a_copy_that_names_another_location_is_not_a_copy() {
        // A valid superblock copied to the wrong offset records where it was
        // written; it isn't this device's mirror.
        let [primary, mirror, ..] = SUPERBLOCK_OFFSETS;
        let mut damaged = sb_copy(100, primary);
        damaged[100] ^= 0xFF;
        let err =
            load_copies(vec![(primary, damaged), (mirror, sb_copy(200, primary))]).unwrap_err();
        assert!(matches!(err, Error::BadSuperblock(_)), "{err:?}");
    }
}
