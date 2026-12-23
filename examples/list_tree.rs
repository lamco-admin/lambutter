//! Walk a btrfs image with lambutter and print one line per entry, so the
//! output can be diffed against a listing of the same filesystem mounted by
//! Linux.
//!
//! Usage: list_tree IMAGE [--subvol-id N | --subvol-path /P]
//!
//! Line formats: `d PATH MODE`, `f PATH MODE SIZE SHA256`, `l PATH TARGET`,
//! `o PATH`, and `D PATH COUNT SHA256` for directories over 2,500 entries
//! (names are digested and only the first and last three are read in full).
//! Each file is read whole and again in 1 MiB windows, and any disagreement
//! prints an `X` line.

#![expect(
    clippy::unwrap_used,
    reason = "a diagnostic tool may panic on a bad argument"
)]

use std::{fs::File, os::unix::fs::FileExt, process::ExitCode};

use lambutter::{BlockRead, Btrfs, Path};
use sha2::{Digest, Sha256};

struct Img(File);

#[derive(Debug)]
struct IoErr;

impl BlockRead for Img {
    type Error = IoErr;
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<(), IoErr> {
        self.0.read_exact_at(buf, off).map_err(|_| IoErr)
    }
}

fn esc(b: &[u8]) -> String {
    b.iter()
        .map(|&c| {
            if (0x20..0x7f).contains(&c) && c != 0x5c {
                (c as char).to_string()
            } else {
                format!("\\x{c:02x}")
            }
        })
        .collect()
}

fn hex(d: &[u8]) -> String {
    use std::fmt::Write as _;
    d.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn join(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut p = dir.to_vec();
    if p != b"/" {
        p.push(b'/');
    }
    p.extend_from_slice(name);
    p
}

fn walk(fs: &mut Btrfs<Img>, dir: &[u8], out: &mut Vec<String>) {
    let lp = Path::new(dir).unwrap();
    let mut entries = match fs.read_dir(lp) {
        Ok(e) => e,
        Err(e) => {
            out.push(format!("E {} read_dir {e:?}", esc(dir)));
            return;
        }
    };
    entries.retain(|e| e.name != b"." && e.name != b"..");
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    if entries.len() > 2500 {
        let mut h = Sha256::new();
        for e in &entries {
            h.update(&e.name);
            h.update(b"\n");
        }
        out.push(format!(
            "D {} {} {}",
            esc(dir),
            entries.len(),
            hex(&h.finalize())
        ));
        let n = entries.len();
        entries = entries
            .iter()
            .enumerate()
            .filter(|(i, _)| *i < 3 || *i >= n - 3)
            .map(|(_, e)| e.clone())
            .collect();
    }
    for e in entries {
        let p = join(dir, &e.name);
        let lp = Path::new(&p).unwrap();
        let md = match fs.metadata(&e.inode) {
            Ok(m) => m,
            Err(err) => {
                out.push(format!("E {} metadata {err:?}", esc(&p)));
                continue;
            }
        };
        if md.is_symlink() {
            match fs.read_link(lp) {
                Ok(t) => out.push(format!("l {} {}", esc(&p), esc(&t))),
                Err(err) => out.push(format!("E {} read_link {err:?}", esc(&p))),
            }
        } else if md.is_dir() {
            out.push(format!("d {} {:o}", esc(&p), md.mode & 0o7777));
            walk(fs, &p, out);
        } else if md.is_file() {
            let whole = fs.read_file(lp);
            let mut chunked = Vec::new();
            let mut off = 0u64;
            let mut buf = vec![0u8; 1 << 20];
            let mut cerr = None;
            loop {
                match fs.read_file_at(&e.inode, off, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        chunked.extend_from_slice(&buf[..n]);
                        off += n as u64;
                    }
                    Err(err) => {
                        cerr = Some(format!("{err:?}"));
                        break;
                    }
                }
            }
            match (&whole, &cerr) {
                (_, Some(c)) => out.push(format!("E {} read_file_at {c}", esc(&p))),
                (Ok(w), None) => {
                    if *w != chunked {
                        out.push(format!("X {} whole and chunked reads differ", esc(&p)));
                    }
                    out.push(format!(
                        "f {} {:o} {} {} {}",
                        esc(&p),
                        md.mode & 0o7777,
                        md.nlink,
                        w.len(),
                        hex(&Sha256::digest(w))
                    ));
                }
                (Err(err), None) => {
                    // read_file refuses what read_file_at (LamBoot's call) reads, by design
                    out.push(format!(
                        "f {} {:o} {} {} {}",
                        esc(&p),
                        md.mode & 0o7777,
                        md.nlink,
                        chunked.len(),
                        hex(&Sha256::digest(&chunked))
                    ));
                    out.push(format!("W {} read_file refused {err:?}", esc(&p)));
                }
            }
        } else {
            out.push(format!("o {}", esc(&p)));
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let f = File::open(&args[1]).unwrap();
    let size = f.metadata().unwrap().len();
    let r = Img(f);
    let opened = match args.get(2).map(String::as_str) {
        Some("--subvol-id") => Btrfs::open_subvol_id(r, size, args[3].parse().unwrap()),
        Some("--subvol-path") => {
            Btrfs::open_subvol_path(r, size, Path::new(args[3].as_bytes()).unwrap())
        }
        _ => Btrfs::open(r, size),
    };
    let mut fs = match opened {
        Ok(fs) => fs,
        Err(e) => {
            println!("OPEN-ERR {e:?}");
            return ExitCode::from(2);
        }
    };
    println!("OPEN-OK subvol={}", fs.subvolume());
    let mut out = Vec::new();
    walk(&mut fs, b"/", &mut out);
    out.sort();
    for l in out {
        println!("{l}");
    }
    ExitCode::SUCCESS
}
