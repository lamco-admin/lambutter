//! The public enums that can gain variants are `#[non_exhaustive]`, so adding
//! one is not a breaking change.
//!
//! This is an external crate, so for an exhaustive enum the wildcard arm below
//! would be unreachable, and `deny(unreachable_patterns)` would fail the build.

#![deny(unreachable_patterns)]

use lambutter::{Error, SliceReadError, SuperblockReason};

#[test]
fn a_downstream_match_needs_a_wildcard_arm() {
    let error = match Error::NotFound {
        Error::Io { .. }
        | Error::BadSuperblock(_)
        | Error::UnsupportedFeature(_)
        | Error::UnsupportedProfile(_)
        | Error::UnsupportedChecksum(_)
        | Error::CsumMismatch { .. }
        | Error::CorruptBtree { .. }
        | Error::NotFound
        | Error::NotARegularFile
        | Error::NotADirectory
        | Error::NotASymlink
        | Error::NotASubvolume
        | Error::BadCompression { .. }
        | Error::OutOfMemory { .. } => "known",
        _ => "future",
    };
    let reason = match SuperblockReason::BadMagic {
        SuperblockReason::BadMagic
        | SuperblockReason::BadCsum
        | SuperblockReason::GenerationSkew
        | SuperblockReason::NoValidCopy
        | SuperblockReason::UnsupportedCsumType
        | SuperblockReason::UnsupportedIncompat
        | SuperblockReason::BadGeometry => "known",
        _ => "future",
    };
    let slice = match SliceReadError::OutOfBounds {
        SliceReadError::OffsetTooLarge | SliceReadError::Overflow | SliceReadError::OutOfBounds => {
            "known"
        }
        _ => "future",
    };
    assert_eq!((error, reason, slice), ("known", "known", "known"));
}
