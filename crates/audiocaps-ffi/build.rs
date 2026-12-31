// SPDX-License-Identifier: LGPL-2.1-or-later
//! Sets the shared library's soname to `libaudiocaps.so.<ABI major>` on Linux, when the `soname`
//! feature is on (the default). Windows has no soname: the DLL is `audiocaps.dll`, with its version
//! in `ac_version()`.
//!
//! Cargo passes a dependency's `rustc-cdylib-link-arg` on to every cdylib that links it, so a
//! library that links this crate (IceCaps) would get our soname as well; it turns the feature off
//! with `default-features = false`.

fn main() {
    // Keep in step with AC_ABI_VERSION in src/lib.rs. The target, not the host, decides.
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    if linux && std::env::var_os("CARGO_FEATURE_SONAME").is_some() {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libaudiocaps.so.1");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
