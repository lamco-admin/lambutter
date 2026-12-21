//! Fuzz directory item parsing: list directories through patched tree blocks.
#![no_main]

use lambutter::Path;
use libfuzzer_sys::fuzz_target;

#[path = "../support/fixture.rs"]
mod fixture;

fuzz_target!(|data: &[u8]| {
    let Some(mut fs) = fixture::open_patched(data) else {
        return;
    };
    for p in [&b"/"[..], b"/sub", b"/dir-a"] {
        let _ = fs.read_dir(Path::new(p).unwrap());
    }
});
