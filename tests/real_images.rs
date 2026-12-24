//! Reads real filesystems, written by `mkfs.btrfs`, and compares what lambutter
//! shows with the tree that went in.
//!
//! Two sources. The committed fixtures `tests/fixtures/data/g*.img.zst`, each
//! with a `NAME.ref`, always run. Larger images aren't committed: point
//! `LAMBUTTER_REAL_IMAGES` at a directory (or several, separated as in `PATH`)
//! of `NAME.img` files, each with a `NAME.ref`, and the test reports exact
//! reads, false refusals (lambutter refuses what Linux reads) and misreads
//! (lambutter reads something different). Both of the last two must be zero,
//! and so must the count of images skipped for want of a reference: an empty
//! reference fails the run, since comparing against nothing proves nothing.
//! Without the variable the test says it skipped that part.
//! `NAME.refused`, a file holding one token, marks an image that must be
//! refused with that token instead.
//!
//! A reference line is `d PATH`, `f PATH SIZE SHA256` or `l PATH TARGET`.
//! `tests/mkfs-defaults/make-default-image.sh` writes them.
//!
//! A line can also declare a refusal that is expected for one file, as
//! `f PATH ERR TOKEN`. `read_file` refuses a file over 256 MiB, so an
//! installer's multi-gigabyte swap file needs
//! `f /swap.img ERR OutOfMemory { token: "file_buffer" }` in the reference;
//! without it the run reports a false refusal for that file.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code may panic on failure"
)]

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

use lambutter::{BlockRead, Btrfs, Error, Path};
use sha2::{Digest, Sha256};

struct FileReader(File);

impl BlockRead for FileReader {
    type Error = ();
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<(), ()> {
        self.0.seek(SeekFrom::Start(off)).map_err(|_| ())?;
        self.0.read_exact(buf).map_err(|_| ())
    }
}

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(data).iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn escape(name: &[u8]) -> String {
    use std::fmt::Write as _;
    name.iter().fold(String::new(), |mut s, &b| {
        if (0x20..0x7f).contains(&b) && b != b'\\' {
            s.push(b as char);
        } else {
            let _ = write!(s, "\\x{b:02x}");
        }
        s
    })
}

fn token(e: &Error) -> String {
    match e {
        Error::UnsupportedFeature(t)
        | Error::UnsupportedProfile(t)
        | Error::UnsupportedChecksum(t) => (*t).to_owned(),
        other => format!("{other:?}"),
    }
}

fn walk<R: BlockRead>(fs: &mut Btrfs<R>, dir: &[u8], out: &mut Vec<String>) {
    let entries = match fs.read_dir(Path::new(dir).expect("path")) {
        Ok(e) => e,
        Err(e) => {
            out.push(format!("d {} ERR {}", escape(dir), token(&e)));
            return;
        }
    };
    for entry in entries {
        let mut path = dir.to_vec();
        if path != b"/" {
            path.push(b'/');
        }
        path.extend_from_slice(&entry.name);
        let shown = escape(&path);
        let p = Path::new(&path).expect("path");
        let md = match fs.metadata(&entry.inode) {
            Ok(m) => m,
            Err(e) => {
                out.push(format!("? {shown} ERR {}", token(&e)));
                continue;
            }
        };
        if md.is_dir() {
            out.push(format!("d {shown}"));
            walk(fs, &path, out);
        } else if md.is_symlink() {
            out.push(match fs.read_link(p) {
                Ok(t) => format!("l {shown} {}", escape(&t)),
                Err(e) => format!("l {shown} ERR {}", token(&e)),
            });
        } else if md.is_file() {
            out.push(regular_line(fs, p, &entry.inode, &shown));
        } else {
            out.push(format!("o {shown}"));
        }
    }
}

/// A file is read whole and again in 1 MiB windows, and the two must agree.
fn regular_line<R: BlockRead>(
    fs: &mut Btrfs<R>,
    p: Path<'_>,
    inode: &lambutter::Inode,
    shown: &str,
) -> String {
    let mut windowed = Vec::new();
    let mut off = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match fs.read_file_at(inode, off, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                windowed.extend_from_slice(&buf[..n]);
                off += n as u64;
            }
            Err(e) => return format!("f {shown} ERR {}", token(&e)),
        }
    }
    match fs.read_file(p) {
        Ok(whole) if whole == windowed => format!("f {shown} {} {}", whole.len(), hex(&whole)),
        Ok(whole) => format!("f {shown} {} {} MISMATCH", whole.len(), hex(&whole)),
        Err(e) => format!("f {shown} ERR {}", token(&e)),
    }
}

enum Outcome {
    Exact,
    FalseRefusal(String),
    Misread(String),
}

fn compare<R: BlockRead>(reader: R, len: u64, reference: &str) -> Outcome {
    let mut fs = match Btrfs::open(reader, len) {
        Ok(fs) => fs,
        Err(e) => return Outcome::FalseRefusal(format!("open refused: {}", token(&e))),
    };
    let mut got = Vec::new();
    walk(&mut fs, b"/", &mut got);
    got.sort();
    let mut want: Vec<String> = reference
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(str::to_owned)
        .collect();
    want.sort();
    if let Some(line) = got.iter().find(|l| l.contains(" ERR ")) {
        if !want.contains(line) {
            return Outcome::FalseRefusal(line.clone());
        }
    }
    if let Some(line) = got.iter().find(|l| l.ends_with(" MISMATCH")) {
        return Outcome::Misread(line.clone());
    }
    let missing = want.iter().find(|l| !got.contains(l));
    let extra = got.iter().find(|l| !want.contains(l));
    match (missing, extra) {
        (None, None) => Outcome::Exact,
        (m, e) => Outcome::Misread(format!("want {m:?}, got {e:?}")),
    }
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/data")
}

#[test]
fn committed_defaults_match_the_tree_that_went_in() {
    let mut names: Vec<String> = std::fs::read_dir(data_dir())
        .expect("fixture directory")
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            let name = name.strip_suffix(".img.zst")?;
            name.starts_with('g').then(|| name.to_owned())
        })
        .collect();
    names.sort();
    assert!(
        names.len() >= 3,
        "expected the g* fixtures, found {names:?}"
    );
    for name in names {
        let mut image = Vec::new();
        zstd::stream::Decoder::new(File::open(data_dir().join(format!("{name}.img.zst"))).unwrap())
            .unwrap()
            .read_to_end(&mut image)
            .unwrap();
        let reference = std::fs::read_to_string(data_dir().join(format!("{name}.ref"))).unwrap();
        assert!(reference.lines().count() > 300, "{name}: short reference");
        match compare(image.as_slice(), image.len() as u64, &reference) {
            Outcome::Exact => {}
            Outcome::FalseRefusal(what) | Outcome::Misread(what) => panic!("{name}: {what}"),
        }
    }
}

#[test]
fn real_images_match_what_went_in() {
    let Some(dir) = std::env::var_os("LAMBUTTER_REAL_IMAGES") else {
        eprintln!("skipped: LAMBUTTER_REAL_IMAGES isn't set");
        return;
    };
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    for dir in std::env::split_paths(&dir) {
        for entry in std::fs::read_dir(&dir).expect("read LAMBUTTER_REAL_IMAGES") {
            let name = entry.expect("directory entry").file_name();
            if let Some(name) = name.to_str().and_then(|n| n.strip_suffix(".img")) {
                found.push((dir.clone(), name.to_owned()));
            }
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));

    let (mut exact, mut refused) = (0, 0);
    let mut failures = Vec::new();
    for (dir, name) in &found {
        let image = dir.join(format!("{name}.img"));
        let file = File::open(&image).expect("open image");
        let len = file.metadata().expect("stat image").len();
        if let Ok(want) = std::fs::read_to_string(dir.join(format!("{name}.refused"))) {
            let want = want.trim();
            match Btrfs::open(FileReader(file), len) {
                Err(e) if token(&e) == want => refused += 1,
                Err(e) => failures.push(format!("{name}: refused as {}, want {want}", token(&e))),
                Ok(_) => failures.push(format!("{name}: opened, want {want}")),
            }
            continue;
        }
        let reference = std::fs::read_to_string(dir.join(format!("{name}.ref")))
            .unwrap_or_else(|e| panic!("{name}: no reference ({e})"));
        if reference.lines().filter(|l| !l.starts_with('#')).count() == 0 {
            failures.push(format!("{name}: the reference is empty"));
            continue;
        }
        match compare(FileReader(file), len, &reference) {
            Outcome::Exact => exact += 1,
            Outcome::FalseRefusal(what) | Outcome::Misread(what) => {
                failures.push(format!("{name}: {what}"));
            }
        }
    }
    eprintln!(
        "real images: {exact} exact, {refused} refused as designed, {} failures",
        failures.len()
    );
    for line in &failures {
        eprintln!("  {line}");
    }
    assert_eq!(failures, Vec::<String>::new());
    assert!(
        exact > 0,
        "no image with a reference in LAMBUTTER_REAL_IMAGES"
    );
}
