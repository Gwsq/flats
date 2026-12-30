//! Metadata layer (Phase 4).
//!
//! Three sub-phases, built in order:
//!
//!   * **4a — [`index`]**: the metadata *index*. Answers "which ordinals have
//!     column X = / < / > value V?" as RoaringBitmaps. Knows set membership
//!     only; cannot give values back.
//!   * **4b — [`tuples`]**: the tuple *store*. Answers "what are the actual
//!     values at ordinal N?" for SEARCH's RETURNING clause. The inverse
//!     access path of 4a.
//!   * **4c — WAL integration**: `Record::Insert` grows a metadata row and the
//!     engine's `IndexApplier` fans each record out to all three subsystems
//!     (FlatIndex + MetadataIndex + TupleStore). 4c edits `wal.rs` and
//!     `engine/mod.rs`, not this module — the full guide lives in
//!     `docs/phase-4c-wal-integration.md`.
//!
//! Shared plain-data vocabulary (Ordinal, Lsn, Value, Schema, …) lives in
//! [`common`]; both stores speak only those types.

pub mod common;
pub mod index;
pub mod tuples;

pub use common::{
    ColumnId, ColumnLocation, ColumnSpec, ColumnType, DeclarationOrdinal, Lsn, Ordinal, RangeOp,
    Row, Schema, Value, VectorColumn,
};
pub use index::MetadataIndex;
pub use tuples::TupleStore;

/// What a store's `open_reporting` found on disk. Whether a store that came up
/// empty may stay that way is the ENGINE's call, not the store's: only the
/// engine can tell whether the write-ahead log still holds everything the
/// missing file did (see `engine::open_collection_in`).
#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    /// A valid snapshot, checkpointed through this LSN.
    Snapshot(Lsn),
    /// No snapshot file. The store opened empty.
    Missing,
    /// The file failed its magic / version / CRC / decode checks. The store
    /// opened empty; the string says why the file was refused.
    Corrupt(String),
}

impl Loaded {
    /// The LSN the store is durable through: its snapshot's, or 0 when it
    /// opened empty.
    pub fn lsn(&self) -> Lsn {
        match self {
            Loaded::Snapshot(lsn) => *lsn,
            Loaded::Missing | Loaded::Corrupt(_) => Lsn(0),
        }
    }
}

/// For the coverage-guided fuzzer (`fuzz/`): `body` framed as a snapshot
/// file that passes the magic, version, length and CRC checks, so the fuzzer
/// spends its time in the decoding behind them rather than on a checksum it
/// can never forge. The first 8 bytes of `data`, when present, are the LSN.
#[cfg(feature = "internals")]
pub(crate) fn frame_for_fuzz(magic: &[u8; 4], version: u32, data: &[u8]) -> Vec<u8> {
    let (lsn, body) = if data.len() >= 8 { data.split_at(8) } else { (&[0u8; 8][..], data) };
    let mut out = Vec::with_capacity(body.len() + 24);
    out.extend_from_slice(magic);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(lsn);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    let crc = crc32(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// Finish a replacement a power cut caught halfway: NTFS can have removed
/// `name` and not yet have given `tmp` that name. `tmp` was made durable before
/// the rename began, so if `is_whole` agrees, it IS the new file. Returns
/// whether it was moved into place.
///
/// Never when `name` exists: that replacement didn't happen, or had not begun.
/// And `tmp` is never an old leftover, which would undo later writes, because
/// every successful open clears those ([`clear_leftover`]).
pub(crate) fn finish_replace(
    dir: &std::path::Path,
    tmp: &str,
    name: &str,
    is_whole: impl FnOnce(&std::path::Path) -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let (from, to) = (dir.join(tmp), dir.join(name));
    if to.exists() || !from.exists() || !is_whole(&from)? {
        return Ok(false);
    }
    crate::osfs::rename(&from, &to)?;
    crate::osfs::sync_dir(dir)?;
    Ok(true)
}

/// Delete `tmp`, left by a replacement of `name` that never happened. A no-op
/// unless both exist.
pub(crate) fn clear_leftover(dir: &std::path::Path, tmp: &str, name: &str) -> std::io::Result<()> {
    let from = dir.join(tmp);
    if !from.exists() || !dir.join(name).exists() {
        return Ok(());
    }
    std::fs::remove_file(from)?;
    crate::osfs::sync_dir(dir)
}

/// Whether the snapshot file at `path` has the right magic and checksum.
pub(crate) fn snapshot_is_whole(path: &std::path::Path, magic: &[u8; 4]) -> std::io::Result<bool> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.starts_with(magic)
        && bytes
            .split_last_chunk::<4>()
            .is_some_and(|(body, crc)| crc32(body) == u32::from_le_bytes(*crc)))
}

/// Shared CRC-32 over a byte slice — the integrity check trailing every
/// snapshot file (metadata.snap, tuples.snap, catalog.snap).
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Shared crash-safe snapshot persistence for both stores: write to a temp
/// file, make its bytes durable, atomically rename over the live snapshot,
/// then fsync the directory so the rename itself survives a crash. A crash at
/// ANY point leaves either the old complete snapshot or the new complete one —
/// never a torn file. Except on NTFS, where a power cut can leave neither
/// under the live name, only the complete .tmp: see [`finish_replace`].
pub(crate) fn write_snapshot_atomic(
    dir: &std::path::Path,
    tmp_name: &str,
    snap_name: &str,
    bytes: &[u8],
) -> crate::error::Result<()> {
    use std::io::Write as _;
    let tmp = dir.join(tmp_name);
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        // File bytes durable BEFORE the rename: without this, the rename can
        // hit disk before the data and a crash leaves a complete-looking
        // snapshot full of garbage (the CRC would catch it, but a checkpoint
        // would be silently lost).
        f.sync_all()?;
    }
    fail_point!("snapshot.before_rename");
    crate::osfs::rename(&tmp, &dir.join(snap_name))?;
    // The rename is a directory-entry mutation; fsync the dir or it can
    // evaporate on crash.
    crate::osfs::sync_dir(dir)?;
    Ok(())
}
