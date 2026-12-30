//! What a refusal to open says about the files must be true. Before it finds
//! the problem, open may have finished what an interrupted compaction left, so
//! it can't say that nothing changed; only that no data was deleted.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use flats::{CompactionOptions, Db, DbOptions, Error};

fn open(dir: &Path) -> flats::Result<Db> {
    flats::osfs::force_pointer_flip(true); // the layout whose settling moves files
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

/// The contents of every file in `dir`'s collections, wherever they are.
fn data(dir: &Path) -> BTreeSet<Vec<u8>> {
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            for file in std::fs::read_dir(path).unwrap() {
                found.insert(std::fs::read(file.unwrap().path()).unwrap());
            }
        }
    }
    found
}

#[test]
fn a_refusal_that_moved_files_does_not_claim_otherwise() {
    for victim in ["tuples.snap", "metadata.snap", "vectors.idx"] {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = open(dir.path()).unwrap();
            db.execute(
                "CREATE COLLECTION t (id INT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 64);",
            )
            .unwrap();
            db.execute("INSERT INTO t (id, vector) VALUES (1, [1, 0]), (2, [0, 1]);")
                .unwrap();
            db.execute("DELETE FROM t WHERE id = 1;").unwrap();
            assert!(db.compact_now(0).unwrap());
        }
        let generation = dir.path().join("collection-0.gen-1");
        std::fs::remove_file(generation.join(victim)).unwrap();
        let before = data(dir.path());

        match open(dir.path()) {
            Err(Error::CorruptSnapshot(why)) => {
                assert!(why.contains(victim), "{why}");
                assert!(why.contains("No data was deleted"), "{why}");
                assert!(!why.to_lowercase().contains("nothing was"), "{why}");
            }
            Err(other) => panic!("expected CorruptSnapshot, got {other:?}"),
            Ok(_) => panic!("opened without {victim}"),
        }
        assert!(!generation.exists(), "this open did move files");
        assert!(data(dir.path()) == before, "{victim}: and kept them all");
    }
}
