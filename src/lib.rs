#![allow(non_snake_case)]

// NoneIME root library exports and COM server implementation

pub mod composition;
pub mod config;
pub mod dictionary;
pub mod imekit_engine;
pub mod key_handler;

#[cfg(windows)]
pub mod candidate_window;
#[cfg(windows)]
pub mod lang_bar;
#[cfg(windows)]
pub mod register;
#[cfg(windows)]
pub mod tsf;

#[cfg(windows)]
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::{AtomicIsize, Ordering};
#[cfg(windows)]
use std::sync::Once;
#[cfg(windows)]
use windows_core::{BOOL, GUID, HRESULT};
#[cfg(windows)]
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, HINSTANCE, HMODULE, S_FALSE, S_OK};
#[cfg(windows)]
use windows::Win32::System::Com::IClassFactory;
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
#[cfg(windows)]
use windows::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
#[cfg(windows)]
use windows_core::Interface;

#[cfg(windows)]
static DLL_INSTANCE: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
static INIT: Once = Once::new();

#[cfg(windows)]
pub(crate) fn dll_instance() -> HINSTANCE {
    HINSTANCE(DLL_INSTANCE.load(Ordering::SeqCst) as _)
}

/// Read the full module path, growing the buffer for paths longer than MAX_PATH.
#[cfg(windows)]
fn module_file_name(module: HMODULE) -> Option<Vec<u16>> {
    const MAX_PATH_LEN: usize = 32_768;
    let mut capacity = 260usize;
    loop {
        let mut buf = vec![0u16; capacity];
        let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
        if len == 0 {
            return None;
        }
        if len < capacity || capacity >= MAX_PATH_LEN {
            buf.truncate(len.min(capacity));
            return Some(buf);
        }
        capacity = (capacity * 2).min(MAX_PATH_LEN);
    }
}

/// Lazily perform initialization that must not run under the loader lock in DllMain:
/// registering the candidate window class and loading NoneIME.ini.
#[cfg(windows)]
pub(crate) fn ensure_initialized() {
    INIT.call_once(|| {
        let instance = dll_instance();
        let _ = candidate_window::CandidateWindow::register_class(instance);

        if let Some(wide) = module_file_name(HMODULE(instance.0)) {
            let path = PathBuf::from(OsString::from_wide(&wide));
            config::load_dll_directory_config(&path);
        }
    });
}

/// # Safety
/// Called by the Windows loader. `hinst` must be the module instance handle and
/// `reason` a valid DLL notification code.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: HINSTANCE,
    reason: u32,
    _reserved: *mut std::ffi::c_void,
) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => {
            // Only lock-free state is touched here; all real initialization is
            // deferred to `ensure_initialized()` on a normal TSF thread.
            DLL_INSTANCE.store(hinst.0 as isize, Ordering::SeqCst);
            BOOL(1)
        }
        DLL_PROCESS_DETACH => BOOL(1),
        _ => BOOL(1),
    }
}

/// # Safety
/// COM entry point. `rclsid` and `riid` must point to valid GUIDs and `ppv`
/// must be a valid out pointer.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut std::ffi::c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return windows::Win32::Foundation::E_INVALIDARG;
    }

    if *rclsid != register::CLSID_NONE_IME {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    let factory: IClassFactory = tsf::ClassFactory::new().into();
    factory.query(riid, ppv)
}

/// # Safety
/// COM entry point; safe to call at any time from the COM runtime.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if tsf::DLL_REF_COUNT.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// # Safety
/// COM registration entry point called by regsvr32.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    let instance = dll_instance();
    let wide = match module_file_name(HMODULE(instance.0)) {
        Some(w) => w,
        None => return windows::Win32::Foundation::E_FAIL,
    };
    let path = PathBuf::from(OsString::from_wide(&wide));

    match register::register_server(&path) {
        Ok(_) => S_OK,
        Err(e) => e.code(),
    }
}

/// # Safety
/// COM unregistration entry point called by regsvr32 /u.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    match register::unregister_server() {
        Ok(_) => S_OK,
        Err(e) => e.code(),
    }
}
