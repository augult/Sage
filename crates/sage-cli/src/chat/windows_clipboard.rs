//! An explicit paste command for Windows consoles whose key events do not
//! distinguish a terminal paste from typing. The clipboard is only opened on
//! the user's paste key, never polled or read when a session starts.

use std::{ffi::c_void, ptr::null_mut, slice};

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(window: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalSize(memory: *mut c_void) -> usize;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
}

struct OpenClipboardGuard;

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: this guard exists only after OpenClipboard succeeds.
        unsafe { CloseClipboard() };
    }
}

struct Locked(*mut c_void);

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: this guard exists only after GlobalLock succeeds.
        unsafe { GlobalUnlock(self.0) };
    }
}

pub(super) fn text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: a null owner opens the clipboard for this calling task.
    if unsafe { OpenClipboard(null_mut()) } == 0 {
        return None;
    }
    let _clipboard = OpenClipboardGuard;
    // SAFETY: the guard keeps the clipboard opened for these calls.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: CF_UNICODETEXT is a clipboard-owned HGLOBAL; the handle is
    // valid until CloseClipboard. The caller must not free or modify it.
    let len = unsafe { GlobalSize(handle) } / size_of::<u16>();
    if len == 0 || len > isize::MAX as usize / size_of::<u16>() {
        return None;
    }
    // SAFETY: the global memory remains owned by the clipboard.
    let data = unsafe { GlobalLock(handle) }.cast::<u16>();
    if data.is_null() {
        return None;
    }
    let _locked = Locked(handle);
    // SAFETY: GlobalLock gave an aligned pointer to at least len UTF-16
    // code units, bounded above by GlobalSize. Decode before either guard drops.
    let data = unsafe { slice::from_raw_parts(data, len) };
    let end = data.iter().position(|&unit| unit == 0)?;
    Some(String::from_utf16_lossy(&data[..end]))
}
