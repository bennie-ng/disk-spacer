use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Size and free space of the volume holding a path, in bytes.
pub struct VolumeStats {
    pub total: u64,
    pub free: u64,
}

impl VolumeStats {
    /// Same definition as the "Used" column of `df`.
    pub fn used(&self) -> u64 {
        self.total - self.free
    }
}

pub fn stats(path: &Path) -> io::Result<VolumeStats> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut vfs = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: c_path is a valid NUL-terminated string and vfs is writable.
    if unsafe { libc::statvfs(c_path.as_ptr(), vfs.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it filled the struct.
    let vfs = unsafe { vfs.assume_init() };
    let block = vfs.f_frsize as u64;
    Ok(VolumeStats {
        total: vfs.f_blocks as u64 * block,
        free: vfs.f_bfree as u64 * block,
    })
}

/// True when `path` is the top directory of its volume, so a scan of it
/// covers everything the volume holds.
pub fn is_mount_root(path: &Path) -> io::Result<bool> {
    match path.parent() {
        None => Ok(true),
        Some(parent) => Ok(path.metadata()?.dev() != parent.metadata()?.dev()),
    }
}
