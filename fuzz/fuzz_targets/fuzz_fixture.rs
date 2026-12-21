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

use std::{collections::BTreeMap, io::Read, sync::OnceLock};

use libfuzzer_sys::fuzz_target;

use lambutter::{BlockRead, Btrfs, Path};

const CHUNK: usize = 4096;

struct Fixture {
    len: u64,
    chunks: BTreeMap<u64, Box<[u8; CHUNK]>>,
    order: Vec<u64>,
}

fn unpack(comp: &[u8]) -> Fixture {
    let mut dec = ruzstd::decoding::StreamingDecoder::new(comp).expect("zstd frame");
    let mut chunks = BTreeMap::new();
    let mut at = 0u64;
    loop {
        let mut buf = Box::new([0u8; CHUNK]);
        let mut got = 0;
        while got < CHUNK {
            match dec.read(&mut buf[got..]).expect("decompress") {
                0 => break,
                n => got += n,
            }
        }
        if got == 0 {
            break;
        }
        if buf.iter().any(|&b| b != 0) {
            chunks.insert(at, buf);
        }
        at += 1;
    }
    let order = chunks.keys().copied().collect();
    Fixture {
        len: at * CHUNK as u64,
        chunks,
        order,
    }
}

macro_rules! fixtures {
    ($($name:literal),*) => {
        const COUNT: usize = [$($name),*].len();
        fn fixture(i: usize) -> &'static Fixture {
            static CELLS: [OnceLock<Fixture>; COUNT] = [const { OnceLock::new() }; COUNT];
            let comps: [&[u8]; COUNT] = [$(include_bytes!(concat!("../../tests/fixtures/data/", $name, ".img.zst"))),*];
            CELLS[i].get_or_init(|| unpack(comps[i]))
        }
    };
}

fixtures!(
    "f1_single_uncompressed",
    "f2_single_zstd",
    "f3_single_zlib",
    "f4_single_lzo",
    "f5_dup_metadata",
    "f8_sparse_no_holes",
    "f9_symlink_chain",
    "f10_multi_leaf",
    "f12_subvolumes"
);

struct Patched {
    base: &'static Fixture,
    patches: BTreeMap<u64, Box<[u8; CHUNK]>>,
}

impl BlockRead for Patched {
    type Error = ();
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<(), ()> {
        let end = off.checked_add(buf.len() as u64).ok_or(())?;
        if end > self.base.len {
            return Err(());
        }
        let mut pos = off;
        while pos < end {
            let (chunk, within) = (pos / CHUNK as u64, (pos % CHUNK as u64) as usize);
            let n = (CHUNK - within).min((end - pos) as usize);
            let dst = &mut buf[(pos - off) as usize..][..n];
            match self.patches.get(&chunk).or_else(|| self.base.chunks.get(&chunk)) {
                Some(data) => dst.copy_from_slice(&data[within..within + n]),
                None => dst.fill(0),
            }
            pos += n as u64;
        }
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, mut rest)) = data.split_first() else {
        return;
    };
    let base = fixture(usize::from(pick) % COUNT);
    let mut reader = Patched {
        base,
        patches: BTreeMap::new(),
    };
    while let [i0, i1, o0, o1, len, tail @ ..] = rest {
        let chunk = base.order[usize::from(u16::from_le_bytes([*i0, *i1])) % base.order.len()];
        let within = usize::from(u16::from_le_bytes([*o0, *o1])) % CHUNK;
        let n = usize::from(*len).min(tail.len()).min(CHUNK - within);
        let page = reader.patches.entry(chunk).or_insert_with(|| base.chunks[&chunk].clone());
        page[within..within + n].copy_from_slice(&tail[..n]);
        rest = &tail[n..];
    }

    let Ok(mut fs) = Btrfs::open(reader, base.len) else {
        return;
    };
    let _ = fs.subvolume();
    walk(&mut fs, b"/", 0);
    for p in [&b"/hello.txt"[..], b"/dup-test.txt", b"/sub/nested.txt"] {
        if let Some(path) = Path::new(p) {
            let _ = fs.read_file(path);
            let _ = fs.read_link(path);
        }
    }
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
