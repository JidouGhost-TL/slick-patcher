//! Native single-compressed HDiffPatch with zstd. Source and target hashes
//! remain the caller's responsibility; lengths are checked before allocation.
use crate::{Error, Result};
use std::ffi::{c_char, CStr};

extern "C" {
    fn slick_hdiff_make(
        old: *const u8,
        old_len: usize,
        target: *const u8,
        target_len: usize,
        level: i32,
        data: *mut *mut u8,
        length: *mut usize,
        error: *mut c_char,
        error_len: usize,
    ) -> i32;
    fn slick_hdiff_free(data: *mut u8);
    fn slick_hdiff_sizes(diff: *const u8, length: usize, old: *mut usize, new: *mut usize) -> i32;
    fn slick_hdiff_apply(
        old: *const u8,
        old_len: usize,
        diff: *const u8,
        diff_len: usize,
        out: *mut u8,
        out_len: usize,
        max_cache: usize,
    ) -> i32;
}

/// Make an HDIFFSF20 delta in process, using zstd level 1..=22.
pub fn make_hdiff(reference: &[u8], target: &[u8], level: i32) -> Result<Vec<u8>> {
    if !(1..=22).contains(&level) {
        return Err(Error::Refused("HDiff level must be 1..=22".into()));
    }
    // Force the native zstd dependency to be linked for the C++ plugin too.
    let _ = zstd_safe::version_number();
    let mut ptr = std::ptr::null_mut();
    let mut len = 0;
    let mut error = [0 as c_char; 512];
    // SAFETY: immutable slices live for the call; output slots are writable.
    let ok = unsafe {
        slick_hdiff_make(
            reference.as_ptr(),
            reference.len(),
            target.as_ptr(),
            target.len(),
            level,
            &mut ptr,
            &mut len,
            error.as_mut_ptr(),
            error.len(),
        )
    };
    if ok == 0 {
        // SAFETY: bridge always terminates its fixed-size error buffer.
        let text = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        return Err(Error::Refused(format!("HDiff: {text}")));
    }
    struct Allocation(*mut u8);
    impl Drop for Allocation {
        fn drop(&mut self) {
            // SAFETY: pointer is owned and freed exactly once by its allocator.
            unsafe { slick_hdiff_free(self.0) };
        }
    }
    let allocation = Allocation(ptr);
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| Error::Refused("HDiff output allocation failed".into()))?;
    // SAFETY: bridge returns an allocated buffer of exactly len bytes.
    out.extend_from_slice(unsafe { std::slice::from_raw_parts(allocation.0, len) });
    Ok(out)
}

/// Apply an HDIFFSF20 diff with an explicit expected length. For untrusted
/// manifests use `apply_hdiff_bounded` to limit both output and working cache.
pub fn apply_hdiff(reference: &[u8], patch: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    apply_hdiff_bounded(
        reference,
        patch,
        expected_len,
        expected_len,
        64 * 1024 * 1024,
    )
}

/// Refuse oversized output and decoder caches before allocating them. The
/// cache bound applies to the HPatch cache and zstd window individually.
pub fn apply_hdiff_bounded(
    reference: &[u8],
    patch: &[u8],
    expected_len: usize,
    max_output_bytes: usize,
    max_cache_bytes: usize,
) -> Result<Vec<u8>> {
    let mut old = 0;
    let mut new = 0;
    // SAFETY: patch is readable for its length; size slots are writable.
    if unsafe { slick_hdiff_sizes(patch.as_ptr(), patch.len(), &mut old, &mut new) } == 0 {
        return Err(Error::Refused(
            "not a supported zstd HDIFFSF20 patch".into(),
        ));
    }
    if old != reference.len() || new != expected_len {
        return Err(Error::Refused(
            "HDiff source or output size differs from expected size".into(),
        ));
    }
    if new > max_output_bytes {
        return Err(Error::Refused("HDiff output exceeds byte limit".into()));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(new)
        .map_err(|_| Error::Refused("HDiff output allocation failed".into()))?;
    out.resize(new, 0);
    // SAFETY: input/output slices live for the call, are disjoint and bounded;
    // bridge checks sizes and catches every C++ exception.
    if unsafe {
        slick_hdiff_apply(
            reference.as_ptr(),
            reference.len(),
            patch.as_ptr(),
            patch.len(),
            out.as_mut_ptr(),
            out.len(),
            max_cache_bytes,
        )
    } == 0
    {
        return Err(Error::Refused(
            "HDiff apply failed (corrupt patch or cache limit)".into(),
        ));
    }
    Ok(out)
}
