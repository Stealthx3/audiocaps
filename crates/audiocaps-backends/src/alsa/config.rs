// SPDX-License-Identifier: LGPL-2.1-or-later
//! alsa-lib's configuration, read into a tree of our own.
//!
//! The tree alsa-lib shares between all callers in a process must not be saved: `snd_config_save`
//! walks it without alsa-lib's lock, while the first open of a card or PCM in any thread, the app's
//! own included, may still load files into it and free parts of it (pending `@hooks`). A lock here
//! would not stop the app. So the files are loaded with `snd_config_update_r` into a private tree
//! that no other thread can reach; it is saved and freed straight away.
//!
//! The text is the configuration as loaded, before any open. `cards` and hooks that configuration
//! files declare are still pending in it; `alsa_conf::load_cards` and `alsa_conf::apply_hooks`
//! evaluate them. The shared tree had the same text until the first open.
#![allow(unsafe_code)]

use std::ffi::c_int;
use std::ptr;
use std::sync::{Arc, Mutex};

use alsa_sys as sys;

/// Which files the cached text came from, as `snd_config_update_r` records it, and the text.
struct Cached {
    update: *mut sys::snd_config_update_t,
    text: Arc<String>,
}

// SAFETY: the record is plain memory without thread affinity. It is owned by this struct and only
// used under the `CACHE` lock.
unsafe impl Send for Cached {}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

/// Owns a configuration tree no other code has a pointer to.
struct Tree(*mut sys::snd_config_t);

impl Drop for Tree {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a tree from `snd_config_update_r`, freed once.
            unsafe { sys::snd_config_delete(self.0) };
        }
    }
}

/// Owns an output buffer.
struct Buffer(*mut sys::snd_output_t);

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: from a successful `snd_output_buffer_open`, closed once.
        unsafe { sys::snd_output_close(self.0) };
    }
}

fn check(call: &'static str, result: c_int) -> Result<c_int, String> {
    if result < 0 {
        Err(alsa::Error::new(call, -result).to_string())
    } else {
        Ok(result)
    }
}

/// The configuration files as alsa-lib loads them, as `snd_config_save` text. They are read again
/// only when alsa-lib's own check says a file changed; until then the saved text is reused.
pub(super) fn read() -> Result<Arc<String>, String> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut update, text) = match cache.take() {
        Some(c) => (c.update, Some(c.text)),
        None => (ptr::null_mut(), None),
    };
    let mut top = ptr::null_mut();
    // SAFETY: both are valid out-pointers to null or to a record this module owns. The call frees
    // that record and nulls `update` when it replaces it or fails. No path: the default files.
    let result = unsafe { sys::snd_config_update_r(&mut top, &mut update, ptr::null()) };
    let tree = Tree(top);
    let text = check("snd_config_update_r", result).and_then(|changed| match text {
        Some(t) if changed == 0 => Ok(t),
        _ => save(&tree).map(Arc::new),
    });
    match text {
        Ok(text) => {
            *cache = Some(Cached {
                update,
                text: text.clone(),
            });
            Ok(text)
        }
        Err(e) => {
            if !update.is_null() {
                // SAFETY: the record is ours, and nothing keeps it: the next call reads again.
                unsafe { sys::snd_config_update_free(update) };
            }
            Err(e)
        }
    }
}

fn save(tree: &Tree) -> Result<String, String> {
    if tree.0.is_null() {
        return Err("snd_config_update_r gave no configuration".into());
    }
    let mut out = ptr::null_mut();
    // SAFETY: a valid out-pointer.
    let result = unsafe { sys::snd_output_buffer_open(&mut out) };
    check("snd_output_buffer_open", result)?;
    let out = Buffer(out);
    // SAFETY: both are valid, and no other thread can reach either.
    let result = unsafe { sys::snd_config_save(tree.0, out.0) };
    check("snd_config_save", result)?;
    let mut text = ptr::null_mut();
    // SAFETY: `out` is open; the call returns its buffer and that buffer's length.
    let len = unsafe { sys::snd_output_buffer_string(out.0, &mut text) };
    if text.is_null() || len == 0 {
        return Ok(String::new());
    }
    // SAFETY: `len` initialized bytes, valid until `out` is closed below.
    let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), len) };
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
