//! Fuzz the superblock, chunk array and root-tree loading: open a patched fixture at
//! the default subvolume and at the top level.
#![no_main]

use lambutter::Path;
use libfuzzer_sys::fuzz_target;

#[path = "../support/fixture.rs"]
mod fixture;

fuzz_target!(|data: &[u8]| {
    let Some(mut fs) = fixture::open_patched(data) else {
        return;
    };
    let _ = fs.subvolume();
    let _ = fs.read_dir(Path::new(b"/").unwrap());
});
