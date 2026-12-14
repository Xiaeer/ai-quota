//! A private read-only SQLite VFS for one synchronous scan. SQLite sees only
//! synthetic filenames and can never create, lock, checkpoint or delete source
//! files. Its own WAL reader builds a private index in RAM and validates frames.
//! This view does not block the writer. The caller must check the source stamp
//! again before accepting ANY result. Hot rollback journals need recovery and
//! are handled separately, never ignored by this VFS.
use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use anyhow::{ensure, Result};
use rusqlite::{config::DbConfig, ffi, Connection, OpenFlags};

const VFS_NAME: &CStr = c"ai-quota-logs-v1";
const DB: &str = "quota.db";
const WAL: &[u8] = b"quota.db-wal";

struct Input {
    file: BufReader<File>,
    length: i64,
    position: i64,
}

impl Input {
    fn new(file: File) -> Result<Self> {
        Ok(Self {
            length: file.metadata()?.len().try_into()?,
            // A page-sized read bypasses BufReader. Larger read-ahead can
            // fetch the same pages repeatedly on index probes and reverse
            // scans, especially when WAL frames are not contiguous.
            file: BufReader::with_capacity(4096, file),
            position: 0,
        })
    }

    fn read(&mut self, offset: i64, output: &mut [u8]) -> c_int {
        let available = (self.length - offset).max(0).min(output.len() as i64) as usize;
        if available > 0 {
            if self.file.seek_relative(offset - self.position).is_err()
                || self.file.read_exact(&mut output[..available]).is_err()
            {
                return ffi::SQLITE_IOERR_READ;
            }
            self.position = offset + available as i64;
        }
        if available != output.len() {
            output[available..].fill(0);
            return ffi::SQLITE_IOERR_SHORT_READ;
        }
        ffi::SQLITE_OK
    }
}

struct Sources {
    db: Input,
    wal: Option<Input>,
}

thread_local! {
    // No process-global file table or raw Rust lifetimes in SQLite callbacks.
    static CURRENT: RefCell<Option<Sources>> = const { RefCell::new(None) };
}

struct ScanGuard;

impl Drop for ScanGuard {
    fn drop(&mut self) {
        CURRENT.with(|slot| slot.replace(None));
    }
}

pub(super) fn query<T>(
    path: &Path,
    wal: Option<File>,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    register()?;
    let files = Sources {
        db: Input::new(File::open(path)?)?,
        wal: wal.map(Input::new).transpose()?,
    };
    ensure!(
        CURRENT.with(|slot| slot.borrow().is_none()),
        "重复打开日志视图"
    );
    CURRENT.with(|slot| slot.replace(Some(files)));
    let _guard = ScanGuard;
    let conn = Connection::open_with_flags_and_vfs(
        DB,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE,
        VFS_NAME.to_str()?,
    )?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    // EXCLUSIVE applies to the private view only. Set it before reading the
    // schema so the SQLite WAL index never uses the source -shm mapping.
    conn.execute_batch(
        "PRAGMA locking_mode=EXCLUSIVE;
         PRAGMA query_only=ON;
         PRAGMA temp_store=MEMORY;
         PRAGMA trusted_schema=OFF;
         BEGIN;",
    )?;
    read(&conn)
}

// SAFETY contract for the C callbacks below: SQLite supplies the output
// buffers and a zero-initialized, szOsFile-byte file slot. We store only an
// integer tag after the required sqlite3_file prefix. No reference escapes
// a callback. Fail closed if SQLite is called outside the owning thread.
#[repr(C)]
struct Handle {
    base: ffi::sqlite3_file,
    wal: c_int,
}

fn sources(visit: impl FnOnce(&mut Sources) -> c_int) -> c_int {
    CURRENT
        .try_with(|slot| {
            let Ok(mut active) = slot.try_borrow_mut() else {
                return ffi::SQLITE_BUSY;
            };
            active.as_mut().map_or(ffi::SQLITE_CANTOPEN, visit)
        })
        .unwrap_or(ffi::SQLITE_CANTOPEN)
}

unsafe extern "C" fn open(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    if name.is_null() {
        return ffi::SQLITE_CANTOPEN;
    }
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    sources(|_| {
        // A cleanly closed WAL database may request an empty WAL on first read.
        let wal = name == WAL && flags & ffi::SQLITE_OPEN_WAL != 0;
        let db = name == DB.as_bytes() && flags & ffi::SQLITE_OPEN_MAIN_DB != 0;
        if !wal && !db {
            return ffi::SQLITE_CANTOPEN;
        }
        unsafe {
            file.cast::<Handle>().write(Handle {
                base: ffi::sqlite3_file { pMethods: &METHODS },
                wal: wal.into(),
            });
            if !out.is_null() {
                *out = ffi::SQLITE_OPEN_READONLY;
            }
        }
        ffi::SQLITE_OK
    })
}

unsafe extern "C" fn access(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    mode: c_int,
    result: *mut c_int,
) -> c_int {
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    sources(|files| {
        let exists = name == DB.as_bytes() || (name == WAL && files.wal.is_some());
        unsafe { *result = (exists && mode != ffi::SQLITE_ACCESS_READWRITE).into() };
        ffi::SQLITE_OK
    })
}

unsafe extern "C" fn full_path(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    capacity: c_int,
    output: *mut c_char,
) -> c_int {
    let path = unsafe { CStr::from_ptr(name) };
    if path.to_bytes() != DB.as_bytes() || capacity <= DB.len() as c_int {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe { ptr::copy_nonoverlapping(name, output, DB.len() + 1) };
    ffi::SQLITE_OK
}

unsafe fn input(
    file: *mut ffi::sqlite3_file,
    empty: c_int,
    visit: impl FnOnce(&mut Input) -> c_int,
) -> c_int {
    let wal = unsafe { (*file.cast::<Handle>()).wal != 0 };
    sources(|files| {
        if wal {
            files.wal.as_mut().map_or(empty, visit)
        } else {
            visit(&mut files.db)
        }
    })
}

unsafe extern "C" fn read(
    file: *mut ffi::sqlite3_file,
    buffer: *mut c_void,
    amount: c_int,
    offset: i64,
) -> c_int {
    if offset < 0 || amount <= 0 || buffer.is_null() {
        return ffi::SQLITE_IOERR_READ;
    }
    unsafe {
        let bytes = buffer.cast::<u8>();
        bytes.write_bytes(0, amount as usize);
        let output = std::slice::from_raw_parts_mut(bytes, amount as usize);
        input(file, ffi::SQLITE_IOERR_SHORT_READ, |source| {
            source.read(offset, output)
        })
    }
}

unsafe extern "C" fn size(file: *mut ffi::sqlite3_file, length: *mut i64) -> c_int {
    unsafe {
        *length = 0;
        input(file, ffi::SQLITE_OK, |source| {
            *length = source.length;
            ffi::SQLITE_OK
        })
    }
}

unsafe extern "C" fn close(_: *mut ffi::sqlite3_file) -> c_int {
    ffi::SQLITE_OK
}
unsafe extern "C" fn write(_: *mut ffi::sqlite3_file, _: *const c_void, _: c_int, _: i64) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn truncate(_: *mut ffi::sqlite3_file, _: i64) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn delete(_: *mut ffi::sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn noop(_: *mut ffi::sqlite3_file, _: c_int) -> c_int {
    ffi::SQLITE_OK
}
unsafe extern "C" fn reserved(_: *mut ffi::sqlite3_file, result: *mut c_int) -> c_int {
    unsafe { *result = 0 };
    ffi::SQLITE_OK
}
unsafe extern "C" fn control(_: *mut ffi::sqlite3_file, _: c_int, _: *mut c_void) -> c_int {
    ffi::SQLITE_NOTFOUND
}
unsafe extern "C" fn characteristics(_: *mut ffi::sqlite3_file) -> c_int {
    0
}

static METHODS: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(close),
    xRead: Some(read),
    xWrite: Some(write),
    xTruncate: Some(truncate),
    xSync: Some(noop),
    xFileSize: Some(size),
    xLock: Some(noop),
    xUnlock: Some(noop),
    xCheckReservedLock: Some(reserved),
    xFileControl: Some(control),
    xSectorSize: None,
    xDeviceCharacteristics: Some(characteristics),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

fn register() -> Result<()> {
    static STATUS: OnceLock<c_int> = OnceLock::new();
    let rc = STATUS.get_or_init(|| {
        // SAFETY: SQLite owns the list links and may retain this non-default
        // VFS for the life of the process. Only reuse the platform clock,
        // sleep and randomness callbacks, never any filesystem operations.
        unsafe {
            let native = ffi::sqlite3_vfs_find(ptr::null());
            if native.is_null() {
                return ffi::SQLITE_ERROR;
            }
            let mut vfs: ffi::sqlite3_vfs = std::mem::zeroed();
            vfs.iVersion = 1;
            vfs.szOsFile = std::mem::size_of::<Handle>() as c_int;
            vfs.mxPathname = 128;
            vfs.zName = VFS_NAME.as_ptr();
            vfs.xOpen = Some(open);
            vfs.xDelete = Some(delete);
            vfs.xAccess = Some(access);
            vfs.xFullPathname = Some(full_path);
            vfs.xRandomness = (*native).xRandomness;
            vfs.xSleep = (*native).xSleep;
            vfs.xCurrentTime = (*native).xCurrentTime;
            ffi::sqlite3_vfs_register(Box::into_raw(Box::new(vfs)), 0)
        }
    });
    ensure!(*rc == ffi::SQLITE_OK, "无法注册日志只读视图 ({rc})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_view_reads_only_committed_frames_without_touching_source_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("logs_2.sqlite");
        let wal = dir.path().join("logs_2.sqlite-wal");
        let shm = dir.path().join("logs_2.sqlite-shm");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             PRAGMA cache_size = 1;
             CREATE TABLE logs (id INTEGER PRIMARY KEY, body BLOB);
             INSERT INTO logs VALUES(1, zeroblob(5000));
             BEGIN IMMEDIATE;
             INSERT INTO logs VALUES(2, zeroblob(100000));",
            )
            .unwrap();
        let read_files = || {
            // Windows locks individual bytes after the two wal-index headers.
            let mut header = [0_u8; 96];
            File::open(&shm).unwrap().read_exact(&mut header).unwrap();
            (
                std::fs::read(&db).unwrap(),
                std::fs::read(&wal).unwrap(),
                header,
            )
        };
        let before = read_files();
        let read_count = |conn: &Connection| -> Result<i64> {
            assert!(conn.execute_batch("DELETE FROM logs").is_err());
            Ok(conn.query_row("SELECT count(*) FROM logs", [], |row| row.get(0))?)
        };
        assert_eq!(
            query(&db, Some(File::open(&wal).unwrap()), read_count).unwrap(),
            1
        );
        assert_eq!(before, read_files());
        writer.execute_batch("COMMIT").unwrap();
        assert_eq!(
            query(&db, Some(File::open(&wal).unwrap()), read_count).unwrap(),
            2
        );
        drop(writer);
        assert!(!wal.exists() && !shm.exists());
        assert_eq!(query(&db, None, read_count).unwrap(), 2);
        assert!(!wal.exists() && !shm.exists());
    }
}
