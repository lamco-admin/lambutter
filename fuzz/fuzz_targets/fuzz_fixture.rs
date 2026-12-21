//! Fuzz open + walk over a real filesystem with a few bytes changed.
//!
//! The raw-image targets stop at superblock rejection: a mutated image fails
//! its checksum, and a random one has no valid superblock to start from. This
//! one starts from a committed `mkfs.btrfs` fixture, kept as its non-zero 4 KiB
//! chunks, and applies patches that land only on those chunks, so each mutation
//! changes something the reader parses. Checksums are bypassed under
//! `cfg(fuzzing)`. The fixtures bring zstd, zlib and LZO extents, DUP
//! metadata, trees spanning several leaves, subvolumes and symlinks.
//!
//! Input: byte 0 picks the fixture; the rest is patches of `u16` chunk index,
//! `u16` offset in the chunk, `u8` length and that many bytes. Empty patches
//! are the pristine fixture.
#![no_main]

use lambutter::{Btrfs, Path};
use libfuzzer_sys::fuzz_target;

#[path = "../support/fixture.rs"]
mod fixture;
use fixture::Patched;

fuzz_target!(|data: &[u8]| {
    let Some(mut fs) = fixture::open_patched(data) else {
        return;
    };
    let _ = fs.subvolume();
    walk(&mut fs, b"/", 0);
});

fn walk(fs: &mut Btrfs<Patched>, dir: &[u8], depth: u8) {
    let Some(dir_path) = Path::new(dir) else {
        return;
    };
    let Ok(entries) = fs.read_dir(dir_path) else {
        return;
    };
    for e in entries.iter().take(48) {
        let mut path = dir.to_vec();
        if path.last() != Some(&b'/') {
            path.push(b'/');
        }
        path.extend_from_slice(&e.name);
        let Some(p) = Path::new(&path) else { continue };
        match e.kind_byte {
            2 if depth < 3 => walk(fs, &path, depth + 1),
            2 => {}
            7 => {
                let _ = fs.read_link(p);
            }
            _ => {
                let _ = fs.read_file(p);
                let mut buf = [0u8; 4096];
                let _ = fs.read_file_at(&e.inode, 0, &mut buf);
            }
        }
    }
}
