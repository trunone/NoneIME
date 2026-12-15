#![cfg(windows)]
// Temporary local smoke test for the built DLL exports and COM lifetime handling.

use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, FreeLibrary, S_FALSE, S_OK};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::TextServices::ITfTextInputProcessor;
use windows_core::{GUID, HRESULT, IUnknown, Interface};

type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
type DllCanUnloadNowFn = unsafe extern "system" fn() -> HRESULT;

#[test]
fn dll_exports_and_factory_refcount() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        std::env::var_os("NONEIME_DLL").map(PathBuf::from),
        Some(manifest_dir.join("bin").join("x64").join("Debug").join("NoneIME.dll")),
        Some(manifest_dir.join("bin").join("x64").join("Release").join("NoneIME.dll")),
    ];
    let Some(path) = candidates.into_iter().flatten().find(|p| p.exists()) else {
        eprintln!("skipping: built NoneIME.dll not found (run build.ps1 first)");
        return;
    };
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let hmodule = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.expect("LoadLibraryW");
    assert!(!hmodule.0.is_null());

    let can_unload_ptr = unsafe { GetProcAddress(hmodule, windows_core::s!("DllCanUnloadNow")) }
        .expect("DllCanUnloadNow export");
    let get_class_ptr = unsafe { GetProcAddress(hmodule, windows_core::s!("DllGetClassObject")) }
        .expect("DllGetClassObject export");
    assert!(unsafe { GetProcAddress(hmodule, windows_core::s!("DllRegisterServer")) }.is_some());
    assert!(unsafe { GetProcAddress(hmodule, windows_core::s!("DllUnregisterServer")) }.is_some());

    let can_unload: DllCanUnloadNowFn = unsafe { std::mem::transmute(can_unload_ptr) };
    let get_class: DllGetClassObjectFn = unsafe { std::mem::transmute(get_class_ptr) };

    assert_eq!(unsafe { can_unload() }, S_OK);

    let clsid = GUID::from_u128(0xd2291a80_84d8_4641_9ab2_bdd1472c846b);
    let mut ppv = std::ptr::null_mut();
    assert_eq!(
        unsafe { get_class(&clsid, &IClassFactory::IID, &mut ppv) },
        S_OK
    );
    assert!(!ppv.is_null());

    let other = GUID::from_u128(1);
    let mut ppv_other = std::ptr::null_mut();
    assert_eq!(
        unsafe { get_class(&other, &IClassFactory::IID, &mut ppv_other) },
        CLASS_E_CLASSNOTAVAILABLE
    );

    let factory: IClassFactory = unsafe { IClassFactory::from_raw(ppv) };
    assert_eq!(unsafe { can_unload() }, S_FALSE, "live class factory must pin the DLL");

    let tip: ITfTextInputProcessor = unsafe { factory.CreateInstance(None) }.expect("CreateInstance");
    assert_eq!(unsafe { can_unload() }, S_FALSE, "live TIP instance must pin the DLL");

    drop(tip);
    assert_eq!(
        unsafe { can_unload() },
        S_FALSE,
        "class factory alone must still pin the DLL"
    );
    drop(factory);
    assert_eq!(unsafe { can_unload() }, S_OK, "all COM objects released");

    // QueryInterface through a raw IUnknown must keep the factory alive too.
    let mut ppv2 = std::ptr::null_mut();
    assert_eq!(
        unsafe { get_class(&clsid, &IClassFactory::IID, &mut ppv2) },
        S_OK
    );
    let factory = unsafe { IClassFactory::from_raw(ppv2) };
    let unk: IUnknown = factory.cast().unwrap();
    drop(factory);
    assert_eq!(unsafe { can_unload() }, S_FALSE);
    drop(unk);
    assert_eq!(unsafe { can_unload() }, S_OK);

    unsafe {
        let _ = FreeLibrary(hmodule);
    }
}
