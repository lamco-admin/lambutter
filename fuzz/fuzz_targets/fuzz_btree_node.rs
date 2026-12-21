//! Fuzz the B-tree walker: resolve and read files through patched tree blocks.
#![no_main]

use lambutter::Path;
use libfuzzer_sys::fuzz_target;

#[path = "../support/fixture.rs"]
mod fixture;

fuzz_target!(|data: &[u8]| {
    let Some(mut fs) = fixture::open_patched(data) else {
        return;
    };
    for p in [
        &b"/hello.txt"[..],
        b"/dup-test.txt",
        b"/sub/nested.txt",
        b"/dir-a/nested.txt",
    ] {
        let _ = fs.read_file(Path::new(p).unwrap());
    }
});
