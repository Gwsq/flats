//! Where a directory in use can't be renamed (Windows), a small file,
//! `collection-{id}.current`, says which copy of a collection is the current
//! one. A power cut can lose it while it is being replaced (see
//! `tests/interrupted_replace.rs`). Open then took every copy for an
//! unfinished one and deleted them all.
//!
//! `osfs::force_pointer_flip` selects that path on every system.

use std::path::Path;
use std::time::Duration;

use flats::{CompactionOptions, Db, DbOptions, Error};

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

/// Compacted `times` times in one session, then crashed. Holds five rows,
/// one of them only in the log.
fn compacted(dir: &Path, times: u64) {
    let db = open(dir).unwrap();
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 64);")
        .unwrap();
    let times = times as i64;
    for id in 0..times + 4 {
        insert(&db, id);
    }
    for id in 0..times {
        db.execute(&format!("DELETE FROM t WHERE id = {id};"))
            .unwrap();
        assert!(db.compact_now(0).unwrap());
    }
    insert(&db, 100); // after the last flip: only in the log
    let generation = dir.join(format!("collection-0.gen-{times}"));
    assert!(generation.exists() && !dir.join("collection-0").exists());
}

fn insert(db: &Db, id: i64) {
    db.execute(&format!(
        "INSERT INTO t (id, vector) VALUES ({id}, [1, 0]);"
    ))
    .unwrap();
}

fn count(db: &Db) -> usize {
    db.execute("SELECT id FROM t;").unwrap().count()
}

#[test]
fn a_pointer_left_under_its_temporary_name_is_put_back() {
    for times in [1, 2, 3] {
        let dir = tempfile::tempdir().unwrap();
        compacted(dir.path(), times);
        std::fs::rename(
            dir.path().join("collection-0.current"),
            dir.path().join("collection-0.current.tmp"),
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(count(&open(dir.path()).unwrap()), 5, "flips: {times}");
        }
    }
}

#[test]
fn a_lost_pointer_refuses_and_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    compacted(dir.path(), 2);
    let pointer = dir.path().join("collection-0.current");
    let saved = std::fs::read(&pointer).unwrap();
    std::fs::remove_file(&pointer).unwrap();
    for _ in 0..2 {
        match open(dir.path()) {
            Err(Error::CorruptSnapshot(why)) => assert!(why.contains("current"), "{why}"),
            Err(other) => panic!("expected CorruptSnapshot, got {other:?}"),
            Ok(_) => panic!("opened without knowing which copy is current"),
        }
    }
    std::fs::write(&pointer, saved).unwrap();
    assert_eq!(count(&open(dir.path()).unwrap()), 5);
}

/// The first compaction replaces no pointer: until its rename lands, the
/// original directory is the collection, however complete the copy looks.
#[test]
fn a_first_flip_that_never_happened_stays_undone() {
    let dir = tempfile::tempdir().unwrap();
    compacted(dir.path(), 1);
    let pointer = std::fs::read(dir.path().join("collection-0.current")).unwrap();
    drop(open(dir.path()).unwrap()); // settles into `collection-0`
    let generation = dir.path().join("collection-0.gen-1");
    std::fs::create_dir(&generation).unwrap();
    std::fs::write(generation.join("vectors.idx"), b"an unfinished copy").unwrap();
    std::fs::write(dir.path().join("collection-0.current.tmp"), pointer).unwrap();
    assert_eq!(count(&open(dir.path()).unwrap()), 5);
}
