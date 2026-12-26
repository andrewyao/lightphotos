// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stand-ins for the two private CoreGraphics functions winit links for
//! `Window::set_blur`, which this app never calls. The Mac App Store refuses a
//! binary that imports private symbols, and a definition here keeps the linker
//! from importing Apple's. `scripts/make-app-store.sh` checks that it did.

use std::ffi::c_void;

#[no_mangle]
extern "C" fn CGSMainConnectionID() -> *mut c_void {
    std::ptr::null_mut()
}

/// Returns `kCGErrorFailure`.
#[no_mangle]
extern "C" fn CGSSetWindowBackgroundBlurRadius(
    _connection: *mut c_void,
    _window: isize,
    _radius: i64,
) -> i32 {
    1000
}
