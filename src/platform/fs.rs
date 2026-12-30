//! The file operations whose behaviour differs between operating systems.
//!
//! Everything the engine does to files goes through `std::fs`, which is
//! portable, except for what is in this module. Keep it that way: a new
//! difference belongs here, behind a function whose contract is the same
//! everywhere, never in a `cfg` inside the engine.
//!
//! On Linux every function here is exactly the `std` call the engine made
//! before this module existed.
//!
//! The library mounts this file as `crate::osfs`; the rest of `platform/`
//! belongs to the shell binary.
//!
//! | | Linux | macOS | Windows |
//! |---|---|---|---|
//! | sync a directory | `fsync` | `F_FULLFSYNC` (by `std`) | needs a write handle opened with `FILE_FLAG_BACKUP_SEMANTICS` |
//! | sync a mapping | `msync` | `msync`, then `F_FULLFSYNC`: `msync` stops at the drive's cache | `FlushViewOfFile` + `FlushFileBuffers` (by `memmap2`) |
//! | shorten a log open for append | `ftruncate` | `ftruncate` | not allowed on an append handle |
//! | grow a tiny file | in place | in place | may move it, header and all |
//! | rename a directory with mapped files in it | yes | yes | no |
//! | files are sparse | yes | yes | only when asked |

use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Make the entries of `dir` durable: files created in it, renamed into it or
/// removed from it survive a power cut once this returns.
#[cfg(not(windows))]
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Make the entries of `dir` durable: files created in it, renamed into it or
/// removed from it survive a power cut once this returns.
#[cfg(windows)]
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    // Without this flag Windows refuses to open a directory at all, and
    // without write access it refuses to flush one.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    // `File::open("")` fails on every system; a relative database path has an
    // empty parent only where the caller already filtered it out.
    let handle = fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    match handle.sync_all() {
        // A file system with no notion of flushing a directory (exFAT, some
        // network shares). There is nothing further to ask of it.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Make the contents of the file at `path` durable.
pub fn sync_file(path: &Path) -> io::Result<()> {
    // Windows flushes only through a handle that could have written.
    #[cfg(windows)]
    let file = fs::OpenOptions::new().write(true).open(path)?;
    #[cfg(not(windows))]
    let file = File::open(path)?;
    file.sync_all()
}

/// Cut the log at `path` back to `len` bytes. `file` is the append handle on
/// it, which keeps appending at the new end.
pub fn truncate_log(file: &File, path: &Path, len: u64) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        let _ = path;
        file.set_len(len)
    }
    // An append handle carries no right to move the end of the file, so this
    // takes a second, ordinary one. Appends always go to the current end.
    #[cfg(windows)]
    {
        let _ = file;
        fs::OpenOptions::new().write(true).open(path)?.set_len(len)
    }
}

/// Write `head`, the first bytes of the new, empty `file`, such that growing
/// the file later cannot put them at risk.
#[cfg(not(windows))]
pub fn start_file(file: &mut File, head: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    file.write_all(head)
}

/// Write `head`, the first bytes of the new, empty `file`, such that growing
/// the file later cannot put them at risk.
///
/// NTFS keeps a file of up to a few hundred bytes inside its own metadata and
/// moves it to the disk proper once it outgrows that. A power cut during the
/// move can keep the new length and lose the bytes. A file that has moved out
/// stays out, so do it now, while there is nothing to lose: grow it to a page,
/// then cut it back.
#[cfg(windows)]
pub fn start_file(file: &mut File, head: &[u8]) -> io::Result<()> {
    use std::io::{Seek as _, SeekFrom, Write as _};
    let mut page = [0u8; 4096];
    page[..head.len()].copy_from_slice(head);
    file.write_all(&page)?;
    file.sync_all()?;
    file.set_len(head.len() as u64)?;
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

/// Rename `from` to `to`, replacing a file already there.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    with_retries(|| fs::rename(from, to))
}

/// Delete the directory `path` and everything in it.
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    with_retries(|| fs::remove_dir_all(path))
}

#[cfg(not(windows))]
fn with_retries(op: impl Fn() -> io::Result<()>) -> io::Result<()> {
    op()
}

/// Virus scanners, the search indexer and backup tools open files the moment
/// they change, and Windows refuses to rename or delete a file someone else
/// has open without permission to. They let go within milliseconds, so wait a
/// little (127 ms in all) before believing the refusal. SQLite does the same.
#[cfg(windows)]
fn with_retries(op: impl Fn() -> io::Result<()>) -> io::Result<()> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const ERROR_DIR_NOT_EMPTY: i32 = 145;
    for attempt in 0..7 {
        match op() {
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(
                        ERROR_ACCESS_DENIED
                            | ERROR_SHARING_VIOLATION
                            | ERROR_LOCK_VIOLATION
                            | ERROR_DIR_NOT_EMPTY
                    )
                ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
            }
            done => return done,
        }
    }
    op()
}

/// Ask that the parts of `file` never written take no disk space. Index files
/// are created at their full capacity, which can be gigabytes. Best effort:
/// where it is refused the file is merely bigger.
#[cfg(not(windows))]
pub fn mark_sparse(_file: &File) {}

/// Ask that the parts of `file` never written take no disk space. Index files
/// are created at their full capacity, which can be gigabytes. Best effort:
/// where it is refused the file is merely bigger.
#[cfg(windows)]
pub fn mark_sparse(file: &File) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            in_buffer: *const c_void,
            in_size: u32,
            out_buffer: *mut c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

    let mut returned = 0u32;
    // SAFETY: the handle is open for the whole call because `file` is borrowed.
    // FSCTL_SET_SPARSE takes no input (which means "set") and no output, so
    // null buffers of size 0 are what it documents. `returned` is a live u32,
    // required because `overlapped` is null, and that is right for a handle
    // `std` opened without FILE_FLAG_OVERLAPPED.
    let _ = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
}

/// What it takes, beyond flushing the mapping, to make a mapped file durable.
///
/// On macOS `msync` hands the pages to the drive but doesn't make the drive
/// write out its cache, so a power cut can still lose them, or keep a header
/// and lose the data it vouches for. `sync_all` there is `F_FULLFSYNC`, which
/// does. Elsewhere flushing the mapping is enough, and this holds nothing.
pub struct MapSync {
    #[cfg(target_os = "macos")]
    file: File,
}

impl MapSync {
    /// For a mapping of `file`.
    pub fn new(file: &File) -> io::Result<MapSync> {
        #[cfg(not(target_os = "macos"))]
        let _ = file;
        Ok(MapSync {
            #[cfg(target_os = "macos")]
            file: file.try_clone()?,
        })
    }

    /// Call after flushing the mapping; what was flushed is then durable.
    pub fn finish(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        self.file.sync_all()?;
        Ok(())
    }
}

/// Whether a directory can be renamed while files in it are open or mapped.
/// It decides how a compaction commits: see `engine::compact`.
pub fn can_rename_open_dirs() -> bool {
    #[cfg(feature = "internals")]
    if pointer_flip_forced() {
        return false;
    }
    cfg!(not(windows))
}

#[cfg(feature = "internals")]
static FORCE_POINTER_FLIP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test hook: make this process compact the way Windows has to, so that path
/// runs under the crash and fault tests on every system. `FLATS_POINTER_FLIP`
/// in the environment does the same for a whole test run, child processes
/// included. Neither exists in a normal build.
#[cfg(feature = "internals")]
pub fn force_pointer_flip(on: bool) {
    FORCE_POINTER_FLIP.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "internals")]
fn pointer_flip_forced() -> bool {
    static FROM_ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    FORCE_POINTER_FLIP.load(std::sync::atomic::Ordering::Relaxed)
        || *FROM_ENV.get_or_init(|| std::env::var_os("FLATS_POINTER_FLIP").is_some())
}
