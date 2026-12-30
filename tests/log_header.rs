//! A power cut on NTFS while a small log grew could leave it without its
//! header, and the database would not open (found by the power-loss tests,
//! `power_loss/`). See `osfs::start_file` for the cause.

use std::path::Path;
use std::time::Duration;

use flats::{Db, DbOptions, Error};

fn opts() -> DbOptions {
    DbOptions {
        checkpoint_interval: Duration::from_secs(3600),
        ..Default::default()
    }
}

fn open(dir: &Path) -> Db {
    Db::open(dir, &[], opts()).expect("open")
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

fn log(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join("wal.log")).unwrap()
}

/// Row 1 checkpointed, row 2 only in the log.
fn populated(dir: &Path) {
    let db = open(dir);
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);")
        .unwrap();
    insert(&db, 1);
    db.checkpoint().unwrap();
    insert(&db, 2);
}

/// `fsutil` says whether a file has clusters of its own or still lives inside
/// the file system's metadata.
#[cfg(windows)]
#[test]
fn the_log_has_clusters_of_its_own_from_the_start() {
    fn assert_own_clusters(path: &Path) {
        let out = std::process::Command::new("fsutil")
            .args(["file", "queryextents"])
            .arg(path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("LCN"), "{path:?}: {text}");
    }
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert_eq!(log(dir.path()).len(), 8);
    assert_own_clusters(&dir.path().join("wal.log"));
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);")
        .unwrap();
    db.checkpoint().unwrap();
    assert_eq!(log(dir.path()).len(), 8, "truncated");
    assert_own_clusters(&dir.path().join("wal.log"));
}

#[test]
fn a_log_that_lost_its_header_refuses_and_salvage_sets_it_aside() {
    for fill in [0u8, 0xAB] {
        let dir = tempfile::tempdir().unwrap();
        populated(dir.path());
        let mut bytes = log(dir.path());
        bytes[..8].fill(fill);
        std::fs::write(dir.path().join("wal.log"), &bytes).unwrap();
        match Db::open(dir.path(), &[], opts()) {
            Err(Error::CorruptSnapshot(why)) => {
                assert!(why.contains("wal.log"), "{why}");
                assert!(why.contains("salvage"), "{why}");
            }
            Err(other) => panic!("expected CorruptSnapshot, got {other:?}"),
            Ok(_) => panic!("opened a log without its header"),
        }
        assert_eq!(log(dir.path()), bytes, "a refusal changes nothing");
        {
            let db = Db::open_salvage(dir.path(), &[], opts()).unwrap();
            assert_eq!(count(&db), 1, "what was checkpointed");
            insert(&db, 3);
        }
        assert_eq!(
            std::fs::read(dir.path().join("wal.log.damaged")).unwrap(),
            bytes
        );
        assert_eq!(count(&open(dir.path())), 2);
    }
}

/// Older builds made the file first and wrote its header after.
#[test]
fn a_log_nothing_was_ever_written_to_is_a_new_one() {
    for len in [0, 8] {
        let dir = tempfile::tempdir().unwrap();
        populated(dir.path());
        open(dir.path()).close().unwrap();
        std::fs::write(dir.path().join("wal.log"), vec![0u8; len]).unwrap();
        let db = open(dir.path());
        assert_eq!(count(&db), 2);
        insert(&db, 3);
        drop(db);
        assert_eq!(count(&open(dir.path())), 3);
    }
}
