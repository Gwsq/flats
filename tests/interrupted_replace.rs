//! Flats replaces a file by renaming `X.tmp` over `X`. On NTFS a power cut can
//! catch that halfway, with `X` gone and only the complete `X.tmp` left (found
//! by the power-loss tests, `power_loss/`). Open used to ignore the `.tmp`.

use std::path::Path;
use std::time::Duration;

use flats::{CompactionOptions, Db, DbOptions, Error, RegValue};

const FILES: [&str; 4] = [
    "catalog.snap",
    "wal.log",
    "collection-0/metadata.snap",
    "collection-0/tuples.snap",
];

fn open(dir: &Path) -> Result<Db, Error> {
    Db::open(
        dir,
        &[],
        DbOptions {
            checkpoint_interval: Duration::from_secs(3600),
            compaction: CompactionOptions {
                enabled: false,
                ..Default::default()
            },
        },
    )
}

fn insert(db: &Db, id: i64) {
    db.execute(&format!(
        "INSERT INTO t (id, vector) VALUES ({id}, [1, 0]);"
    ))
    .unwrap();
}

fn ids(db: &Db) -> Vec<i64> {
    let mut ids: Vec<i64> = db
        .execute("SELECT id FROM t;")
        .unwrap()
        .map(|row| match row.unwrap().0[0] {
            RegValue::Int(id) => id,
            ref other => panic!("{other:?}"),
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// Rows 1 and 2 are checkpointed; row 3 is only in the log.
fn populated(dir: &Path) {
    let db = open(dir).unwrap();
    db.execute("CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 100);")
        .unwrap();
    insert(&db, 1);
    insert(&db, 2);
    db.checkpoint().unwrap();
    insert(&db, 3);
}

fn tmp(file: &str) -> String {
    format!("{file}.tmp")
}

#[test]
fn a_replacement_caught_halfway_is_finished() {
    for file in FILES {
        let dir = tempfile::tempdir().unwrap();
        populated(dir.path());
        std::fs::rename(dir.path().join(file), dir.path().join(tmp(file))).unwrap();
        for _ in 0..2 {
            let db = open(dir.path()).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(ids(&db), [1, 2, 3], "{file}");
        }
        assert!(!dir.path().join(tmp(file)).exists(), "{file}");
    }
}

#[test]
fn a_damaged_copy_is_not_used() {
    for file in FILES {
        let dir = tempfile::tempdir().unwrap();
        populated(dir.path());
        let good = std::fs::read(dir.path().join(file)).unwrap();
        std::fs::remove_file(dir.path().join(file)).unwrap();
        for at in [0, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 0x40;
            std::fs::write(dir.path().join(tmp(file)), &bad).unwrap();
            assert!(
                matches!(open(dir.path()), Err(Error::CorruptSnapshot(_))),
                "{file}, byte {at}"
            );
            assert!(!dir.path().join(file).exists(), "{file}, byte {at}");
        }
        // Cut short, as if it had never been completely written.
        std::fs::write(dir.path().join(tmp(file)), &good[..good.len() - 1]).unwrap();
        assert!(open(dir.path()).is_err(), "{file}, cut short");
    }
}

/// A `.tmp` from a replacement that never happened must not wait around: if
/// the real file were lost later, using it would undo every write since.
#[test]
fn an_old_copy_never_stands_in_for_a_newer_file() {
    for file in FILES {
        let dir = tempfile::tempdir().unwrap();
        populated(dir.path());
        std::fs::copy(dir.path().join(file), dir.path().join(tmp(file))).unwrap();
        {
            let db = open(dir.path()).unwrap();
            assert!(!dir.path().join(tmp(file)).exists(), "{file}: cleared");
            insert(&db, 4);
        }
        std::fs::remove_file(dir.path().join(file)).unwrap();
        assert!(
            matches!(open(dir.path()), Err(Error::CorruptSnapshot(_))),
            "{file}"
        );
    }
}
