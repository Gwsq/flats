//! `wal.log` holds every write since the last checkpoint. When it went missing,
//! the database used to open with a new, empty log and no error, and those
//! writes were gone. Found by the power-loss tests (`power_loss/`).

use std::path::Path;
use std::time::Duration;

use flats::{Db, DbOptions, Error, RegValue};

fn opts() -> DbOptions {
    DbOptions {
        checkpoint_interval: Duration::from_secs(3600),
        ..Default::default()
    }
}

fn open(dir: &Path) -> Db {
    Db::open(dir, &[], opts()).expect("open")
}

fn create(db: &Db, name: &str) {
    db.execute(&format!(
        "CREATE COLLECTION {name} (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);"
    ))
    .unwrap();
}

fn insert(db: &Db, name: &str, id: i64) {
    db.execute(&format!(
        "INSERT INTO {name} (id, vector) VALUES ({id}, [1, 0]);"
    ))
    .unwrap();
}

fn ids(db: &Db, name: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = db
        .execute(&format!("SELECT id FROM {name};"))
        .unwrap()
        .map(|row| match row.unwrap().0[0] {
            RegValue::Int(id) => id,
            ref other => panic!("{other:?}"),
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn assert_refuses(dir: &Path) {
    match Db::open(dir, &[], opts()) {
        Err(Error::CorruptSnapshot(why)) => {
            assert!(why.contains("wal.log"), "{why}");
            assert!(why.contains("salvage"), "{why}");
        }
        Err(other) => panic!("expected CorruptSnapshot, got {other:?}"),
        Ok(_) => panic!("opened without its log"),
    }
    assert!(!dir.join("wal.log").exists(), "a refusal changes nothing");
}

#[test]
fn a_lost_log_refuses_and_salvage_keeps_what_was_checkpointed() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = open(dir.path());
        create(&db, "t");
        insert(&db, "t", 1);
        db.checkpoint().unwrap();
        insert(&db, "t", 2);
    }
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    assert_refuses(dir.path());

    {
        let db = Db::open_salvage(dir.path(), &[], opts()).unwrap();
        assert_eq!(ids(&db, "t"), vec![1]);
        insert(&db, "t", 3);
    } // crash: row 3 is only in the new log
    let db = open(dir.path());
    assert_eq!(ids(&db, "t"), vec![1, 3]);
}

#[test]
fn a_log_lost_before_the_first_checkpoint_refuses() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = open(dir.path());
        create(&db, "t");
        insert(&db, "t", 1);
    }
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    assert_refuses(dir.path());
}

#[test]
fn losing_the_log_and_the_catalog_together_refuses() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = open(dir.path());
        create(&db, "t");
        insert(&db, "t", 1);
    } // never checkpointed: the stores on disk are still empty
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    std::fs::remove_file(dir.path().join("catalog.snap")).unwrap();
    assert!(matches!(
        Db::open(dir.path(), &[], opts()),
        Err(Error::CorruptSnapshot(_))
    ));
}

/// One collection's checkpoint can be ahead of another's. Without a log to
/// say how far the numbering got, new records must still be numbered above
/// both, or recovery takes them for ones the store ahead already has.
#[test]
fn writes_after_a_salvage_survive_when_the_stores_are_at_different_points() {
    let dir = tempfile::tempdir().unwrap();
    let behind = dir.path().join("collection-1");
    let saved = tempfile::tempdir().unwrap();
    {
        let db = open(dir.path());
        create(&db, "ahead");
        create(&db, "behind");
        db.close().unwrap();
    }
    for file in ["vectors.idx", "metadata.snap", "tuples.snap"] {
        std::fs::copy(behind.join(file), saved.path().join(file)).unwrap();
    }
    {
        let db = open(dir.path());
        for id in 0..20 {
            insert(&db, "ahead", id);
        }
        db.close().unwrap();
    }
    for file in ["vectors.idx", "metadata.snap", "tuples.snap"] {
        std::fs::copy(saved.path().join(file), behind.join(file)).unwrap();
    }
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    {
        let db = Db::open_salvage(dir.path(), &[], opts()).unwrap();
        insert(&db, "ahead", 99);
        insert(&db, "behind", 1);
    } // crash
    let db = open(dir.path());
    assert_eq!(ids(&db, "ahead").len(), 21);
    assert_eq!(ids(&db, "behind"), vec![1]);
}

#[test]
fn a_first_open_cut_short_before_the_log_still_opens() {
    // Builds before this one wrote the (empty) catalog first.
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).close().unwrap();
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    let db = open(dir.path());
    create(&db, "t");
    insert(&db, "t", 1);
    assert_eq!(ids(&db, "t"), vec![1]);
}

/// What a cleanup that deletes only files leaves behind.
#[test]
fn empty_collection_directories_are_not_a_lost_database() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("collection-0")).unwrap();
    std::fs::create_dir(dir.path().join("collection-1.gen-2")).unwrap();
    let db = open(dir.path());
    create(&db, "t");
    insert(&db, "t", 1);
    drop(db);
    assert_eq!(ids(&open(dir.path()), "t"), vec![1]);
}
