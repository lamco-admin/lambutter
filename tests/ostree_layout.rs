//! What a bootloader sees on an ostree or bootc `/boot`, on an image
//! `mkfs.btrfs` wrote: `/boot/loader` is a symlink to the directory
//! `loader.1`, and Linux lists the entries behind it. lambutter never follows a
//! symlink, so the caller resolves it: `read_dir` says the link isn't a
//! directory, `read_link` gives the target, and the target lists.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code may panic on failure"
)]

use std::{fs::File, io::Read, path::PathBuf};

use lambutter::{BlockRead, Btrfs, Error, Path};

struct Image(Vec<u8>);

impl BlockRead for Image {
    type Error = ();
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<(), ()> {
        let start = usize::try_from(off).map_err(|_| ())?;
        let end = start.checked_add(buf.len()).ok_or(())?;
        buf.copy_from_slice(self.0.get(start..end).ok_or(())?);
        Ok(())
    }
}

fn open() -> Btrfs<Image> {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests/fixtures/data/g1_default_bgt.img.zst");
    let mut img = Vec::new();
    zstd::stream::Decoder::new(File::open(p).expect("fixture"))
        .expect("decode fixture")
        .read_to_end(&mut img)
        .expect("read fixture");
    let len = img.len() as u64;
    Btrfs::open(Image(img), len).expect("open")
}

fn path(p: &str) -> Path<'_> {
    Path::new(p.as_bytes()).unwrap()
}

#[test]
fn the_loader_symlink_is_not_a_directory_and_its_target_lists() {
    let mut fs = open();
    assert_eq!(
        fs.read_dir(path("/boot/loader")).map(|v| v.len()),
        Err(Error::NotADirectory)
    );
    let target = fs.read_link(path("/boot/loader")).unwrap();
    assert_eq!(target, b"loader.1");

    let followed = format!("/boot/{}/entries", String::from_utf8(target).unwrap());
    let names: Vec<_> = fs
        .read_dir(path(&followed))
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, vec![b"a.conf".to_vec()]);
}

#[test]
fn a_symlink_in_the_middle_of_a_path_isn_t_followed() {
    let mut fs = open();
    assert_eq!(
        fs.resolve(path("/boot/loader/entries/a.conf")).map(|_| ()),
        Err(Error::NotFound)
    );
    assert!(fs.resolve(path("/boot/loader.1/entries/a.conf")).is_ok());
}

#[test]
fn a_regular_file_and_a_symlink_to_a_file_are_not_directories() {
    let mut fs = open();
    for p in ["/boot/one", "/boot/vmlinuz", "/boot/current"] {
        assert_eq!(
            fs.read_dir(path(p)).map(|v| v.len()),
            Err(Error::NotADirectory),
            "{p}"
        );
    }
}

#[test]
fn the_kernel_behind_the_symlink_reads_through_its_real_path() {
    let mut fs = open();
    let kernel = fs.resolve(path("/boot/ostree/deploy-1/vmlinuz-1")).unwrap();
    let mut head = [0u8; 16];
    assert_eq!(
        fs.read_file_at(&kernel, 3_145_728 - 8, &mut head).unwrap(),
        8
    );
    assert_eq!(&head[..8], b"kkkkkkkk");
}
