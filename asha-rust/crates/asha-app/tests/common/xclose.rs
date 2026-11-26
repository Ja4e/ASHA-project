// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A minimal X11 client for the GUI-reopen lifecycle tests.
//!
//! xdotool/wmctrl are not available in the build environment, so the
//! tests talk to libX11 directly (dlopen, no build-time dependency) to
//! find the application's toplevel window by its title and to close it
//! exactly the way a window manager does: a `WM_DELETE_WINDOW`
//! ClientMessage, which GDK turns into the window's close-request
//! signal — the same code path as clicking the window's close button
//! under a real desktop. The application's close-request handler then
//! destroys the window while the ASHA backend keeps running.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr, CString};

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;

/// The `XClientMessageEvent` layout from Xlib.h. It is written into an
/// `XEvent`-sized (192-byte) buffer, because `XSendEvent` copies
/// `sizeof(XEvent)` bytes from the pointer it is given.
#[repr(C)]
struct XClientMessageEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C, align(8))]
struct XEventBuf([u8; 192]);

/// Tolerate windows that vanish mid-walk: the GUI DESTROYS its window
/// on close, so a window seen by XQueryTree can be gone by the time
/// we ask for its name. BadWindow on a name/property query is a
/// miss, not a crash (send_event/close failures still surface through
/// their return values, which the assertions check).
unsafe extern "C" fn ignore_bad_window(_ev: *mut std::ffi::c_void) -> std::ffi::c_int {
    0
}
type XSetErrorHandlerFn = unsafe extern "C" fn(
    Option<unsafe extern "C" fn(*mut std::ffi::c_void) -> std::ffi::c_int>,
) -> *mut std::ffi::c_void;

type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut Display;
type XCloseDisplayFn = unsafe extern "C" fn(*mut Display) -> c_int;
type XDefaultRootWindowFn = unsafe extern "C" fn(*mut Display) -> Window;
type XQueryTreeFn = unsafe extern "C" fn(
    *mut Display,
    Window,
    *mut Window,
    *mut Window,
    *mut *mut Window,
    *mut c_uint,
) -> c_int;
type XFetchNameFn = unsafe extern "C" fn(*mut Display, Window, *mut *mut c_char) -> c_int;
type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type XInternAtomFn = unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom;
type XSendEventFn =
    unsafe extern "C" fn(*mut Display, Window, c_int, c_long, *mut XEventBuf) -> c_int;
type XFlushFn = unsafe extern "C" fn(*mut Display) -> c_int;

/// An open connection to `$DISPLAY`. Not `Send`: Xlib connections are
/// thread-bound; each test creates and uses one on its own thread.
pub struct X11 {
    dpy: *mut Display,
    lib: *mut c_void,
    default_root_window: XDefaultRootWindowFn,
    query_tree: XQueryTreeFn,
    fetch_name: XFetchNameFn,
    free: XFreeFn,
    intern_atom: XInternAtomFn,
    send_event: XSendEventFn,
    flush: XFlushFn,
    close_display: XCloseDisplayFn,
}

/// Raw dlsym (the `open` closure cannot escape).
fn sym_inner(lib: *mut c_void, name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    unsafe { libc::dlsym(lib, c.as_ptr()) }
}

impl X11 {
    /// Connect to the display named by `$DISPLAY` (or the default).
    /// `None` when `DISPLAY` is unset/unreachable or libX11 cannot be
    /// loaded.
    pub fn open() -> Option<X11> {
        unsafe {
            let lib_name = CString::new("libX11.so.6").ok()?;
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            // Tolerate destroyed windows during the title walks (see
            // `ignore_bad_window`).
            let set_error_handler: XSetErrorHandlerFn =
                std::mem::transmute::<*mut c_void, XSetErrorHandlerFn>(sym_inner(
                    lib,
                    "XSetErrorHandler",
                ));
            set_error_handler(Some(ignore_bad_window));
            let sym = |name: &str| -> *mut c_void {
                let c = CString::new(name).unwrap();
                libc::dlsym(lib, c.as_ptr())
            };
            let _ = &sym;
            let open_ptr = sym("XOpenDisplay");
            if open_ptr.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let open: XOpenDisplayFn = std::mem::transmute(open_ptr);
            let dpy = open(std::ptr::null());
            if dpy.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let required: [(&str, *mut c_void); 8] = [
                ("XDefaultRootWindow", sym("XDefaultRootWindow")),
                ("XQueryTree", sym("XQueryTree")),
                ("XFetchName", sym("XFetchName")),
                ("XFree", sym("XFree")),
                ("XInternAtom", sym("XInternAtom")),
                ("XSendEvent", sym("XSendEvent")),
                ("XFlush", sym("XFlush")),
                ("XCloseDisplay", sym("XCloseDisplay")),
            ];
            if required.iter().any(|(_, p)| p.is_null()) {
                libc::dlclose(lib);
                return None;
            }
            let f = |name: &str| -> *mut c_void {
                required
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, p)| *p)
                    .unwrap()
            };
            Some(X11 {
                dpy,
                lib,
                default_root_window: std::mem::transmute::<*mut c_void, XDefaultRootWindowFn>(f(
                    "XDefaultRootWindow",
                )),
                query_tree: std::mem::transmute::<*mut c_void, XQueryTreeFn>(f("XQueryTree")),
                fetch_name: std::mem::transmute::<*mut c_void, XFetchNameFn>(f("XFetchName")),
                free: std::mem::transmute::<*mut c_void, XFreeFn>(f("XFree")),
                intern_atom: std::mem::transmute::<*mut c_void, XInternAtomFn>(f("XInternAtom")),
                send_event: std::mem::transmute::<*mut c_void, XSendEventFn>(f("XSendEvent")),
                flush: std::mem::transmute::<*mut c_void, XFlushFn>(f("XFlush")),
                close_display: std::mem::transmute::<*mut c_void, XCloseDisplayFn>(f(
                    "XCloseDisplay",
                )),
            })
        }
    }

    /// The first window (depth-first from the root) whose title
    /// contains `needle`.
    pub fn find_window_by_title(&self, needle: &str) -> Option<Window> {
        let root = unsafe { (self.default_root_window)(self.dpy) };
        self.search(root, needle, 0)
    }

    fn search(&self, w: Window, needle: &str, depth: u32) -> Option<Window> {
        if depth > 8 {
            return None;
        }
        if let Some(title) = self.title_of(w) {
            if title.contains(needle) {
                return Some(w);
            }
        }
        for child in self.children_of(w) {
            if let Some(hit) = self.search(child, needle, depth + 1) {
                return Some(hit);
            }
        }
        None
    }

    fn title_of(&self, w: Window) -> Option<String> {
        let mut name: *mut c_char = std::ptr::null_mut();
        let ok = unsafe { (self.fetch_name)(self.dpy, w, &mut name) };
        if ok == 0 || name.is_null() {
            return None;
        }
        let title = unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.free)(name as *mut c_void) };
        Some(title)
    }

    fn children_of(&self, w: Window) -> Vec<Window> {
        let mut root: Window = 0;
        let mut parent: Window = 0;
        let mut children: *mut Window = std::ptr::null_mut();
        let mut n: c_uint = 0;
        let ok = unsafe {
            (self.query_tree)(self.dpy, w, &mut root, &mut parent, &mut children, &mut n)
        };
        if ok == 0 {
            return Vec::new();
        }
        let out = if children.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(children, n as usize) }.to_vec()
        };
        if !children.is_null() {
            unsafe { (self.free)(children as *mut c_void) };
        }
        out
    }

    /// Close the window the way a window manager does. Returns whether
    /// the message could be sent; the window's actual destruction is
    /// asynchronous (the app processes it on its GTK main loop).
    pub fn close_window(&self, w: Window) -> bool {
        let protocols = {
            let c = CString::new("WM_PROTOCOLS").unwrap();
            unsafe { (self.intern_atom)(self.dpy, c.as_ptr(), 0) }
        };
        let delete = {
            let c = CString::new("WM_DELETE_WINDOW").unwrap();
            unsafe { (self.intern_atom)(self.dpy, c.as_ptr(), 0) }
        };
        if protocols == 0 || delete == 0 {
            return false;
        }
        let mut buf = XEventBuf([0u8; 192]);
        {
            let ev = buf.0.as_mut_ptr() as *mut XClientMessageEvent;
            unsafe {
                (*ev).kind = 33; // ClientMessage
                (*ev).display = self.dpy;
                (*ev).window = w;
                (*ev).message_type = protocols;
                (*ev).format = 32;
                (*ev).data[0] = delete as c_long;
                (*ev).data[1] = 0; // CurrentTime
            }
        }
        let ok = unsafe { (self.send_event)(self.dpy, w, 0, 0, &mut buf) };
        unsafe { (self.flush)(self.dpy) };
        ok != 0
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        unsafe {
            (self.close_display)(self.dpy);
            libc::dlclose(self.lib);
        }
    }
}
