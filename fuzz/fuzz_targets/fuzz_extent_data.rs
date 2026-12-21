//! Fuzz EXTENT_DATA parsing: read files whole and in ranges through patched
//! tree blocks.
#![no_main]

use lambutter::Path;
use libfuzzer_sys::fuzz_target;

#[path = "../support/fixture.rs"]
mod fixture;

fuzz_target!(|data: &[u8]| {
    let Some(mut fs) = fixture::open_patched(data) else {
        return;
    };
    for p in [&b"/hello.txt"[..], b"/dup-test.txt", b"/sub/nested.txt"] {
        let Some(path) = Path::new(p) else { continue };
        let _ = fs.read_file(path);
        if let Ok(inode) = fs.resolve(path) {
            let mut buf = [0u8; 4096];
            let _ = fs.read_file_at(&inode, 0, &mut buf);
            let _ = fs.read_file_at(&inode, 1 << 20, &mut buf);
        }
    }
});
