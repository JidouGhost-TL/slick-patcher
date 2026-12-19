//! Unified browser codec ABI: bounded Zstandard decoding and incremental SHA-256.
//!
//! The host owns input/output buffers and checks the pack manifest. This codec
//! never touches files or the network. Allocation pairs (`sp_alloc`/`sp_free`)
//! use matched layouts, so freeing with the original pair is sound.

use sha2::{Digest, Sha256};
use std::{
    alloc::{alloc_zeroed, dealloc, Layout},
    ptr, slice,
    sync::Mutex,
};

/// Largest single decode, matching both consumers' frame limit.
pub const MAX_FRAME_OUTPUT: usize = 128 * 1024 * 1024;

static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

fn set_error(message: impl Into<String>) {
    *LAST_ERROR.lock().expect("error mutex poisoned") = message.into();
}

/// Pointer to the last error message. The bytes live in the module's error
/// slot for the instance's lifetime; a later failing call may replace them,
/// so the host reads them immediately after the call that failed. Single
/// host thread per instance, as with every export here.
#[unsafe(no_mangle)]
pub extern "C" fn sp_last_error_ptr() -> *const u8 {
    LAST_ERROR.lock().expect("error mutex poisoned").as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn sp_last_error_len() -> usize {
    LAST_ERROR.lock().expect("error mutex poisoned").len()
}

/// Allocate `length` zeroed bytes, or null when the length is zero or over
/// the frame cap. Hosts must null-check: a null return is the allocator
/// refusing, and every other export treats a null input as failure.
#[unsafe(no_mangle)]
pub extern "C" fn sp_alloc(length: usize) -> *mut u8 {
    if length == 0 || length > MAX_FRAME_OUTPUT {
        return ptr::null_mut();
    }
    let layout = Layout::from_size_align(length, 1).expect("valid allocation length");
    // SAFETY: layout has a positive, bounded length.
    unsafe { alloc_zeroed(layout) }
}

/// Free a buffer returned by `sp_alloc`, using its original length.
///
/// # Safety
/// `address` and `length` must be the unmodified pair returned by `sp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sp_free(address: *mut u8, length: usize) {
    if !address.is_null() && length != 0 {
        // SAFETY: The caller returns the exact allocation pair, so this layout
        // matches the allocation. (A Vec round-trip would not: the allocator
        // may grant more capacity than requested.)
        let layout = Layout::from_size_align(length, 1).expect("valid allocation length");
        unsafe { dealloc(address, layout) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sp_sha256_new() -> *mut Sha256 {
    Box::into_raw(Box::new(Sha256::new()))
}

/// Add bytes to a SHA-256 context.
///
/// # Safety
/// Pointers must refer to live allocations of the stated length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sp_sha256_update(
    context: *mut Sha256,
    bytes: *const u8,
    length: usize,
) -> i32 {
    if context.is_null() || (bytes.is_null() && length != 0) {
        return -1;
    }
    // SAFETY: The caller provides live allocations for both pointers.
    let hash = unsafe { &mut *context };
    let input = if length == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(bytes, length) }
    };
    hash.update(input);
    0
}

/// Finish and destroy a SHA-256 context, writing 32 digest bytes.
///
/// # Safety
/// The context must be owned by the caller; `digest` must have 32 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sp_sha256_finish(context: *mut Sha256, digest: *mut u8) -> i32 {
    if context.is_null() || digest.is_null() {
        return -1;
    }
    // SAFETY: The caller owns the context and supplies 32 writable bytes.
    let hash = unsafe { Box::from_raw(context) }.finalize();
    unsafe { ptr::copy_nonoverlapping(hash.as_ptr(), digest, 32) };
    0
}

/// Destroy an unfinished SHA-256 context.
///
/// # Safety
/// The context must be an owned pointer from `sp_sha256_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sp_sha256_drop(context: *mut Sha256) {
    if !context.is_null() {
        // SAFETY: Ownership is transferred back exactly once.
        unsafe { drop(Box::from_raw(context)) };
    }
}

/// Decode one delta frame against an exact reference payload into a
/// caller-owned buffer. Returns decoded bytes, or -1 with `sp_last_error` set.
///
/// # Safety
/// All pointers must refer to distinct live allocations of their stated lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sp_zstd_decode(
    frame: *const u8,
    frame_length: usize,
    reference: *const u8,
    reference_length: usize,
    output: *mut u8,
    output_capacity: usize,
) -> i32 {
    LAST_ERROR.lock().expect("error mutex poisoned").clear();
    if frame.is_null()
        || output.is_null()
        || frame_length == 0
        || output_capacity == 0
        || output_capacity > MAX_FRAME_OUTPUT
        || (reference.is_null() && reference_length != 0)
    {
        return -1;
    }
    // SAFETY: The caller supplies non-overlapping live allocations.
    let input = unsafe { slice::from_raw_parts(frame, frame_length) };
    let dictionary = if reference_length == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(reference, reference_length) }
    };
    let destination = unsafe { slice::from_raw_parts_mut(output, output_capacity) };
    match slick_patch::codec::apply_into(dictionary, input, destination) {
        Ok(wrote) => i32::try_from(wrote).unwrap_or(-1),
        Err(error) => {
            set_error(error.to_string());
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_decode() {
        let plain = b"hello from a delta";
        let frame = zstandard::encode_all(&plain[..]).unwrap();
        // The output buffer is exactly the expected length, per the ABI contract.
        let mut output = [0u8; 18];
        let size = unsafe {
            sp_zstd_decode(
                frame.as_ptr(),
                frame.len(),
                ptr::null(),
                0,
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(size as usize, plain.len());
        assert_eq!(&output[..plain.len()], plain);
        let mut digest = [0u8; 32];
        let context = sp_sha256_new();
        assert_eq!(
            unsafe { sp_sha256_update(context, plain.as_ptr(), plain.len()) },
            0
        );
        assert_eq!(unsafe { sp_sha256_finish(context, digest.as_mut_ptr()) }, 0);
        assert_eq!(digest.as_slice(), Sha256::digest(plain).as_slice());
    }
    #[test]
    fn alloc_free_round_trip() {
        let ptr = sp_alloc(1024);
        assert!(!ptr.is_null());
        unsafe { sp_free(ptr, 1024) };
        assert!(sp_alloc(0).is_null());
        assert!(sp_alloc(MAX_FRAME_OUTPUT + 1).is_null());
    }
}
