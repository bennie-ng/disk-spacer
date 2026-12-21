//! Replays the event history macOS keeps for each volume (FSEvents), so a
//! scan can revisit only the folders that changed since the last one.
//!
//! What this Mac showed when it was tried (macOS 27, no Full Disk Access):
//! - With file-level events, the history keeps one record per path: the
//!   flags of everything that happened there, OR-ed together, the latest
//!   event id and the inode of the item. A path can no longer exist, or
//!   lead somewhere else, by the time it is replayed.
//! - Changing a folder's permissions names that folder. Adding a hard
//!   link names the new link and the folder holding the original. Cloning
//!   a file names the original too, but cloning a whole folder names only
//!   the two folders at the top, not the files inside them.
//! - A write is reported when the file is closed, not before, even after
//!   fsync: a file held open and growing goes unreported until then.
//! - Paths come spelled as the user sees them (/Users, /private/var), not
//!   under /System/Volumes/Data, so they are matched to the index by inode.
//! - Changes inside folders this process cannot read are still reported.
//! - Asking for events older than the oldest log left gives whatever is
//!   left, with no flag to say some are missing: see `reaches_back_to`.
//! - fseventsd reads its logs at one core's worth of CPU, in event id
//!   order and at a steady pace: about 50 seconds for four hours of this
//!   Mac's history, two minutes for a day. A long gap can take longer to
//!   replay than a full walk, and the share of ids covered after a few
//!   seconds says early how long the rest will take.

use std::ffi::{c_void, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const MUST_SCAN_SUB_DIRS: u32 = 0x01;
pub const EVENT_IDS_WRAPPED: u32 = 0x08;
pub const HISTORY_DONE: u32 = 0x10;
pub const ROOT_CHANGED: u32 = 0x20;
pub const ITEM_RENAMED: u32 = 0x800;
pub const ITEM_IS_DIR: u32 = 0x2_0000;

const CREATE_USE_CF_TYPES: u32 = 0x01;
const CREATE_WATCH_ROOT: u32 = 0x04;
const CREATE_FILE_EVENTS: u32 = 0x10;
const CREATE_USE_EXTENDED_DATA: u32 = 0x40;
/// Also send the events stored just before `since` in the same block, as
/// the header warns some can otherwise be skipped.
const CREATE_FULL_HISTORY: u32 = 0x80;
const CF_STRING_UTF8: u32 = 0x0800_0100;
const CF_NUMBER_SINT64: isize = 4;

type CFRef = *const c_void;

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

#[repr(C)]
struct CFUUIDBytes([u8; 16]);

type Callback = extern "C" fn(CFRef, *mut c_void, usize, CFRef, *const u32, *const u64);

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventsGetCurrentEventId() -> u64;
    fn FSEventsCopyUUIDForDevice(dev: libc::dev_t) -> CFRef;
    fn FSEventsGetLastEventIdForDeviceBeforeTime(dev: libc::dev_t, time: f64) -> u64;
    fn FSEventStreamCreate(
        allocator: CFRef,
        callback: Callback,
        context: *const Context,
        paths: CFRef,
        since_when: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFUUIDGetUUIDBytes(uuid: CFRef) -> CFUUIDBytes;
    fn CFStringCreateWithBytes(
        alloc: CFRef,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        external: u8,
    ) -> CFRef;
    fn CFStringGetFileSystemRepresentation(string: CFRef, buffer: *mut u8, max: isize) -> u8;
    fn CFArrayCreate(
        alloc: CFRef,
        values: *const CFRef,
        n: isize,
        callbacks: *const c_void,
    ) -> CFRef;
    fn CFArrayGetValueAtIndex(array: CFRef, index: isize) -> CFRef;
    fn CFDictionaryGetValue(dict: CFRef, key: CFRef) -> CFRef;
    fn CFNumberGetValue(number: CFRef, kind: isize, value: *mut c_void) -> u8;
    fn CFRelease(cf: CFRef);
    static kCFTypeArrayCallBacks: c_void;
}

extern "C" {
    fn dispatch_queue_create(label: *const i8, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

/// The id of the latest event on this Mac. Read it before looking at the
/// disk: replaying from it later covers every change made after.
pub fn current_id() -> u64 {
    // SAFETY: no arguments, returns a plain integer.
    unsafe { FSEventsGetCurrentEventId() }
}

/// Identifies the event history of a volume. When it differs from the one
/// stored with an event id, that id means nothing any more: the history was
/// discarded, the disk erased or the ids wrapped. `None` when the volume
/// keeps no history (read-only, or a disk image mounted on this Mac).
pub fn history_id(dev: u64) -> Option<String> {
    // SAFETY: returns a retained CFUUID or NULL, released once here.
    let bytes = unsafe {
        let uuid = FSEventsCopyUUIDForDevice(dev as libc::dev_t);
        if uuid.is_null() {
            return None;
        }
        let bytes = CFUUIDGetUUIDBytes(uuid).0;
        CFRelease(uuid);
        bytes
    };
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether the volume still has logs from before `unix_time`. fseventsd
/// drops its oldest logs to save space, and a replay from an id they held
/// silently starts at the oldest log left.
pub fn reaches_back_to(dev: u64, unix_time: u64) -> bool {
    // SAFETY: plain numbers in and out. Returns 0 for a time older than
    // the oldest log.
    unsafe { FSEventsGetLastEventIdForDeviceBeforeTime(dev as libc::dev_t, unix_time as f64) != 0 }
}

pub struct Event {
    /// The file or folder the event is about, as it was named then.
    pub path: PathBuf,
    pub flags: u32,
    pub id: u64,
    pub inode: Option<u64>,
}

struct Info {
    tx: mpsc::Sender<Vec<Event>>,
    path_key: CFRef,
    inode_key: CFRef,
}

/// Passes `each` every event recorded under `root` since event `since`, up
/// to the moment of the call, one per file or folder. False if the history
/// cannot be read, or will not all arrive within `timeout`: it gives up as
/// soon as the pace so far says so.
pub fn history(root: &Path, since: u64, timeout: Duration, mut each: impl FnMut(Event)) -> bool {
    let (tx, rx) = mpsc::channel();
    // SAFETY: every CF object created here is released once, after the
    // stream that uses it is stopped and invalidated, so the callback never
    // sees freed memory.
    unsafe {
        let info = Box::into_raw(Box::new(Info {
            tx,
            path_key: cf_string(b"path"),
            inode_key: cf_string(b"fileID"),
        }));
        let context = Context {
            version: 0,
            info: info.cast(),
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        let path = cf_string(root.as_os_str().as_bytes());
        let mut stream = std::ptr::null_mut();
        if !path.is_null() {
            let paths = CFArrayCreate(std::ptr::null(), &path, 1, &kCFTypeArrayCallBacks);
            CFRelease(path);
            stream = FSEventStreamCreate(
                std::ptr::null(),
                callback,
                &context,
                paths,
                since,
                0.0,
                CREATE_USE_CF_TYPES
                    | CREATE_WATCH_ROOT
                    | CREATE_FILE_EVENTS
                    | CREATE_USE_EXTENDED_DATA
                    | CREATE_FULL_HISTORY,
            );
            CFRelease(paths);
        }

        let mut done = false;
        if !stream.is_null() {
            let queue = dispatch_queue_create(c"disk-spacer.fsevents".as_ptr(), std::ptr::null());
            FSEventStreamSetDispatchQueue(stream, queue);
            let end = FSEventsGetCurrentEventId();
            if FSEventStreamStart(stream) != 0 {
                let started = Instant::now();
                let deadline = started + timeout;
                let mut reached = since;
                while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                    let Ok(batch) = rx.recv_timeout(left.min(Duration::from_secs(1))) else {
                        if Instant::now() < deadline
                            && !too_slow(started, since, reached, end, timeout)
                        {
                            continue;
                        }
                        break;
                    };
                    for event in batch {
                        done |= event.flags & HISTORY_DONE != 0;
                        if event.id <= end {
                            reached = reached.max(event.id);
                        }
                        each(event);
                    }
                    if done || too_slow(started, since, reached, end, timeout) {
                        break;
                    }
                }
                FSEventStreamStop(stream);
            }
            FSEventStreamInvalidate(stream);
            // Stop and Invalidate only promise no further calls, not that a
            // call already running or queued has finished, and it uses
            // `info`. The queue is serial, so once this runs none is left.
            dispatch_sync_f(queue, std::ptr::null_mut(), nothing);
            FSEventStreamRelease(stream);
            dispatch_release(queue);
        }
        let info = Box::from_raw(info);
        CFRelease(info.path_key);
        CFRelease(info.inode_key);
        done
    }
}

extern "C" fn nothing(_: *mut c_void) {}

/// Whether a replay that has reached event `reached` of `since..end` after
/// running since `started` will take longer than `timeout` in all. The
/// history is replayed in id order at a steady pace, so the share of ids
/// covered is the share of the time it needs.
fn too_slow(started: Instant, since: u64, reached: u64, end: u64, timeout: Duration) -> bool {
    let elapsed = started.elapsed();
    // Nothing to go on yet: the first block can be slow to come, and the
    // deadline still holds.
    if elapsed < Duration::from_secs(2) || end <= since || reached <= since {
        return false;
    }
    let share = (reached.saturating_sub(since)) as f64 / (end - since) as f64;
    elapsed.as_secs_f64() > share * timeout.as_secs_f64()
}

/// SAFETY: the caller releases the result, which is NULL for bytes that
/// are not UTF-8.
unsafe fn cf_string(bytes: &[u8]) -> CFRef {
    CFStringCreateWithBytes(
        std::ptr::null(),
        bytes.as_ptr(),
        bytes.len() as isize,
        CF_STRING_UTF8,
        0,
    )
}

extern "C" fn callback(
    _stream: CFRef,
    info: *mut c_void,
    count: usize,
    details: CFRef,
    flags: *const u32,
    ids: *const u64,
) {
    // SAFETY: with these create flags FSEvents passes a CFArray of `count`
    // dictionaries, plus `count` flags and ids, and `info` is the Info boxed
    // in `history`, alive until the stream is invalidated.
    unsafe {
        let info = &*(info as *const Info);
        let batch = (0..count)
            .map(|i| {
                let detail = CFArrayGetValueAtIndex(details, i as isize);
                let mut path = vec![0u8; libc::PATH_MAX as usize * 4];
                let string = CFDictionaryGetValue(detail, info.path_key);
                if string.is_null()
                    || CFStringGetFileSystemRepresentation(
                        string,
                        path.as_mut_ptr(),
                        path.len() as isize,
                    ) == 0
                {
                    path.clear();
                }
                path.truncate(path.iter().position(|&b| b == 0).unwrap_or(path.len()));
                let number = CFDictionaryGetValue(detail, info.inode_key);
                let mut inode = 0i64;
                let inode = (!number.is_null()
                    && CFNumberGetValue(number, CF_NUMBER_SINT64, (&mut inode as *mut i64).cast())
                        != 0)
                    .then_some(inode as u64);
                Event {
                    path: PathBuf::from(OsStr::from_bytes(&path)),
                    flags: *flags.add(i),
                    id: *ids.add(i),
                    inode,
                }
            })
            .collect();
        // Fails only once `history` has given up waiting; nothing to do then.
        let _ = info.tx.send(batch);
    }
}
