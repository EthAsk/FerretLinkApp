//! macOS privacy permissions FerretLink Client needs for remote sessions:
//! Screen Recording (to show the screen) and Accessibility (to move the
//! pointer and type). Both are granted by the user in System Settings;
//! this checks them and asks.

#[derive(serde::Serialize, Clone, Copy, PartialEq, Debug)]
pub struct Permissions {
    /// The platform has permissions to ask for at all.
    pub applies: bool,
    pub screen: bool,
    pub accessibility: bool,
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
        static kAXTrustedCheckOptionPrompt: *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    pub fn screen() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub fn accessibility() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    /// Show macOS's own prompt (only the first time); open the settings
    /// page if it's already been asked.
    pub fn ask_screen() {
        if !unsafe { CGRequestScreenCaptureAccess() } {
            open_pane("Privacy_ScreenCapture");
        }
    }

    pub fn ask_accessibility() {
        let trusted = unsafe {
            let keys = [kAXTrustedCheckOptionPrompt];
            let values = [kCFBooleanTrue];
            let dict = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let r = AXIsProcessTrustedWithOptions(dict);
            if !dict.is_null() {
                CFRelease(dict);
            }
            r
        };
        if !trusted {
            open_pane("Privacy_Accessibility");
        }
    }

    fn open_pane(anchor: &str) {
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(format!(
                "x-apple.systempreferences:com.apple.preference.security?{anchor}"
            ))
            .spawn();
    }
}

pub fn check() -> Permissions {
    #[cfg(target_os = "macos")]
    {
        Permissions {
            applies: true,
            screen: imp::screen(),
            accessibility: imp::accessibility(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Permissions {
            applies: false,
            screen: true,
            accessibility: true,
        }
    }
}

pub fn missing() -> bool {
    let p = check();
    !(p.screen && p.accessibility)
}

/// Ask for one permission: "screen" or "accessibility".
pub fn ask(kind: &str) {
    #[cfg(target_os = "macos")]
    match kind {
        "screen" => imp::ask_screen(),
        "accessibility" => imp::ask_accessibility(),
        _ => {}
    }
    #[cfg(not(target_os = "macos"))]
    let _ = kind;
}
