// SPDX-License-Identifier: LGPL-2.1-or-later
//! Sets the shared library's soname to `libaudiocaps.so.<ABI major>` on Linux. Windows has no
//! soname: the DLL is `audiocaps.dll`, with its version in `ac_version()`.

fn main() {
    // Keep in step with AC_ABI_VERSION in src/lib.rs. The target, not the host, decides.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libaudiocaps.so.1");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
