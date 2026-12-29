//! Compaction where an open directory can't be renamed (Windows): the commit
//! is a pointer file, not a rename. See `engine::compact`.
//!
//! `osfs::force_pointer_flip` selects that path on every system, so it is
//! tested on every system. This file covers what is specific to it: the
//! layout, each state a crash can leave, and moving a database between
//! systems. For the rest, run the whole suite this way:
//!
//! ```sh
//! FLATS_POINTER_FLIP=1 cargo test
//! ```

mod sim;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flats::{CompactionOptions, Db, DbOptions, Error, RegValue};
use sim::{Sim, env_u64, gen_workload};

fn open(dir: &Path) -> flats::Result<Db> {
    flats::osfs::force_pointer_flip(true);
    let compaction = CompactionOptions {
        enabled: false,
        ..Default::default()
    };
    Db::open(
        dir,
        &[],
        DbOptions {
            checkpoint_interval: Duration::from_secs(3600),
            compaction,
        },
    )
}

fn create(db: &Db) {
    db.execute("CREATE COLLECTION docs (id INT PRIMARY KEY, vector VECTOR(2), n INT) WITH (capacity = 64);")
        .unwrap();
}

fn put(db: &Db, ids: std::ops::Range<i64>) {
    for id in ids {
        db.execute(&format!(
            "INSERT INTO docs (id, vector, n) VALUES ({id}, [{id}.0, 1.0], {});",
            id * 10
        ))
        .unwrap();
    }
}

fn del(db: &Db, id: i64) {
    db.execute(&format!("DELETE FROM docs WHERE id = {id};"))
        .unwrap();
}

/// Every id, after checking each row still carries its own vector and value.
fn ids(db: &Db) -> Vec<i64> {
    let mut out: Vec<i64> = db
        .execute("SELECT id, n, vector FROM docs;")
        .unwrap()
        .map(|row| match row.unwrap().0.as_slice() {
            [RegValue::Int(id), RegValue::Int(n), RegValue::Vector(v)] => {
                assert_eq!(
                    (*n, v.to_vec()),
                    (id * 10, vec![*id as f32, 1.0]),
                    "row {id}"
                );
                *id
            }
            other => panic!("unexpected row {other:?}"),
        })
        .collect();
    out.sort_unstable();
    out
}

/// The entries of the database directory that belong to a collection.
fn layout(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("collection-"))
        .collect()
}

fn names(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

/// Copy a database directory: what a crash (or a user) would leave behind.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else if entry.file_name() != "LOCK" {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// A database whose collection was compacted once and is still open, so its
/// home is generation 1. Rows 0, 2 and 4 to 9 are live.
fn compacted(dir: &Path) -> Db {
    let db = open(dir).unwrap();
    create(&db);
    put(&db, 0..8);
    del(&db, 1);
    del(&db, 3);
    assert!(db.compact_now(0).unwrap());
    put(&db, 8..10); // after the flip: only in the log
    db
}

const LIVE: [i64; 8] = [0, 2, 4, 5, 6, 7, 8, 9];

#[test]
fn a_flip_moves_the_pointer_and_the_next_open_restores_the_usual_layout() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(dir.path());
    assert_eq!(
        layout(dir.path()),
        names(&["collection-0.current", "collection-0.gen-1"])
    );
    assert_eq!(ids(&db), LIVE);
    db.close().unwrap();

    let db = open(dir.path()).unwrap();
    assert_eq!(layout(dir.path()), names(&["collection-0"]));
    assert_eq!(ids(&db), LIVE);
    db.close().unwrap();
}

#[test]
fn compacting_again_and_again_leaves_one_generation() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(dir.path());
    let mut want = LIVE.to_vec();
    for n in 2..6 {
        del(&db, want.remove(0));
        db.checkpoint().unwrap(); // must land in the generation in use
        assert!(db.compact_now(0).unwrap());
        assert_eq!(
            layout(dir.path()),
            names(&["collection-0.current", &format!("collection-0.gen-{n}")])
        );
        assert_eq!(ids(&db), want);
    }
    drop(db); // no final checkpoint asked for
    let db = open(dir.path()).unwrap();
    assert_eq!(ids(&db), want);
    // Numbering starts over, on a name an earlier generation used.
    del(&db, want.remove(0));
    assert!(db.compact_now(0).unwrap());
    assert_eq!(ids(&db), want);
    db.close().unwrap();
}

#[test]
fn a_query_keeps_the_generation_it_started_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path()).unwrap();
    create(&db);
    put(&db, 0..8);
    let reader = db.reader(0).unwrap();
    for id in 0..4 {
        del(&db, id);
        assert!(db.compact_now(0).unwrap());
    }
    // The first generation: every row, at its first ordinal.
    for id in 0..8u32 {
        assert_eq!(
            reader.vector_at(flats::Ordinal(id)).unwrap(),
            [id as f32, 1.0]
        );
    }
    assert_eq!(ids(&db), [4, 5, 6, 7]);
    drop(reader);
    db.close().unwrap();
    assert_eq!(ids(&open(dir.path()).unwrap()), [4, 5, 6, 7]);
}

/// A reader can outlive its `Db`. On Windows its mapping then pins the
/// current generation, which can't be moved home; the open must still work.
#[test]
fn a_reader_that_outlives_the_database_does_not_stop_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(dir.path());
    let reader = db.reader(0).unwrap();
    db.close().unwrap();
    let db = open(dir.path()).unwrap();
    assert_eq!(ids(&db), LIVE);
    put(&db, 10..11);
    del(&db, 0);
    assert!(db.compact_now(0).unwrap());
    assert_eq!(reader.vector_at(flats::Ordinal(0)).unwrap(), [0.0, 1.0]);
    db.close().unwrap();
    drop(reader);
    let db = open(dir.path()).unwrap();
    assert_eq!(ids(&db), [2, 4, 5, 6, 7, 8, 9, 10]);
    assert_eq!(layout(dir.path()), names(&["collection-0"]));
}

/// Every state in the module's crash table, built by hand from a copy of a
/// database that was still running.
#[test]
fn every_state_a_crash_can_leave_opens_with_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(&dir.path().join("db"));
    type Damage = fn(PathBuf);
    let states: [(&str, Damage); 6] = [
        ("right after the commit", |_| {}),
        ("the replaced directory not deleted", |d| {
            std::fs::create_dir(d.join("collection-0")).unwrap();
            std::fs::write(d.join("collection-0/vectors.idx"), b"stale").unwrap();
        }),
        ("the next copy half built", |d| {
            std::fs::create_dir(d.join("collection-0.gen-2")).unwrap();
            std::fs::write(d.join("collection-0.gen-2/vectors.idx.tmp"), b"half").unwrap();
        }),
        ("the next pointer half written", |d| {
            std::fs::write(d.join("collection-0.current.tmp"), b"FG").unwrap();
        }),
        ("settling, after the rename", |d| {
            std::fs::rename(d.join("collection-0.gen-1"), d.join("collection-0")).unwrap();
        }),
        ("settling, after the pointer went", |d| {
            std::fs::rename(d.join("collection-0.gen-1"), d.join("collection-0")).unwrap();
            std::fs::remove_file(d.join("collection-0.current")).unwrap();
        }),
    ];
    for (i, (what, damage)) in states.into_iter().enumerate() {
        let at = dir.path().join(format!("crash-{i}"));
        copy(&dir.path().join("db"), &at);
        damage(at.clone());
        for round in 0..2 {
            let db = open(&at).unwrap_or_else(|e| panic!("{what}, open {round}: {e}"));
            assert_eq!(ids(&db), LIVE, "{what}, open {round}");
            assert_eq!(
                layout(&at),
                names(&["collection-0"]),
                "{what}, open {round}"
            );
        }
    }
    db.close().unwrap();
}

/// A copy that never committed is not the collection, whatever it holds.
#[test]
fn a_crash_before_the_commit_keeps_the_old_generation() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path()).unwrap();
    create(&db);
    put(&db, 0..4);
    db.close().unwrap();
    std::fs::create_dir(dir.path().join("collection-0.gen-1")).unwrap();
    std::fs::write(dir.path().join("collection-0.gen-1/vectors.idx"), b"half").unwrap();
    let db = open(dir.path()).unwrap();
    assert_eq!(ids(&db), [0, 1, 2, 3]);
    assert_eq!(layout(dir.path()), names(&["collection-0"]));
}

#[test]
fn a_damaged_pointer_is_refused_and_nothing_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    compacted(dir.path()).close().unwrap();
    let pointer = dir.path().join("collection-0.current");
    let good = std::fs::read(&pointer).unwrap();
    let before = layout(dir.path());
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x40;
        std::fs::write(&pointer, &bad).unwrap();
        assert!(
            matches!(open(dir.path()), Err(Error::CorruptSnapshot(_))),
            "byte {at}"
        );
    }
    for bad in [&good[..0], &good[..19], &[good.as_slice(), &[0]].concat()] {
        std::fs::write(&pointer, bad).unwrap();
        assert!(matches!(open(dir.path()), Err(Error::CorruptSnapshot(_))));
    }
    assert_eq!(layout(dir.path()), before);
    std::fs::write(&pointer, good).unwrap();
    assert_eq!(ids(&open(dir.path()).unwrap()), LIVE);
}

#[test]
fn a_pointer_to_a_missing_generation_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    compacted(dir.path()).close().unwrap();
    std::fs::remove_dir_all(dir.path().join("collection-0.gen-1")).unwrap();
    assert!(matches!(open(dir.path()), Err(Error::CorruptSnapshot(_))));
}

/// `snapshot_corruption.rs` checks both of these against `collection-0/`,
/// where a rename puts the compacted stores; here they are in `.gen-1`.
#[test]
fn a_damaged_store_in_the_current_generation_refuses_and_salvages() {
    for victim in ["metadata.snap", "tuples.snap"] {
        let dir = tempfile::tempdir().unwrap();
        drop(compacted(dir.path())); // a crash: no final checkpoint
        let path = dir.path().join("collection-0.gen-1").join(victim);
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x5A;
        std::fs::write(&path, bytes).unwrap();
        match open(dir.path()) {
            Err(Error::CorruptSnapshot(why)) => assert!(why.contains(victim), "{why}"),
            Err(other) => panic!("{victim}: {other:?}"),
            Ok(_) => panic!("{victim}: opened with rows missing"),
        }
        let db = Db::open_salvage(dir.path(), &[], DbOptions::default()).unwrap();
        // `ids` checks each row against its own key: no record from before the
        // flip may land on a renumbered row.
        let got = ids(&db);
        assert!(got.iter().all(|id| LIVE.contains(id)), "{victim}: {got:?}");
        assert!(
            got.contains(&8) && got.contains(&9),
            "{victim}: only in the log: {got:?}"
        );
    }
}

#[test]
fn a_backup_has_the_usual_layout() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(&dir.path().join("db"));
    let dest = dir.path().join("backup");
    db.backup(&dest).unwrap();
    assert_eq!(layout(&dest), names(&["collection-0"]));
    assert_eq!(ids(&open(&dest).unwrap()), LIVE);
    db.close().unwrap();
}

#[test]
fn dropping_a_compacted_collection_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = compacted(dir.path());
    db.execute("DROP COLLECTION docs;").unwrap();
    assert_eq!(layout(dir.path()), names(&[]));
    db.close().unwrap();
    // A crash in the middle of the drop: the next open finishes it.
    std::fs::create_dir(dir.path().join("collection-0.gen-1")).unwrap();
    std::fs::write(dir.path().join("collection-0.current"), b"left over").unwrap();
    let db = open(dir.path()).unwrap();
    assert_eq!(layout(dir.path()), names(&[]));
    create(&db);
    assert_eq!(ids(&db), []);
}

/// The simulator's random workloads, compactions, crashes, drops and backups
/// included, against its model.
#[test]
fn random_workloads_agree_with_the_model() {
    flats::osfs::force_pointer_flip(true);
    let base = env_u64("FLATS_SIM_SEED_BASE", 0);
    for seed in base..base + env_u64("FLATS_SIM_SEEDS", 30) {
        let ops = gen_workload(seed, 200);
        if let Err((i, e)) = Sim::new(seed).run(&ops, 20) {
            panic!("seed {seed}, op {i}: {e}");
        }
    }
}
