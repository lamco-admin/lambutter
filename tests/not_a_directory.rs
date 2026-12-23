//! `read_dir` on anything that isn't a directory is an error, not an empty
//! listing. A symbolic link to a directory is a symbolic link: Linux lists the
//! directory behind it, and an empty `Ok` here would be a silent misread.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code may panic on failure"
)]

use std::{fs::File, io::Read, path::PathBuf};

use lambutter::{Btrfs, Error, Path};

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

fn path(p: &str) -> Path<'_> {
    Path::new(p.as_bytes()).unwrap()
}

#[test]
fn read_dir_on_a_regular_file_is_not_a_directory() {
    let img = load_image("f9_symlink_chain");
    let mut fs = Btrfs::open(img.as_slice(), img.len() as u64).unwrap();
    assert_eq!(
        fs.read_dir(path("/target.txt")).map(|v| v.len()),
        Err(Error::NotADirectory)
    );
}

#[test]
fn read_dir_on_a_symlink_is_not_a_directory() {
    let img = load_image("f9_symlink_chain");
    let mut fs = Btrfs::open(img.as_slice(), img.len() as u64).unwrap();
    for link in ["/link-relative", "/link-absolute"] {
        assert_eq!(
            fs.read_dir(path(link)).map(|v| v.len()),
            Err(Error::NotADirectory),
            "{link}"
        );
    }
}

#[test]
fn read_dir_on_the_root_and_on_directories_still_lists() {
    let img = load_image("f9_symlink_chain");
    let mut fs = Btrfs::open(img.as_slice(), img.len() as u64).unwrap();
    let names: Vec<_> = fs
        .read_dir(path("/"))
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&b"target.txt".to_vec()));
    assert!(names.contains(&b"link-relative".to_vec()));
}
