//! Bits shared by the macOS and Linux services.

use std::path::PathBuf;

/// A user's name, home folder and primary group.
pub fn user_name(uid: u32) -> Option<(String, PathBuf, u32)> {
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let r = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if r != 0 || out.is_null() {
        return None;
    }
    let s = |p: *const libc::c_char| {
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_string_lossy()
            .into_owned()
    };
    Some((s(pw.pw_name), PathBuf::from(s(pw.pw_dir)), pw.pw_gid))
}
