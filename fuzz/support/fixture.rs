//! The fixtures and patch format the fuzz targets share. See `fuzz_fixture`.

use std::{collections::BTreeMap, io::Read, sync::OnceLock};

use lambutter::{BlockRead, Btrfs};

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

pub struct Patched {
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
            match self
                .patches
                .get(&chunk)
                .or_else(|| self.base.chunks.get(&chunk))
            {
                Some(data) => dst.copy_from_slice(&data[within..within + n]),
                None => dst.fill(0),
            }
            pos += n as u64;
        }
        Ok(())
    }
}

/// The filesystem for one fuzz input: byte 0 picks the fixture, the rest is
/// patches of `u16` chunk index, `u16` offset in the chunk, `u8` length and
/// that many bytes. `None` when the patched image doesn't open.
pub fn open_patched(data: &[u8]) -> Option<Btrfs<Patched>> {
    let (&pick, mut rest) = data.split_first()?;
    let base = fixture(usize::from(pick) % COUNT);
    let mut reader = Patched {
        base,
        patches: BTreeMap::new(),
    };
    while let [i0, i1, o0, o1, len, tail @ ..] = rest {
        let chunk = base.order[usize::from(u16::from_le_bytes([*i0, *i1])) % base.order.len()];
        let within = usize::from(u16::from_le_bytes([*o0, *o1])) % CHUNK;
        let n = usize::from(*len).min(tail.len()).min(CHUNK - within);
        let page = reader
            .patches
            .entry(chunk)
            .or_insert_with(|| base.chunks[&chunk].clone());
        page[within..within + n].copy_from_slice(&tail[..n]);
        rest = &tail[n..];
    }
    Btrfs::open(reader, base.len).ok()
}
