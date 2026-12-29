# Power-loss findings, 2026-12-29

Collected before fixing anything. Engine under test: `34b30cb`. Each issue that
has been fixed since says so under its title.

## Results

| | cuts checked | failures |
|---|---|---|
| Linux (ext4, ext4 `data=writeback`, xfs) | 5,783 | **0** |
| Windows (NTFS), nothing torn or reordered | 1,290 | **0** |
| Windows (NTFS), unflushed writes torn or reordered | 302 | **4** |

The Windows rows count the final harness only; earlier runs found the same kinds
of failure, and some of the examples below come from them. In every Windows
failure the drive had torn or reordered unflushed writes. A real drive may do
that, but it's the harshest case, and NTFS sometimes damages itself there: the
`churned` control, which has no database in it, lost a file the same way.

## After the fixes

| | cuts checked | failures |
|---|---|---|
| Linux, new recordings | 3,176 | 0 |
| Windows, new recordings | 1,556 | 1, a refusal |
| Windows, 12 cuts that used to fail | 12 | 8, all refusals |

Nothing opened empty or lost a write silently. In every refusal but two, NTFS had
lost or damaged files the database can't do without. The other two are logs
without a header (issue 4) that the old engine recorded; no new recording has one.

One Windows recording (`sim`, seed 7) could not have a quarter of its cuts
checked, because the guest would not release the volume. The engine from before
the fixes does the same on it.

## Issues in Flats

### 1. A missing `catalog.snap` opens as an empty database — critical, every OS

**Fixed:** open refuses and writes nothing, unless nothing would be lost by
starting over. Tests: `tests/missing_catalog.rs`.

`load_catalog` reads "not found" as "new database". Open then succeeds with no
collections and writes an empty catalog over the evidence. If the log still has
records for an old collection, open fails instead (`record references unknown
collection N`), but the empty catalog has been written by then.

The next `CREATE COLLECTION` reuses id 0 and overwrites the leftover rows.

- Seen on Windows: 111 acknowledged statements, then an empty database, no error.
- Reproduced on Linux by deleting the file, including the overwrite by `CREATE`.
- A *damaged* catalog is refused; a comment in `engine/mod.rs` says never to fall
  back to empty. Only *missing* slips through.
- Fix: if there is no catalog but there are collection directories or a log with
  records, refuse to open and write nothing.

### 2. A missing `wal.log` is not noticed — high, every OS

**Fixed:** the log is now created before any collection, so once there is one, a
missing log is refused. Salvage opens with what was checkpointed. (No catalog
change was needed.) Tests: `tests/missing_log.rs`.

Open creates a new log and carries on. Acknowledged writes since the last
checkpoint are gone, without an error.

- Seen on Windows, together with issue 1.
- Reproduced on Linux: 2 rows acknowledged, log deleted, opens with 1 row.
- Fix: have the catalog record that a log exists; refuse if it's gone.

### 3. Replacing a file isn't atomic on NTFS — high, Windows

**Fixed:** open finishes the rename if the `.tmp` is complete, and clears old
`.tmp` files so that a stale one can never be used. The compaction pointer had the
same problem, and losing it deleted every copy of the collection; now it is put
back, or open refuses. Tests: `tests/interrupted_replace.rs`,
`tests/lost_pointer.rs`.

Every snapshot, the catalog and the shortened log are replaced by a rename over
the old file. After a cut, NTFS can have removed the old name without adding the
new one: only `X.tmp` is left, complete and synced. Open ignores it, so this
causes issue 1 (catalog), or a refusal to open (`tuples.snap is missing`).

- The `churned` control shows it even with nothing torn, on 1 cut in one run.
- Fix: on open, if `X` is missing and `X.tmp` passes its checks, finish the rename.

### 4. A log whose first page never landed can't be opened — medium, seen on Windows

**Fixed:** the cause is NTFS keeping a tiny file inside its own metadata and moving
it as it grows. The log is now moved out when it is made, before it holds
anything. A log whose header is lost anyway is refused with a message that says
so, and salvage sets it aside as `wal.log.damaged`. It is not taken for empty,
because the stores can't prove that it was: an acknowledged write may be in the
log only. Tests: `tests/log_header.rs`.

The log's size survives but its first page doesn't, so the header is zeros or old
bytes, and open refuses: `wal has no FWAL header`. In the cases seen, the log held
only the one unacknowledged write, so refusing protected nothing. The message also
blames an old build.

- Reproduced on Linux by zeroing the header of an empty log.
- To check while fixing: whether a small log that is already acknowledged can lose
  its first page as it grows. That would be data loss, and wasn't seen.
- Fix: write the header's page in full, synced, before the first record; treat a
  header that is all zeros as an empty log only when the stores prove that's safe.

### 5. An error says "Nothing was changed" when something was — low

**Fixed:** the messages and docs now say "No data was deleted", which is what a
refusal guarantees. Tests: `tests/refusal_message.rs`.

`tuples.snap is missing … Nothing was changed`, but open had already moved
`collection-0.gen-17` to `collection-0`. Harmless, but wrong.

## Not issues in Flats

- **`UNREADABLE(2)` in a listing:** NTFS lists a file it then can't open. Flats
  can't prevent it, but issues 1 and 2 are how it should notice.
- **ext4 refusing to mount** 24 `shred` cuts: its journal doesn't survive
  512-byte tearing.
- **`PL MOUNT … lock: Access is denied`** on Windows: the guest, not a leaked
  handle. Flats' directory could be renamed after every check.

## What the harness can and can't see

Planted bugs, each in its own build:

| removed | caught |
|---|---|
| fsync of the log | yes |
| flush of the vectors before their header | yes |
| fsync of a snapshot before its rename | yes |
| directory fsync after shortening the log | **no** |

On ext4 and xfs, the next fsync also makes that rename durable, so its absence
can't show. `tests/sync_order.rs` covers that rule.

Not tested: macOS, real drives, btrfs, a full disk during recovery.
