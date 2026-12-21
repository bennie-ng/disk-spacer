use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Size of the volume holding a path and the space in use on it, in bytes.
pub struct VolumeStats {
    pub total: u64,
    /// Same definition as the "Used" column of `df`.
    pub used: u64,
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
    let total = vfs.f_blocks as u64 * block;
    let not_free = total - vfs.f_bfree as u64 * block;
    #[cfg(target_os = "macos")]
    let used = space_used(&c_path).unwrap_or(not_free);
    #[cfg(not(target_os = "macos"))]
    let used = not_free;
    Ok(VolumeStats { total, used })
}

/// What this volume alone occupies. APFS volumes in a container share their
/// free space, so "total minus free" would count the other volumes too.
/// None on filesystems that do not report it.
#[cfg(target_os = "macos")]
fn space_used(c_path: &CString) -> Option<u64> {
    #[repr(C, packed)]
    struct Reply {
        length: u32,
        used: i64,
    }
    // SAFETY: attrlist is plain integers, for which all-zero is valid.
    let mut request: libc::attrlist = unsafe { std::mem::zeroed() };
    request.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    request.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED;
    let mut reply = Reply { length: 0, used: 0 };
    // SAFETY: c_path is NUL-terminated, and reply is writable and as large
    // as the size passed.
    let status = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&mut request as *mut libc::attrlist).cast(),
            (&mut reply as *mut Reply).cast(),
            std::mem::size_of::<Reply>(),
            0,
        )
    };
    (status == 0).then_some(reply.used as u64)
}

/// True when `path` is the top directory of its volume, so a scan of it
/// covers everything the volume holds. `path` must be canonical.
#[cfg(target_os = "macos")]
pub fn is_mount_root(path: &Path) -> io::Result<bool> {
    // Device ids cannot tell: /System/Volumes/Data shares one with its parent.
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: c_path is a valid NUL-terminated string and fs is writable.
    if unsafe { libc::statfs(c_path.as_ptr(), fs.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs returned 0, so it filled the struct, and f_mntonname
    // is NUL-terminated.
    let mounted_on = unsafe { std::ffi::CStr::from_ptr(fs.assume_init_ref().f_mntonname.as_ptr()) };
    Ok(mounted_on == c_path.as_c_str())
}

#[cfg(not(target_os = "macos"))]
pub fn is_mount_root(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    match path.parent() {
        None => Ok(true),
        Some(parent) => Ok(path.metadata()?.dev() != parent.metadata()?.dev()),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn data_volume_is_a_mount_root_and_used_matches_df() {
        let data = Path::new("/System/Volumes/Data");
        assert!(is_mount_root(data).unwrap());
        assert!(!is_mount_root(&data.join("Users")).unwrap());

        let df = std::process::Command::new("df").arg("-k").arg(data).output().unwrap();
        let df = String::from_utf8(df.stdout).unwrap();
        let used_kb: u64 =
            df.lines().last().unwrap().split_whitespace().nth(2).unwrap().parse().unwrap();
        let used = stats(data).unwrap().used;
        assert!(used.abs_diff(used_kb * 1024) < 100_000_000, "{used} vs df {used_kb} kB");
    }
}
