//! Exact search over a file of real embeddings: the two-pass search against
//! the exhaustive scan. Random vectors (`search_1m`) are close to the best
//! case for the 4-bit bounds; embeddings cluster, so measure those too.
//!
//! The file is raw little-endian `f32`, row after row. Its last 50 rows are
//! held out as queries and everything before them is indexed. Every answer is
//! checked bit for bit against the exhaustive scan.
//!
//! Run: `FLATS_BENCH_VECTORS=/path/to/rows.f32 FLATS_BENCH_DIM=768 \
//!       cargo bench --bench search_file`
//! Without `FLATS_BENCH_VECTORS` it does nothing.

use std::num::NonZeroUsize;
use std::time::Instant;

use flats::index::index::FlatIndex;
use flats::index::search::{SearchOptions, Strategy};

const QUERIES: usize = 50;

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    let Ok(path) = std::env::var("FLATS_BENCH_VECTORS") else {
        println!("search_file: set FLATS_BENCH_VECTORS and FLATS_BENCH_DIM to run");
        return;
    };
    let dim: usize = std::env::var("FLATS_BENCH_DIM")
        .expect("FLATS_BENCH_DIM")
        .parse()
        .expect("FLATS_BENCH_DIM is a number");
    let data: Vec<f32> = std::fs::read(&path)
        .expect("read vectors")
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let rows: Vec<&[f32]> = data.chunks_exact(dim).collect();
    let (rows, queries) = rows.split_at(rows.len() - QUERIES);

    let dir = tempfile::tempdir().expect("tempdir");
    let (mut w, reader) = FlatIndex::create(
        &dir.path().join("v.idx"),
        NonZeroUsize::new(dim).expect("dim"),
        rows.len(),
    )
    .expect("create");
    for (c, chunk) in rows.chunks(10_000).enumerate() {
        let batch: Vec<(u64, &[f32])> = chunk
            .iter()
            .enumerate()
            .map(|(i, v)| ((c * 10_000 + i) as u64, *v))
            .collect();
        w.write_many(&batch).expect("write");
    }
    w.sync().expect("sync");
    println!(
        "{path}: {} rows x {dim}, {QUERIES} held-out queries",
        rows.len()
    );
    println!(
        "{:>5} {:>7} {:>13} {:>12} {:>9} {:>10} {:>11} {:>11}",
        "k", "threads", "exhaustive ms", "two-pass ms", "speedup", "worst", "refined", "f32 rows"
    );
    for k in [10usize, 100] {
        for threads in [1usize, 8] {
            let run = |q: &[f32], strategy| {
                let opts = SearchOptions {
                    threads: Some(threads),
                    strategy,
                };
                let t = Instant::now();
                let (hits, stats) = reader.search_with(q, k, None, None, &opts).expect("search");
                (t.elapsed().as_secs_f64() * 1e3, hits, stats)
            };
            for q in queries.iter().take(3) {
                run(q, Strategy::Exhaustive);
                run(q, Strategy::Auto);
            }
            let (mut full, mut two, mut ratio) = (Vec::new(), Vec::new(), Vec::new());
            let (mut refined, mut rescored) = (Vec::new(), Vec::new());
            for q in queries {
                let (a, want, _) = run(q, Strategy::Exhaustive);
                let (b, got, stats) = run(q, Strategy::Auto);
                assert!(
                    got.len() == want.len()
                        && got
                            .iter()
                            .zip(&want)
                            .all(|(x, y)| x.id == y.id && x.score.to_bits() == y.score.to_bits()),
                    "answer differs from the exhaustive scan"
                );
                full.push(a);
                two.push(b);
                ratio.push(a / b);
                refined.push(stats.refined as f64);
                rescored.push(stats.rescored as f64);
            }
            let worst = ratio.iter().copied().fold(f64::INFINITY, f64::min);
            println!(
                "{k:>5} {threads:>7} {:>13.2} {:>12.2} {:>8.1}x {:>9.1}x {:>11.0} {:>11.0}",
                median(&mut full),
                median(&mut two),
                median(&mut ratio),
                worst,
                median(&mut refined),
                median(&mut rescored)
            );
        }
    }
}
