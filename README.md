# lambutter

[![Crates.io](https://img.shields.io/crates/v/lambutter.svg)](https://crates.io/crates/lambutter)
[![Docs.rs](https://docs.rs/lambutter/badge.svg)](https://docs.rs/lambutter)
[![CI](https://github.com/lamco-admin/lambutter/actions/workflows/ci.yml/badge.svg)](https://github.com/lamco-admin/lambutter/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Website](https://img.shields.io/badge/website-lamco.ai-blue.svg)](https://lamco.ai/open-source/lamboot-filesystems/lambutter/)

**`no_std` read-only btrfs reader for UEFI bootloaders and embedded contexts.**

Lambutter is the btrfs counterpart to [`ext4-view`](https://github.com/nicholasbishop/ext4-view-rs):
a pure-Rust, allocation-aware, read-only btrfs filesystem reader designed for
contexts that cannot link `std` — UEFI applications, microcontrollers,
bare-metal kernels, and recovery tooling.

- **Website:** [lambutter on lamco.ai](https://lamco.ai/open-source/lamboot-filesystems/lambutter/), and [LamBoot](https://lamco.ai/products/lamboot/), the bootloader lambutter was written for
- **Documentation:** [docs.rs/lambutter](https://docs.rs/lambutter) and the [LamBoot docs](https://lamco.ai/products/lamboot/docs/)
- **Repository:** [github.com/lamco-admin/lambutter](https://github.com/lamco-admin/lambutter)
- **Company:** [Lamco Development LLC](https://lamco.ai/)

## Status

**0.6.0.** Open and read regular files, symlinks and directory listings
on SINGLE / DUP / RAID1 / RAID1C3 / RAID1C4 btrfs volumes, at the default
subvolume or one chosen by id or path, crossing into nested subvolumes the
way a Linux mount does. A filesystem across several devices is read from
the device it's given, and a chunk with no copy there is refused. Decodes
zstd, zlib and LZO extents. See
[`docs/SPEC-LAMBUTTER.md` §2](https://github.com/lamco-admin/lambutter/blob/main/docs/SPEC-LAMBUTTER.md)
for scope and [`CHANGELOG.md`](https://github.com/lamco-admin/lambutter/blob/main/CHANGELOG.md)
for what changed. Snapshot enumeration isn't implemented. File data isn't
checksum-verified (see below); metadata is.

## What it checks, and what it doesn't

**Data extents aren't checksum-verified.** Every metadata block is checked
against its CRC32C, with the second copy of a DUP or RAID1 block tried when the
first fails, but file data is returned as stored. One flipped byte inside a
3 MiB file read back as good data with no error, where Linux returns `EIO` and
logs a checksum failure. On a healthy disk the bytes are right, and on a
damaged one a kernel or an initramfs can be wrong without lambutter saying so.
Verify what you load (a signature, a hash from a signed manifest) when the
disk isn't trusted.

**Only the crc32c checksum type is read.** A filesystem made with
`--csum xxhash`, `sha256` or `blake2` is refused with a typed error
(`csum_xxhash`, `csum_sha256`, `csum_blake2`). No distribution default uses them.

**The log tree isn't replayed.** btrfs keeps recent `fsync`ed changes in a log
tree that Linux replays at mount. lambutter reads the last committed tree and
skips the log, so after a power cut or crash it can show a file's old content
or miss a file that was created and `fsync`ed but not yet committed. Linux's
own plain read-only mount refuses such a filesystem too ("log replay required
on RO media") and needs `-o ro,rescue=nologreplay`, which is what lambutter's
view matched on the image tested. Mounting the filesystem once read-write under
Linux replays the log and commits it.

**In-flight superblock flags are read as they stand.** Superblock flag bits 35
to 41 mark an offline `btrfstune` conversion that didn't finish (changing the
fsid, the block group tree or the checksums). Linux refuses to mount such a
filesystem. lambutter doesn't look at those bits and reads the trees as they are
on disk, so a half-converted filesystem opens, and a conversion that rewrote
only part of the checksums would show up as a checksum mismatch on the blocks it
hadn't reached. That state wasn't tested on a real half-converted image.

**What it refuses, with a typed error:** RAID0, RAID10, RAID5 and RAID6 chunks
(`prof_raid0`, `prof_raid10`, `prof_raid5`, `prof_raid6`), a chunk with no copy
on the device being read (`prof_other_device`), the incompat features ZONED,
EXTENT_TREE_V2, RAID_STRIPE_TREE and REMAP_TREE (`feat_zoned`,
`feat_extent_tree_v2`, `feat_raid_stripe_tree`, `feat_remap_tree`), any
incompat bit it doesn't know (`feat_unknown_incompat`), and fscrypt markers on
an extent or a name (`feat_encryption`). Compat and compat-ro bits are
read-only compatible and don't stop a read.

**A symlink isn't followed, and isn't a directory.** `read_dir` on a symlink,
including one that points at a directory, returns `Error::NotADirectory`, and
so does `read_dir` on a regular file. Read the link with `read_link` and list
its target. This matters for ostree and bootc, where `/boot/loader` is a
symlink to `loader.1`.

### Checked against

What `mkfs.btrfs` makes with no options, as read by lambutter. Each row is an
image whose superblock was inspected with that distribution's own
`btrfs inspect-internal dump-super`. Every one has crc32c checksums, 16 KiB
nodes, 4 KiB sectors, a free space tree, and (single device) `single` data with
`DUP` metadata and system. With two devices, `single` data with `RAID1`
metadata and system.

| `incompat_flags` | `compat_ro_flags` | btrfs-progs, and who ships it |
|---|---|---|
| 0x341 | 0x3 | 6.2 (Debian 12), 6.5.1 (openSUSE Leap 15.6, SLE 15 SP7), 6.6.3 (Ubuntu 24.04), 6.12 (Oracle Linux 9) |
| 0x361 | 0x3 | 6.14 (Debian 13, openSUSE Leap 16.0, SLES 16.0), 6.17.1 (Ubuntu 26.04) |
| 0x361 | 0xb | 6.19.1 (Fedora 42 update channel), 7.1 (Fedora 43 to 45, Amazon Linux 2023, openSUSE Tumbleweed), 7.3 (Debian unstable, Arch, Alpine edge) |

Bit 0x20 (big metadata) shows from btrfs-progs 6.14. compat_ro bit 0x8 is the
block group tree, the default from btrfs-progs 6.19; lambutter reads the chunk
tree, so it doesn't need to read the block group items. Filesystems from each
of those 18 distribution defaults were also filled by the Linux 6.12 kernel and
read back identically (every file's bytes, symlink targets, directory listings,
hard link counts and modes), and `tests/fixtures/data` carries small images of
the block-group-tree default, `-O squota` and 16 KiB sectors. Another 19 images
made with non-default options were compared the same way, and the cases listed
next were compared with Linux or with the tree that went in.

Also read correctly: node sizes 4, 32 and 64 KiB; sector sizes 4, 8, 16 and
64 KiB (the last three against the source tree, since an x86 Linux kernel can't
mount them); mixed block groups; squota and quota groups; the free space tree
and block group tree each on and off; no-holes, skinny metadata and extended
inode refs each off; zstd, zlib and LZO (as mount options, per-directory
properties and `btrfs filesystem defragment`); `metadata_uuid`; seed devices;
reflinks; fs-verity files; the SUSE snapshot layout (nested subvolumes,
snapshots under `@/.snapshots`, the default subvolume moved to a snapshot),
with every subvolume read by id and by path; RAID1, RAID1C3 and RAID1C4 read
from any one member; a single-data filesystem across two devices (the files on
the device it's given read, the rest refuse with `prof_other_device`); and
filesystems after `btrfs balance`, `btrfs filesystem resize` and a profile
conversion, and after `btrfs device add` with and without a balance.

The experimental layouts (`extent-tree-v2`, `raid-stripe-tree`, `remap-tree`)
and fscrypt can't be made by any `mkfs.btrfs` or kernel build a distribution
ships, so their refusals are tested on images with the bit or marker set by
hand. None of these images was booted under UEFI firmware.

Installers choose their own `mkfs` options and layouts, so three of them were
run unattended in virtual machines and the btrfs each made was read back:

| Installer | Distribution | `mkfs.btrfs` as the installer ran it | btrfs-progs | `incompat_flags` / `compat_ro_flags` | Default subvolume | Entries read exactly |
|---|---|---|---|---|---|---|
| Anaconda | Fedora 45 | `--label … -U …` | 7.1 | 0x371 / 0xb | 5 (`/boot` is a separate ext4 partition) | 42,453 |
| Agama | openSUSE Leap 16.1 | `--force` | 6.14 | 0x363 / 0x3 | 266, a snapper snapshot (`/boot` is inside it) | 60,012 |
| Subiquity (curtin), btrfs chosen in the autoinstall file | Ubuntu 26.04.1 | `--force --uuid …` | 6.17.1 | 0x361 / 0x3 | 5 (`/boot` is on the btrfs) | 151,558 |

Each was compared with Linux's read-only mount of the same image: every
file's size and SHA-256, every symlink target, and the listing of the default
subvolume and, where the install made others, of the other subvolumes read by
id and by path. Fedora added the compression flag (0x10) when the kernel wrote
zstd-compressed data, and Leap's 0x2 is the default-subvolume bit that
`btrfs subvolume set-default` sets. Leap's `/boot/vmlinuz` is a symlink that
leaves `/boot` (`vmlinuz-6.12.0-…-default`, then
`../usr/lib/modules/…/vmlinuz`), and its default subvolume holds the nested
subvolumes as empty directories, as Linux shows them. Ubuntu's installer left
a 3.75 GiB `/swap.img` marked NODATACOW and NODATASUM at the root: `read_file`
refuses it with `OutOfMemory` (its 256 MiB limit) and `read_file_at` reads it
to the byte, which is the behavior the Breaking section of the changelog
describes. Calamares and archinstall weren't examined.

A weekly job (`.github/workflows/mkfs-defaults.yml`) makes a default
filesystem with the newest `mkfs.btrfs` of Fedora, Arch, openSUSE Tumbleweed,
Debian, Ubuntu and Alpine, fills it, and fails if lambutter refuses or misreads
it.

**Validation posture:**
- 60 host unit tests across all modules
- 5 crafted-image tests on kernel-written fixtures: an extent that starts past
  its file's size, DUP tree blocks damaged in one copy and in every copy, and a
  file whose declared size is far past its extents
- 15 fixture-based oracle tests on images written by the Linux kernel
  (uncompressed, zstd, zlib, LZO, DUP metadata, NO_HOLES sparse,
  symlinks, extents and directories spanning B-tree leaves, varied LZO
  segments, subvolumes and snapshots, chunked reads, RAID1 and single
  data across two devices, fscrypt markers set by hand on a
  kernel-written image, smoke)
- Tests on images `mkfs.btrfs` wrote with the current defaults (block group
  tree, squota, 16 KiB sectors, an ostree-style `/boot`), the error for a
  directory read on a file or symlink, the refusal of each unfinished layout,
  and the `#[non_exhaustive]` enums
- A harness for larger images (`tests/real_images.rs`, `LAMBUTTER_REAL_IMAGES`)
  that compares every listing, symlink and file hash with the tree that went in
- Three installer-made btrfs filesystems (Anaconda, Agama, Subiquity), read
  through that harness and compared with Linux's mount of the same image
- 6 cargo-fuzz harnesses. Five start from the kernel-written fixtures with
  checksums bypassed, and the sixth feeds the decompressors directly
- Live host validation: `examples/inspect.rs` against live openSUSE
  Tumbleweed btrfs partition with Snapper-managed default-subvol
  redirect — 6 path reads (regular file 38 MB full-extent walk +
  inline 11 B + 1.2 KB normal, symlinks in both `/boot` and `/etc`)
  all sha256-byte-identical to kernel oracle
- **Live embedded validation**: linked into [LamBoot](https://lamco.ai/products/lamboot/)
  (Lamco's UEFI bootloader) as the native btrfs backend, booting
  openSUSE Tumbleweed end-to-end under live UEFI firmware with full
  trust-chain attribution.

## Installation

```sh
cargo add lambutter
```

or in `Cargo.toml`, with every codec a `/boot` might use:

```toml
[dependencies]
lambutter = { version = "0.6", features = ["zstd", "zlib", "lzo"] }
```

## Use

```rust
use lambutter::{Btrfs, Path};

let mut fs = Btrfs::open(reader, device_size_bytes)?;

// Resolve and read a file in one shot (loads the whole file into memory).
let kernel = fs.read_file(Path::new(b"/vmlinuz")?)?;

// Or stream it in fixed-size chunks (bounded memory).
let inode = fs.resolve(Path::new(b"/vmlinuz")?)?;
let mut buf = [0u8; 64 * 1024];
let mut off = 0u64;
loop {
    let n = fs.read_file_at(&inode, off, &mut buf)?;
    if n == 0 { break; }
    process(&buf[..n]);
    off += n as u64;
}
```

For integrating from another `no_std` Rust project — including the
`BlockRead` impl patterns for UEFI `EFI_BLOCK_IO_PROTOCOL`, file-backed
host testing, and the standard symlink-follow pattern — see the
[Consumer Guide](https://github.com/lamco-admin/lambutter/blob/main/docs/CONSUMER-GUIDE.md).

A worked end-to-end example lives at `examples/inspect.rs`: a host-side
CLI that opens any block device or image file, reports the resolved
default-subvol objectid, and reads a named file printing size + sha256
+ first 16 bytes. Built with `cargo build --release --example inspect`;
run as root against a real device for live validation.

## Goals

- Read-only by design. The crate cannot mutate a btrfs volume.
- `no_std` + `alloc`. No `std`, no `tokio`, no async machinery.
- Sufficient subset for `/boot` reading on stock Linux distributions
  (openSUSE Tumbleweed/Leap, Fedora Workstation, CachyOS, Garuda) under
  Secure Boot.
- Fuzz-tested against malformed inputs.
- Independent of any other btrfs crate. Implemented from the on-disk format
  specification, not derived from existing parsers.

## Non-goals

- Write support of any kind.
- `bcachefs` / `zfs` / `xfs`. Each is its own filesystem; this crate is
  btrfs-only.
- Replacing the kernel's btrfs driver. Lambutter is for code paths where
  the kernel is not yet running.

## Features (Cargo)

| Feature | Default | What it enables |
|---|---|---|
| `zstd` | yes | zstd-compressed extent decoding via `ruzstd` (Tumbleweed / Fedora F34+ default) |
| `zlib` | no | zlib-compressed extent decoding via `miniz_oxide` (legacy default) |
| `lzo` | no | LZO-compressed extent decoding via `lzokay` (rare in modern installs) |
| `std` | no | enables `std::error::Error` impl on `Error` (host-only) |

For UEFI bootloaders that may encounter any compression on `/boot`,
enable all three: `features = ["zstd", "zlib", "lzo"]`.

## Documentation

- [`docs/SPEC-LAMBUTTER.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/SPEC-LAMBUTTER.md) — design spec, on-disk format scope
- [`docs/FEATURES.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/FEATURES.md) — exhaustive feature inventory + non-features
- [`docs/SUPPORTED-SCENARIOS.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/SUPPORTED-SCENARIOS.md) — distro × btrfs-config coverage matrix
- [`docs/CONSUMER-GUIDE.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/CONSUMER-GUIDE.md) — integrating lambutter into a downstream `no_std` Rust project
- [`docs/TROUBLESHOOTING.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/TROUBLESHOOTING.md) — error catalogue (symptom → cause → fix)
- [`docs/TESTING-AND-FUZZING-PLAN.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/TESTING-AND-FUZZING-PLAN.md) — test/fuzz strategy + validation results
- [`docs/PRE-PUBLISH-AND-TESTING-PLAN.md`](https://github.com/lamco-admin/lambutter/blob/main/docs/PRE-PUBLISH-AND-TESTING-PLAN.md) — pre-publish hygiene checklist
- [`CHANGELOG.md`](https://github.com/lamco-admin/lambutter/blob/main/CHANGELOG.md) — version history

## License

Dual-licensed under MIT or Apache-2.0, at your option, copyright Lamco
Development LLC. See
[`LICENSE-MIT`](https://github.com/lamco-admin/lambutter/blob/main/LICENSE-MIT) and [`LICENSE-APACHE`](https://github.com/lamco-admin/lambutter/blob/main/LICENSE-APACHE).

## Contributing

Issues and pull requests are welcome at
[github.com/lamco-admin/lambutter](https://github.com/lamco-admin/lambutter).
A change to the read path should come with a fixture:
`tests/fixtures/scripts/build.sh` builds every image from a real
`mkfs.btrfs` and kernel mount. Fixture scenarios and per-distro validation
reports are especially useful. See `docs/SPEC-LAMBUTTER.md` for design
constraints before opening a PR.
