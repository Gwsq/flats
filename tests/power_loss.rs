//! Recovery after a real power cut, on a real kernel and file system.
//!
//! `power_loss/run.py` boots a VM whose disk QEMU records: every write, every
//! flush, in order (`blklogwrites`). Inside, `guest_write` runs a seeded
//! workload. Afterwards `guest_verify` rebuilds the disk as a power cut could
//! have left it at many points of that recording, mounts each one, opens the
//! database and holds it to the contract: every acknowledged write is there,
//! at most the one in flight besides, and the database still works.
//!
//! What a cut may leave, at log position `k`: everything written before the
//! last flush at or before `k`, plus ANY subset of the writes since. The disk's
//! volatile cache owes nothing about those, not even their order ([`Cut`]).
//!
//! Acknowledgments travel through the same disk: after each op the guest
//! writes its count to a raw sector outside the file system, so its position
//! in the recording says exactly what had been acknowledged when.
//!
//! The `guest_*` functions are roles the driver invokes, not tests; they are
//! `#[ignore]`d. What a plain `cargo test` runs here checks the replayer.
//! See `power_loss/README.md`.

mod sim;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sim::{
    CmpOp, Col, Lit, Model, Op, Pred, Rng, SchemaDef, Sim, Ty, env_u64, gen_workload, verify_db,
};

const SECTOR: usize = 512;
/// The acknowledgment sector sits this far from the end of the disk; the file
/// system must stop before it.
const ACK_FROM_END: u64 = 1 << 20;
const ACK_MAGIC: &[u8; 8] = b"FLATSACK";

// ---------------------------------------------------------------------------
// The recording (dm-log-writes format, as QEMU's `blklogwrites` writes it)
// ---------------------------------------------------------------------------

const LOG_MAGIC: u64 = 0x006a_7366_7773_6872;
const FLUSH: u64 = 1;
const FUA: u64 = 2;
const DISCARD: u64 = 4;

/// One recorded request. `data` is where its payload starts in the log.
#[derive(Debug, Clone)]
struct Entry {
    sector: u64,
    sectors: u64,
    flags: u64,
    data: u64,
}

impl Entry {
    fn is_write(&self) -> bool {
        self.sectors > 0 && self.flags & DISCARD == 0
    }
    fn bytes(&self) -> usize {
        self.sectors as usize * SECTOR
    }
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn read_index(log: &mut (impl Read + Seek)) -> io::Result<Vec<Entry>> {
    // Aligned: a raw disk on Windows may insist.
    let mut b = Aligned([0u8; SECTOR]);
    let b = &mut b.0;
    log.seek(SeekFrom::Start(0))?;
    log.read_exact(b)?;
    assert_eq!(le64(b, 0), LOG_MAGIC, "not a write log");
    assert_eq!(
        u32::from_le_bytes(b[24..28].try_into().unwrap()),
        SECTOR as u32
    );
    let n = le64(b, 16);
    let mut at = SECTOR as u64;
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        log.seek(SeekFrom::Start(at))?;
        log.read_exact(b)?;
        let e = Entry {
            sector: le64(b, 0),
            sectors: le64(b, 8),
            flags: le64(b, 16),
            data: at + SECTOR as u64,
        };
        at = e.data + if e.is_write() { e.bytes() as u64 } else { 0 };
        out.push(e);
    }
    Ok(out)
}

fn read_data(log: &mut (impl Read + Seek), e: &Entry) -> io::Result<Vec<u8>> {
    let mut d = vec![0u8; e.bytes()];
    log.seek(SeekFrom::Start(e.data))?;
    log.read_exact(&mut d)?;
    Ok(d)
}

// ---------------------------------------------------------------------------
// Power cuts
// ---------------------------------------------------------------------------

/// What survives of the writes since the last flush.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    /// All of them: the cache happened to drain (what killing a VM tests).
    All,
    /// None: the cache was lost whole.
    Flushed,
    /// Each write whole or not at all, by coin flip.
    Subset(u64),
    /// Each 4 KiB block by coin flip: writes torn as well as reordered.
    Torn(u64),
    /// Each 512-byte sector by coin flip, as an old drive may tear. Finer than
    /// ext4's own journal tolerates, so some of these don't mount.
    Shred(u64),
}

impl Cut {
    /// On NTFS mostly the first two: it can corrupt itself when unflushed
    /// writes tear or reorder, so there a failure needs the controls' rate
    /// beside it (see power_loss/README.md).
    fn pick(rng: &mut Rng) -> Cut {
        if cfg!(windows) {
            return match rng.below(10) {
                0..=3 => Cut::All,
                4..=7 => Cut::Flushed,
                8 => Cut::Subset(rng.next()),
                _ => Cut::Torn(rng.next()),
            };
        }
        match rng.below(10) {
            0 => Cut::All,
            1..=2 => Cut::Flushed,
            3..=5 => Cut::Subset(rng.next()),
            6..=8 => Cut::Torn(rng.next()),
            _ => Cut::Shred(rng.next()),
        }
    }
}

fn put(img: &mut [u8], sector: u64, data: &[u8]) {
    let at = sector as usize * SECTOR;
    img[at..at + data.len()].copy_from_slice(data);
}

/// Walks the recording forward, keeping the image a cut is certain to leave
/// and the writes it may or may not.
struct Replay<'a, L> {
    log: L,
    entries: &'a [Entry],
    next: usize,
    durable: Vec<u8>,
    pending: Vec<(u64, Vec<u8>)>,
    ack_sector: u64,
    acked: u64,
}

impl<'a, L: Read + Seek> Replay<'a, L> {
    fn new(log: L, entries: &'a [Entry], base: Vec<u8>) -> Self {
        let ack_sector = (base.len() as u64 - ACK_FROM_END) / SECTOR as u64;
        // A disk that already went through a cut carries its count.
        let at = ack_sector as usize * SECTOR;
        let acked = parse_ack(&base[at..at + SECTOR]).unwrap_or(0);
        Replay {
            log,
            entries,
            next: 0,
            durable: base,
            pending: Vec::new(),
            ack_sector,
            acked,
        }
    }

    /// Consume entries up to and including `k`.
    fn advance(&mut self, k: usize) -> io::Result<()> {
        while self.next <= k {
            let e = &self.entries[self.next];
            self.next += 1;
            if e.flags & FLUSH != 0 {
                for (s, d) in self.pending.drain(..) {
                    put(&mut self.durable, s, &d);
                }
            }
            if !e.is_write() {
                continue; // a discard promises nothing about the contents
            }
            let d = read_data(&mut self.log, e)?;
            if e.sector == self.ack_sector {
                self.acked = parse_ack(&d).expect("a damaged acknowledgment");
                // Seen by the client, so it outlives the cut whatever the
                // cache did.
                put(&mut self.durable, e.sector, &d);
            } else if e.flags & FUA != 0 {
                // Older cached writes to the same sectors must not land on
                // top of it.
                let end = e.sector + e.sectors;
                let mut kept = Vec::new();
                for (s, old) in self.pending.drain(..) {
                    for (i, sec) in old.chunks(SECTOR).enumerate() {
                        let at = s + i as u64;
                        if at < e.sector || at >= end {
                            kept.push((at, sec.to_vec()));
                        }
                    }
                }
                self.pending = kept;
                put(&mut self.durable, e.sector, &d);
            } else {
                self.pending.push((e.sector, d));
            }
        }
        Ok(())
    }

    /// Keep or lose each aligned block of `per` sectors of each pending write.
    fn tear(&self, img: &mut [u8], seed: u64, per: u64) {
        let mut rng = Rng::new(seed);
        for (s, d) in &self.pending {
            let (mut block, mut keep) = (u64::MAX, false);
            for (sector, bytes) in (*s..).zip(d.chunks(SECTOR)) {
                if sector / per != block {
                    block = sector / per;
                    keep = rng.chance(50);
                }
                if keep {
                    put(img, sector, bytes);
                }
            }
        }
    }

    /// The disk after a cut here.
    fn state(&self, cut: Cut) -> Vec<u8> {
        let mut img = self.durable.clone();
        match cut {
            Cut::All => self.pending.iter().for_each(|(s, d)| put(&mut img, *s, d)),
            Cut::Flushed => {}
            Cut::Subset(seed) => {
                let mut rng = Rng::new(seed);
                for (s, d) in &self.pending {
                    if rng.chance(50) {
                        put(&mut img, *s, d);
                    }
                }
            }
            Cut::Torn(seed) => self.tear(&mut img, seed, 8),
            Cut::Shred(seed) => self.tear(&mut img, seed, 1),
        }
        img
    }
}

/// Where to cut: half right before a flush, where the most is at stake, half
/// anywhere. Sorted, so one walk visits them all.
fn cut_points(entries: &[Entry], rng: &mut Rng, n: usize) -> Vec<usize> {
    let flushes: Vec<usize> = (1..entries.len())
        .filter(|&i| entries[i].flags & FLUSH != 0)
        .map(|i| i - 1)
        .collect();
    let mut ks: Vec<usize> = (0..n)
        .map(|i| {
            if i % 2 == 0 && !flushes.is_empty() {
                *rng.pick(&flushes)
            } else {
                rng.below(entries.len() as u64) as usize
            }
        })
        .collect();
    ks.sort_unstable();
    ks
}

// ---------------------------------------------------------------------------
// Acknowledgments
// ---------------------------------------------------------------------------

#[repr(align(4096))]
struct Aligned([u8; SECTOR]);

fn ack_bytes(count: u64) -> Aligned {
    let mut b = Aligned([0; SECTOR]);
    b.0[..8].copy_from_slice(ACK_MAGIC);
    b.0[8..16].copy_from_slice(&count.to_le_bytes());
    b.0[16..24].copy_from_slice(&(!count).to_le_bytes());
    b
}

fn parse_ack(b: &[u8]) -> Option<u64> {
    let n = le64(b, 8);
    (&b[..8] == ACK_MAGIC && le64(b, 16) == !n).then_some(n)
}

/// Writes counts straight to the raw disk, past every cache in the guest.
struct Acker {
    disk: File,
    at: u64,
}

impl Acker {
    fn open() -> Acker {
        let path = std::env::var("FLATS_PL_DISK").expect("FLATS_PL_DISK");
        let mut o = OpenOptions::new();
        o.read(true).write(true);
        #[cfg(target_os = "linux")]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, 0o40000); // O_DIRECT
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(7).custom_flags(0x2000_0000); // FILE_FLAG_NO_BUFFERING
        }
        Acker {
            disk: o.open(path).expect("open the raw disk"),
            at: env_u64("FLATS_PL_DISK_BYTES", 0) - ACK_FROM_END,
        }
    }

    fn ack(&mut self, count: u64) {
        self.disk.seek(SeekFrom::Start(self.at)).unwrap();
        self.disk
            .write_all(&ack_bytes(count).0)
            .expect("write the acknowledgment");
    }
}

// ---------------------------------------------------------------------------
// What runs on the disk
// ---------------------------------------------------------------------------

/// The database, or a file whose right answer is obvious: the controls prove
/// the harness neither invents failures (`Synced` must pass) nor misses them
/// (`Unsynced` must fail). `Renamed` replaces a file through a rename, the
/// other way the database commits. `Churned` does both while a second thread
/// creates, renames and deletes files without syncing: if THAT loses a synced
/// file, the loss is the file system's own.
#[derive(Clone, Copy, PartialEq)]
enum App {
    Flats,
    Synced,
    Unsynced,
    Renamed,
    Churned,
}

fn app() -> App {
    match std::env::var("FLATS_PL_APP").as_deref() {
        Ok("synced") => App::Synced,
        Ok("unsynced") => App::Unsynced,
        Ok("renamed") => App::Renamed,
        Ok("churned") => App::Churned,
        _ => App::Flats,
    }
}

const RECORD: usize = 100;

fn record(i: u64) -> [u8; RECORD] {
    let mut r = [i as u8 ^ 0x5A; RECORD];
    r[..8].copy_from_slice(&i.to_le_bytes());
    r
}

/// Replace `current` with `i`, by the engine's own recipe (`src/platform/fs.rs`).
fn replace_file(root: &Path, i: u64) {
    let tmp = root.join("next");
    let mut f = File::create(&tmp).unwrap();
    f.write_all(&record(i)).unwrap();
    f.sync_all().unwrap();
    drop(f);
    std::fs::rename(&tmp, root.join("current")).unwrap();
    let mut dir = OpenOptions::new();
    dir.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(dir.write(true), 0x0200_0000);
    dir.open(root).unwrap().sync_all().unwrap();
}

/// Unsynced file and directory traffic beside the control's own files.
fn churn(root: &Path, stop: &std::sync::atomic::AtomicBool) {
    let mut rng = Rng::new(7);
    let mut n = 0u64;
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        let dir = root.join(format!("churn-{}", n % 5));
        let _ = std::fs::create_dir(&dir);
        for i in 0..6 {
            let len = rng.below(60_000) as usize;
            let _ = std::fs::write(dir.join(format!("{i}.tmp")), vec![n as u8; len]);
            let _ = std::fs::rename(dir.join(format!("{i}.tmp")), dir.join(format!("{i}")));
        }
        n += 1;
        let _ = std::fs::remove_dir_all(root.join(format!("churn-{}", n % 5)));
    }
}

fn control_write(root: &Path, app: App, ops: u64, ack: &mut Acker) {
    if app == App::Churned {
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| churn(root, &stop));
            let mut log = File::create(root.join("records")).unwrap();
            for i in 1..=ops {
                log.write_all(&record(i - 1)).unwrap();
                log.sync_data().unwrap();
                replace_file(root, i);
                ack.ack(i);
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        return;
    }
    if app == App::Renamed {
        for i in 1..=ops {
            replace_file(root, i);
            ack.ack(i);
        }
        return;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("records"))
        .unwrap();
    f.sync_all().unwrap();
    #[cfg(unix)]
    File::open(root).unwrap().sync_all().unwrap();
    for i in 0..ops {
        f.write_all(&record(i)).unwrap();
        if app == App::Synced {
            f.sync_data().unwrap();
        }
        ack.ack(i + 1);
    }
}

fn control_check(root: &Path, app: App, acked: u64) -> Result<u64, String> {
    if app == App::Churned {
        control_check(root, App::Synced, acked)?;
        return control_check(root, App::Renamed, acked);
    }
    if app == App::Renamed {
        let n = match std::fs::read(root.join("current")) {
            Ok(b) if b.len() == RECORD && b[..] == record(le64(&b, 0)) => le64(&b, 0),
            Ok(b) => return Err(format!("LOST: a damaged file of {} bytes", b.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(format!("LOST: {e}")),
        };
        return if n < acked || n > acked + 1 {
            Err(format!("LOST: version {n}, {acked} acknowledged"))
        } else {
            Ok(n)
        };
    }
    let bytes = match std::fs::read(root.join("records")) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("LOST: {e}")),
    };
    let n = bytes
        .as_chunks::<RECORD>()
        .0
        .iter()
        .zip(0u64..)
        .take_while(|(r, i)| **r == record(*i))
        .count() as u64;
    if n < acked || n > acked + 1 {
        return Err(format!("LOST: {n} records, {acked} acknowledged"));
    }
    Ok(n)
}

/// The simulator's workloads are broad but small: most statements fit in one
/// page. This one is narrow and heavy: batches whose log records span many
/// pages, so a cut can tear them, over an index that spans many more.
fn bulk_workload(seed: u64, n: usize) -> Vec<Op> {
    const DIM: usize = 64;
    let mut rng = Rng::new(seed ^ 0xB01D);
    let col = |name: &str, ty, pk| Col {
        name: name.into(),
        ty,
        pk,
    };
    let coll = || "bulk".to_string();
    let mut ops = vec![Op::Create(SchemaDef {
        name: coll(),
        cols: vec![
            col("id", Ty::Int, true),
            col("vector", Ty::Vector(DIM), false),
            col("note", Ty::Text, false),
            col("n", Ty::Int, false),
        ],
        capacity: 50_000,
    })];
    let mut next = 0i64;
    while ops.len() < n {
        let span = |rng: &mut Rng, col: &str, width: i64, max: i64| {
            let lo = rng.range(0, max.max(1));
            let cmp = |op, lit| {
                Box::new(Pred::Cmp {
                    col: col.into(),
                    op,
                    lit: Lit::Int(lit),
                    flipped: false,
                })
            };
            Pred::And(cmp(CmpOp::Ge, lo), cmp(CmpOp::Lt, lo + width))
        };
        let roll = rng.below(100);
        ops.push(match roll {
            0..=59 => {
                let count = 10 + rng.below(120) as i64;
                // An upsert goes back over rows that are already there.
                let first = if roll < 45 {
                    next
                } else {
                    rng.range(0, next.max(1))
                };
                let rows = (first..first + count)
                    .map(|id| {
                        vec![
                            Lit::Int(id),
                            Lit::Vector((0..DIM).map(|_| rng.range(-99, 99) as f32).collect()),
                            Lit::Text("x".repeat(rng.below(300) as usize)),
                            Lit::Int(rng.range(0, 1000)),
                        ]
                    })
                    .collect();
                next = next.max(first + count);
                let cols = ["id", "vector", "note", "n"].map(String::from).to_vec();
                if roll < 45 {
                    Op::Insert {
                        coll: coll(),
                        cols,
                        rows,
                    }
                } else {
                    Op::Upsert {
                        coll: coll(),
                        cols,
                        rows,
                    }
                }
            }
            60..=74 => Op::Update {
                coll: coll(),
                sets: vec![("n".into(), Lit::Int(rng.range(0, 1000)))],
                pred: span(&mut rng, "n", 80, 1000),
            },
            75..=84 => Op::Delete {
                coll: coll(),
                pred: span(&mut rng, "id", 60, next),
            },
            85..=91 => Op::Checkpoint,
            92..=95 => Op::Compact(coll()),
            96..=97 => Op::Reopen,
            _ => Op::Crash,
        });
    }
    ops
}

fn workload(seed: u64) -> Vec<Op> {
    let n = env_u64("FLATS_PL_OPS", 400) as usize;
    if std::env::var("FLATS_PL_LOAD").as_deref() == Ok("bulk") {
        return bulk_workload(seed, n);
    }
    gen_workload(seed, n)
        .into_iter()
        .filter(|op| !matches!(op, Op::Backup))
        .collect()
}

fn model_after(ops: &[Op], n: usize) -> Model {
    let mut m = Model::default();
    for op in &ops[..n.min(ops.len())] {
        m.apply(op);
    }
    m
}

/// Open what the cut left and say how many ops survived.
fn recover(root: &Path, seed: u64, ops: &[Op], acked: usize) -> Result<usize, String> {
    let db = flats::Db::open(root.join("db"), &[], sim::opts_for(seed))
        .map_err(|e| format!("OPEN: {e}"))?;
    let exact = verify_db(&db, &model_after(ops, acked));
    let Err(a) = exact else { return Ok(acked) };
    match verify_db(&db, &model_after(ops, acked + 1)) {
        Ok(()) => Ok(acked + 1),
        Err(b) => Err(format!(
            "LOST: matches neither {acked} ops ({a}) nor one more ({b})"
        )),
    }
}

/// What the cut left on disk, for the failure report: every file's size, and
/// its first bytes (or `zeros`).
fn listing(dir: &Path, out: &mut String) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        out.push_str(" (unreadable)");
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if p.is_dir() {
            out.push_str(&format!(" {name}/{{"));
            listing(&p, out);
            out.push_str(" }");
            continue;
        }
        let mut head = [0u8; 4096];
        let n = match File::open(&p).and_then(|mut f| f.read(&mut head)) {
            Ok(n) => n,
            Err(e) => {
                let code = e.raw_os_error().unwrap_or(0);
                out.push_str(&format!(" {name}=UNREADABLE({code})"));
                continue;
            }
        };
        let what = if n > 0 && head[..n].iter().all(|b| *b == 0) {
            "zeros".into()
        } else {
            String::from_utf8_lossy(&head[..n.min(4)])
                .escape_debug()
                .to_string()
        };
        let len = p.metadata().map_or(0, |m| m.len());
        out.push_str(&format!(" {name}={len}:{what}"));
    }
}

/// The whole contract, on one mounted crash state.
fn check(root: &Path, app: App, seed: u64, ops: &[Op], acked: u64) -> Result<u64, String> {
    if app != App::Flats {
        return control_check(root, app, acked);
    }
    let n = recover(root, seed, ops, acked as usize)?;
    // Recovery must be repeatable, and what it leaves must still work.
    let again = recover(root, seed, ops, n)?;
    if again != n {
        return Err(format!("UNSTABLE: {n} ops survived, then {again}"));
    }
    let mut sim = Sim::at(root, seed);
    sim.model = model_after(ops, n);
    let rest = &ops[n.min(ops.len())..];
    let rest = &rest[..rest.len().min(env_u64("FLATS_PL_CONTINUE", 40) as usize)];
    sim.run(rest, 20)
        .map_err(|(i, e)| format!("CONTINUE: op {} after the cut: {e}", n + i))?;
    Ok(n as u64)
}

// ---------------------------------------------------------------------------
// Mounting a crash state
// ---------------------------------------------------------------------------

/// Put `img` where the guest can mount it, run `f` on the mount, unmount.
/// `Err` is the file system refusing the image, not a verdict on the database.
#[cfg(target_os = "linux")]
fn with_mounted<T>(img: &[u8], f: impl FnOnce(&Path) -> T) -> Result<T, String> {
    let image = "/tmp/state.img"; // tmpfs
    std::fs::write(image, img).map_err(|e| e.to_string())?;
    let mut opts = String::from("loop");
    if let Ok(o) = std::env::var("FLATS_PL_MOUNT").map(|o| o.replace('+', ","))
        && !o.is_empty()
    {
        opts = format!("loop,{o}");
    }
    let fs = std::env::var("FLATS_PL_FS").expect("FLATS_PL_FS");
    run("mount", &["-t", &fs, "-o", &opts, image, "/mnt"])?;
    let r = f(Path::new("/mnt"));
    run("umount", &["/mnt"])?;
    Ok(r)
}

/// Windows: overwrite a scratch disk's one volume in place. Dismounting it
/// first makes the next access mount it afresh, NTFS log replay included.
#[cfg(windows)]
fn with_mounted<T>(img: &[u8], f: impl FnOnce(&Path) -> T) -> Result<T, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut std::ffi::c_void,
            code: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    const LOCK: u32 = 0x0009_0018;
    const DISMOUNT: u32 = 0x0009_0020;
    // NTFS keeps its backup boot sector past what it calls the volume's end.
    const ALLOW_WHOLE_PARTITION: u32 = 0x0009_0083;
    let control = |h: &File, code: u32| -> io::Result<()> {
        let mut returned = 0u32;
        // SAFETY: `h` is an open handle for the whole call; these codes take
        // no input and give no output, so null buffers of length 0 are what
        // they expect; `returned` outlives the call; no overlapped I/O.
        let ok = unsafe {
            DeviceIoControl(
                h.as_raw_handle().cast(),
                code,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let first = env_u64("FLATS_PL_PART_AT", 0) as usize;
    let len = env_u64("FLATS_PL_PART_BYTES", 0) as usize;
    let step = |what: &str, e: io::Error| io::Error::other(format!("{what}: {e}"));
    let replace = || -> io::Result<()> {
        let mut vol = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(3)
            .open(r"\\.\S:")
            .map_err(|e| step("open", e))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(e) = control(&vol, LOCK) {
            if Instant::now() > deadline {
                return Err(step("lock", e));
            }
            // Something else in Windows has the volume open: pull it away.
            let _ = control(&vol, DISMOUNT);
            std::thread::sleep(Duration::from_millis(20));
        }
        control(&vol, DISMOUNT).map_err(|e| step("dismount", e))?;
        // Refused on a volume the last cut left unrecognizable, and not
        // needed there: only a mounted NTFS hides the last sector.
        let _ = control(&vol, ALLOW_WHOLE_PARTITION);
        vol.write_all(&img[first..first + len])
            .map_err(|e| step("write", e))
        // Closing the handle releases the lock.
    };
    replace().map_err(|e| format!("replacing the volume: {e}"))?;
    let root = Path::new(r"S:\");
    std::fs::read_dir(root).map_err(|e| format!("mount: {e}"))?;
    Ok(f(root))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn with_mounted<T>(_: &[u8], _: impl FnOnce(&Path) -> T) -> Result<T, String> {
    Err("no way to mount a crash state here".into())
}

#[cfg(target_os = "linux")]
fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{cmd} {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

// ---------------------------------------------------------------------------
// The roles
// ---------------------------------------------------------------------------

/// Run the workload on the recorded disk, resuming where the disk stands.
#[test]
#[ignore = "a role power_loss/run.py runs inside a VM"]
fn guest_write() {
    let root = PathBuf::from(std::env::var("FLATS_PL_ROOT").expect("FLATS_PL_ROOT"));
    let seed = env_u64("FLATS_PL_SEED", 0);
    let acked = env_u64("FLATS_PL_ACKED", 0) as usize;
    let mut ack = Acker::open();
    let app = app();
    if app != App::Flats {
        control_write(&root, app, env_u64("FLATS_PL_OPS", 400), &mut ack);
    } else {
        let ops = workload(seed);
        let done = if root.join("db").exists() {
            recover(&root, seed, &ops, acked).expect("recovery before resuming")
        } else {
            0
        };
        let mut sim = Sim::at(&root, seed);
        sim.model = model_after(&ops, done);
        ack.ack(done as u64);
        for (i, op) in ops.iter().enumerate().skip(done) {
            if let Err(e) = sim.step(op) {
                panic!("op {i}, before any cut: {e}");
            }
            ack.ack(i as u64 + 1);
        }
        drop(sim);
        // Marks where the workload, close included, ends: see `guest_verify`.
        ack.ack(ops.len() as u64);
    }
    println!("\nPL WROTE");
}

fn load(var: &str) -> File {
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} not set"));
    File::open(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn load_base() -> Vec<u8> {
    let mut base = vec![0u8; env_u64("FLATS_PL_DISK_BYTES", 0) as usize];
    load("FLATS_PL_BASE").read_exact(&mut base).unwrap();
    base
}

/// Cut the power at as many points as the time allows. One `PL FAIL` line per
/// broken state, so a run collects every failure instead of stopping at one.
#[test]
#[ignore = "a role power_loss/run.py runs inside a VM"]
fn guest_verify() {
    let seed = env_u64("FLATS_PL_SEED", 0);
    let budget = Duration::from_secs(env_u64("FLATS_PL_SECS", 45));
    let app = app();
    let ops = workload(seed);
    let entries = read_index(&mut load("FLATS_PL_LOG")).unwrap();
    let base = load_base();
    // Past the last acknowledgment is the OS shutting down, whose own crash
    // safety isn't the subject (NTFS's log can tear there).
    let ack_sector = (base.len() as u64 - ACK_FROM_END) / SECTOR as u64;
    let end = entries.iter().rposition(|e| e.sector == ack_sector);
    let entries = &entries[..=end.expect("nothing was acknowledged")];
    let mut rng = Rng::new(env_u64("FLATS_PL_CUT_SEED", seed) ^ 0xDEAD);
    // Exact cuts, to replay failures: `<k>:<mode>:<seed>`, `+` between them.
    let only = std::env::var("FLATS_PL_CUT").ok().map(|s| {
        let mut cuts: Vec<(usize, Cut)> = s.split('+').map(parse_cut).collect();
        cuts.sort_by_key(|c| c.0);
        cuts
    });
    std::panic::set_hook(Box::new(|_| {}));
    println!(); // libtest leaves the cursor after the test name

    let start = Instant::now();
    let (mut states, mut failed, mut refused, mut inflight) = (0u64, 0u64, 0u64, 0u64);
    let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
    let mut modes: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    'passes: loop {
        let cuts: Vec<(usize, Cut)> = match &only {
            Some(cuts) => cuts.clone(),
            None => cut_points(entries, &mut rng, 60)
                .into_iter()
                .map(|k| (k, Cut::pick(&mut rng)))
                .collect(),
        };
        let mut replay = Replay::new(load("FLATS_PL_LOG"), entries, base.clone());
        for (k, cut) in cuts {
            if start.elapsed() > budget {
                break 'passes;
            }
            replay.advance(k).unwrap();
            let acked = replay.acked;
            let mut left = String::new();
            let verdict = with_mounted(&replay.state(cut), |root| {
                listing(root, &mut left);
                let r = catch_unwind(AssertUnwindSafe(|| check(root, app, seed, &ops, acked)))
                    .unwrap_or_else(|p| {
                        let m = p
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
                        Err(format!("PANIC: {}", m.unwrap_or_default()))
                    });
                if r.is_err() {
                    left.push_str(" ==> after opening:");
                    listing(root, &mut left);
                }
                // Every handle is dropped by now. Windows refuses this rename
                // if anything under the directory is still open.
                if cfg!(windows)
                    && app == App::Flats
                    && let Err(e) = std::fs::rename(root.join("db"), root.join("db.moved"))
                {
                    println!("PL HELD cut={} {e}", show_cut(k, cut));
                }
                r
            });
            states += 1;
            let mode = show_cut(k, cut).split(':').nth(1).unwrap().to_string();
            let tally = modes.entry(mode).or_default();
            tally[match &verdict {
                Ok(Ok(_)) => 0,
                Ok(Err(_)) => 1,
                Err(_) => 2,
            }] += 1;
            let at = format!("cut={} acked={acked}", show_cut(k, cut));
            match verdict {
                Ok(Ok(n)) => inflight += u64::from(n > acked),
                Ok(Err(e)) => {
                    failed += 1;
                    let kind = e.split(':').next().unwrap_or("?").to_string();
                    *kinds.entry(kind).or_default() += 1;
                    let e: String = e.replace(['\n', '\r'], " ").chars().take(400).collect();
                    println!("PL FAIL {at} {e}");
                    println!("PL LEFT {at}{left}");
                }
                Err(e) => {
                    refused += 1;
                    println!("PL MOUNT {at} {}", e.replace(['\n', '\r'], " "));
                }
            }
        }
        if only.is_some() {
            break;
        }
    }
    println!("PL MODES checked/failed/unmountable {modes:?}");
    println!(
        "PL SUMMARY entries={} states={states} failed={failed} unmountable={refused} \
         inflight_kept={inflight} kinds={kinds:?}",
        entries.len()
    );
}

/// Write one crash state to a file: the disk a second generation starts from.
#[test]
#[ignore = "a role power_loss/run.py runs on the host"]
fn make_state() {
    let entries = read_index(&mut load("FLATS_PL_LOG")).unwrap();
    let seed = env_u64("FLATS_PL_CUT_SEED", 0);
    let mut rng = Rng::new(seed ^ 0xBEEF);
    let k = *rng.pick(&cut_points(&entries, &mut Rng::new(seed), 9));
    let cut = Cut::pick(&mut rng);
    let mut replay = Replay::new(load("FLATS_PL_LOG"), &entries, load_base());
    replay.advance(k).unwrap();
    let out = std::env::var("FLATS_PL_OUT").expect("FLATS_PL_OUT");
    std::fs::write(out, replay.state(cut)).unwrap();
    println!("PL STATE cut={} acked={}", show_cut(k, cut), replay.acked);
}

fn show_cut(k: usize, cut: Cut) -> String {
    match cut {
        Cut::All => format!("{k}:all:0"),
        Cut::Flushed => format!("{k}:flushed:0"),
        Cut::Subset(s) => format!("{k}:subset:{s}"),
        Cut::Torn(s) => format!("{k}:torn:{s}"),
        Cut::Shred(s) => format!("{k}:shred:{s}"),
    }
}

fn parse_cut(s: &str) -> (usize, Cut) {
    let p: Vec<&str> = s.split(':').collect();
    let seed = p[2].parse().unwrap();
    let cut = match p[1] {
        "all" => Cut::All,
        "flushed" => Cut::Flushed,
        "subset" => Cut::Subset(seed),
        "torn" => Cut::Torn(seed),
        "shred" => Cut::Shred(seed),
        other => panic!("unknown cut {other}"),
    };
    (p[0].parse().unwrap(), cut)
}

// ---------------------------------------------------------------------------
// The replayer itself
// ---------------------------------------------------------------------------

const TEST_DISK: usize = (ACK_FROM_END as usize) + 16 * SECTOR;

/// A recording of `(sector, fill byte, flags)`; fill 0 with no write = flush.
fn recording(reqs: &[(u64, Vec<u8>, u64)]) -> io::Cursor<Vec<u8>> {
    let mut b = vec![0u8; SECTOR];
    b[..8].copy_from_slice(&LOG_MAGIC.to_le_bytes());
    b[8..16].copy_from_slice(&1u64.to_le_bytes());
    b[16..24].copy_from_slice(&(reqs.len() as u64).to_le_bytes());
    b[24..28].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    for (sector, data, flags) in reqs {
        let mut h = vec![0u8; SECTOR];
        h[..8].copy_from_slice(&sector.to_le_bytes());
        h[8..16].copy_from_slice(&((data.len() / SECTOR) as u64).to_le_bytes());
        h[16..24].copy_from_slice(&flags.to_le_bytes());
        b.extend(h);
        b.extend(data);
    }
    io::Cursor::new(b)
}

fn sectors(fill: u8, n: usize) -> Vec<u8> {
    vec![fill; n * SECTOR]
}

fn at(img: &[u8], sector: usize) -> u8 {
    img[sector * SECTOR]
}

#[test]
fn a_flush_makes_earlier_writes_certain_and_later_ones_not() {
    let mut log = recording(&[
        (1, sectors(1, 1), 0),
        (0, vec![], FLUSH),
        (2, sectors(2, 1), 0),
    ]);
    let entries = read_index(&mut log).unwrap();
    let mut r = Replay::new(log, &entries, vec![0; TEST_DISK]);
    r.advance(0).unwrap();
    assert_eq!(at(&r.state(Cut::Flushed), 1), 0);
    assert_eq!(at(&r.state(Cut::All), 1), 1);
    r.advance(2).unwrap();
    let lost = r.state(Cut::Flushed);
    assert_eq!((at(&lost, 1), at(&lost, 2)), (1, 0));
    // Every subset turns up, and none takes back what was flushed.
    let kept: Vec<u8> = (0..64).map(|s| at(&r.state(Cut::Subset(s)), 2)).collect();
    assert!(kept.contains(&0) && kept.contains(&2));
    assert!((0..64).all(|s| at(&r.state(Cut::Shred(s)), 1) == 1));
}

#[test]
fn a_forced_write_is_certain_and_older_ones_cannot_cover_it() {
    let mut log = recording(&[
        (1, sectors(1, 3), 0),
        (2, sectors(9, 1), FUA),
        (3, sectors(4, 1), 0),
    ]);
    let entries = read_index(&mut log).unwrap();
    let mut r = Replay::new(log, &entries, vec![0; TEST_DISK]);
    r.advance(2).unwrap();
    for cut in [
        Cut::All,
        Cut::Flushed,
        Cut::Subset(1),
        Cut::Torn(2),
        Cut::Shred(3),
    ] {
        assert_eq!(at(&r.state(cut), 2), 9, "{cut:?}");
    }
    let all = r.state(Cut::All);
    assert_eq!((at(&all, 1), at(&all, 3)), (1, 4));
}

#[test]
fn acknowledgments_are_read_off_the_recording() {
    let ack_sector = (TEST_DISK as u64 - ACK_FROM_END) / SECTOR as u64;
    let mut log = recording(&[
        (ack_sector, ack_bytes(7).0.to_vec(), 0),
        (1, sectors(1, 1), 0),
        (ack_sector, ack_bytes(8).0.to_vec(), 0),
    ]);
    let entries = read_index(&mut log).unwrap();
    let mut r = Replay::new(log, &entries, vec![0; TEST_DISK]);
    r.advance(1).unwrap();
    assert_eq!(r.acked, 7);
    r.advance(2).unwrap();
    assert_eq!(r.acked, 8);
    // A second generation starts from the count its disk carries.
    let next = Replay::new(io::empty(), &[], r.state(Cut::Flushed));
    assert_eq!(next.acked, 8);
}

#[test]
fn the_bulk_workload_agrees_with_the_model() {
    for seed in [2, 3] {
        let mut sim = Sim::new(seed);
        if let Err((i, e)) = sim.run(&bulk_workload(seed, 60), 20) {
            panic!("seed {seed}, op {i}: {e}");
        }
    }
}

#[test]
fn cuts_replay_from_their_names() {
    for cut in [
        Cut::All,
        Cut::Flushed,
        Cut::Subset(5),
        Cut::Torn(6),
        Cut::Shred(7),
    ] {
        assert_eq!(parse_cut(&show_cut(3, cut)), (3, cut));
    }
}
