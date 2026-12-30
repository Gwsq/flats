//! `catalog.snap` lists the collections. When it went missing, the database
//! used to open as a new, empty one with no error, and the next CREATE
//! COLLECTION deleted the old rows to reuse their id. Found by the power-loss
//! tests: NTFS can lose a file that was being replaced (`power_loss/`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use flats::{CollectionConfig, ColumnSpec, ColumnType, Db, DbOptions, Error, Schema};

fn opts() -> DbOptions {
    DbOptions {
        checkpoint_interval: Duration::from_secs(3600),
        ..Default::default()
    }
}

fn declared() -> CollectionConfig {
    let schema = Schema::from_columns(vec![
        ColumnSpec::Key {
            name: "id".into(),
            ty: ColumnType::Int,
        },
        ColumnSpec::Vector {
            name: "vector".into(),
            dim: std::num::NonZeroUsize::new(2).unwrap(),
        },
    ])
    .unwrap();
    CollectionConfig {
        id: 0,
        name: "t".into(),
        capacity: 10,
        schema,
    }
}

fn populated(dir: &Path) {
    let db = Db::open(dir, &[], opts()).unwrap();
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);")
        .unwrap();
    db.execute("INSERT INTO t (id, vector) VALUES (1, [1, 0]), (2, [0, 1]);")
        .unwrap();
    db.close().unwrap();
}

/// Every file under `dir` with its contents, but not the lock file.
fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else if path.file_name().unwrap() != "LOCK" {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path.display().to_string(), bytes);
            }
        }
    }
    found
}

fn assert_refuses(dir: &Path) {
    let before = contents(dir);
    for salvage in [false, true] {
        let opened = if salvage {
            Db::open_salvage(dir, &[], opts())
        } else {
            Db::open(dir, &[], opts())
        };
        match opened {
            Err(Error::CorruptSnapshot(why)) => {
                assert!(why.contains("catalog.snap"), "{why}");
                assert!(why.contains("missing"), "{why}");
            }
            Err(other) => panic!("expected CorruptSnapshot, got {other:?}"),
            Ok(_) => panic!("opened without its catalog (salvage: {salvage})"),
        }
    }
    assert!(contents(dir) == before, "a refusal must change nothing");
}

#[test]
fn a_lost_catalog_refuses_and_putting_it_back_recovers_everything() {
    let dir = tempfile::tempdir().unwrap();
    populated(dir.path());
    let catalog = dir.path().join("catalog.snap");
    let saved = std::fs::read(&catalog).unwrap();
    std::fs::remove_file(&catalog).unwrap();
    assert_refuses(dir.path());

    std::fs::write(&catalog, saved).unwrap();
    let db = Db::open(dir.path(), &[], opts()).unwrap();
    assert_eq!(db.execute("SELECT id FROM t;").unwrap().count(), 2);
}

#[test]
fn records_that_do_not_go_back_to_the_start_are_enough_to_refuse() {
    let dir = tempfile::tempdir().unwrap();
    populated(dir.path());
    let db = Db::open(dir.path(), &[], opts()).unwrap();
    db.execute("INSERT INTO t (id, vector) VALUES (3, [1, 0]);")
        .unwrap();
    drop(db); // only row 3 is still in the log
    std::fs::remove_file(dir.path().join("catalog.snap")).unwrap();
    std::fs::remove_dir_all(dir.path().join("collection-0")).unwrap();
    assert_refuses(dir.path());
}

#[test]
fn a_log_that_holds_the_whole_history_rebuilds_everything() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[], opts()).unwrap();
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);")
        .unwrap();
    db.execute("INSERT INTO t (id, vector) VALUES (1, [1, 0]), (2, [0, 1]);")
        .unwrap();
    drop(db); // never checkpointed
    std::fs::remove_file(dir.path().join("catalog.snap")).unwrap();
    let db = Db::open(dir.path(), &[], opts()).unwrap();
    assert_eq!(db.execute("SELECT id FROM t;").unwrap().count(), 2);
}

#[test]
fn a_collection_the_log_does_not_create_is_enough_to_refuse() {
    // One declared to `open` is in no log record.
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[declared()], opts()).unwrap();
    db.execute("INSERT INTO t (id, vector) VALUES (1, [1, 0]);")
        .unwrap();
    drop(db);
    std::fs::remove_file(dir.path().join("catalog.snap")).unwrap();
    assert_refuses(dir.path());
}

#[test]
fn a_collection_directory_is_enough_to_refuse() {
    let dir = tempfile::tempdir().unwrap();
    populated(dir.path());
    std::fs::remove_file(dir.path().join("catalog.snap")).unwrap();
    std::fs::remove_file(dir.path().join("wal.log")).unwrap();
    assert_refuses(dir.path());
}

#[test]
fn a_directory_with_no_data_is_still_a_new_database() {
    let dir = tempfile::tempdir().unwrap();
    // What an open cut short right at the start leaves, plus a stranger's file.
    std::fs::write(dir.path().join("catalog.snap.tmp"), b"half").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"hello").unwrap();
    for _ in 0..2 {
        let db = Db::open(dir.path(), &[declared()], opts()).unwrap();
        assert_eq!(db.execute("SELECT id FROM t;").unwrap().count(), 0);
        db.close().unwrap();
    }
}
