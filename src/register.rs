// COM Registration and unregistration logic for None IME

#[cfg(windows)]
mod win32_register {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Registry::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
    use windows::Win32::UI::TextServices::*;
    use windows_core::{w, Interface, PCWSTR, GUID};

    pub const CLSID_NONE_IME: GUID = GUID::from_u128(0xd2291a80_84d8_4641_9ab2_bdd1472c846b);
    pub const GUID_PROFILE_NONE_IME: GUID = GUID::from_u128(0x83955c0e_2c09_47a5_bcf3_f2b98e11ee8b);

    pub const LANG_TRADITIONAL_CHINESE: u16 = 0x0404;

    /// # Safety
    /// Writes COM/TSF registration entries to HKEY_CLASSES_ROOT and calls COM
    /// registration APIs. Caller should be running regsvr32 or hold equivalent rights.
    pub unsafe fn register_server(module_path: &Path) -> Result<(), windows_core::Error> {
        let clsid_str = format!("{{{:?}}}", CLSID_NONE_IME);
        let subkey = format!("CLSID\\{}\\InprocServer32", clsid_str);

        // Register InprocServer32 in HKEY_CLASSES_ROOT
        let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();

        RegCreateKeyW(HKEY_CLASSES_ROOT, PCWSTR(subkey_wide.as_ptr()), &mut hkey).ok()?;

        let mut path_wide: Vec<u16> = module_path.as_os_str().encode_wide().collect();
        path_wide.push(0);

        let set_default = RegSetValueExW(
            hkey,
            PCWSTR::null(),
            Some(0),
            REG_SZ,
            Some(std::slice::from_raw_parts(
                path_wide.as_ptr() as *const u8,
                path_wide.len() * 2,
            )),
        );

        let threading_model: Vec<u16> = "Apartment".encode_utf16().chain(std::iter::once(0)).collect();
        let set_threading = RegSetValueExW(
            hkey,
            w!("ThreadingModel"),
            Some(0),
            REG_SZ,
            Some(std::slice::from_raw_parts(
                threading_model.as_ptr() as *const u8,
                threading_model.len() * 2,
            )),
        );

        let _ = RegCloseKey(hkey);

        set_default.ok()?;
        set_threading.ok()?;

        // Register TSF Profile
        let profiles: ITfInputProcessorProfiles =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
        profiles.Register(&CLSID_NONE_IME)?;

        let profile_mgr: ITfInputProcessorProfileMgr = profiles.cast()?;
        let name: Vec<u16> = "None IME (Traditional Chinese)".encode_utf16().collect();
        let icon_file: Vec<u16> = module_path.as_os_str().encode_wide().collect();
        profile_mgr.RegisterProfile(
            &CLSID_NONE_IME,
            LANG_TRADITIONAL_CHINESE,
            &GUID_PROFILE_NONE_IME,
            &name,
            &icon_file,
            0,
            HKL::default(),
            0,
            true,
            0,
        )?;

        // Register only categories the TIP actually implements/supports.
        let category_mgr: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        category_mgr.RegisterCategory(&CLSID_NONE_IME, &GUID_TFCAT_TIP_KEYBOARD, &CLSID_NONE_IME)?;
        category_mgr.RegisterCategory(
            &CLSID_NONE_IME,
            &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
            &CLSID_NONE_IME,
        )?;
        category_mgr.RegisterCategory(
            &CLSID_NONE_IME,
            &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
            &CLSID_NONE_IME,
        )?;

        Ok(())
    }

    /// # Safety
    /// Removes COM/TSF registration entries for None IME from HKEY_CLASSES_ROOT and
    /// calls COM unregistration APIs.
    pub unsafe fn unregister_server() -> Result<(), windows_core::Error> {
        let mut first_error: Option<windows_core::Error> = None;
        let mut record = |result: windows_core::Result<()>| {
            if let Err(e) = result {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        };

        // Unregister categories
        match CoCreateInstance::<_, ITfCategoryMgr>(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) {
            Ok(category_mgr) => {
                record(category_mgr.UnregisterCategory(
                    &CLSID_NONE_IME,
                    &GUID_TFCAT_TIP_KEYBOARD,
                    &CLSID_NONE_IME,
                ));
                record(category_mgr.UnregisterCategory(
                    &CLSID_NONE_IME,
                    &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
                    &CLSID_NONE_IME,
                ));
                record(category_mgr.UnregisterCategory(
                    &CLSID_NONE_IME,
                    &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
                    &CLSID_NONE_IME,
                ));
            }
            Err(e) => record(Err(e)),
        }

        // Unregister profile
        match CoCreateInstance::<_, ITfInputProcessorProfiles>(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(profiles) => {
                match profiles.cast::<ITfInputProcessorProfileMgr>() {
                    Ok(profile_mgr) => record(profile_mgr.UnregisterProfile(
                        &CLSID_NONE_IME,
                        LANG_TRADITIONAL_CHINESE,
                        &GUID_PROFILE_NONE_IME,
                        0,
                    )),
                    Err(e) => record(Err(e)),
                }
                record(profiles.Unregister(&CLSID_NONE_IME));
            }
            Err(e) => record(Err(e)),
        }

        // Remove registry keys
        let clsid_str = format!("{{{:?}}}", CLSID_NONE_IME);
        let key_inproc = format!("CLSID\\{}\\InprocServer32", clsid_str);
        let key_clsid = format!("CLSID\\{}", clsid_str);

        let wide_inproc: Vec<u16> = key_inproc.encode_utf16().chain(std::iter::once(0)).collect();
        let wide_clsid: Vec<u16> = key_clsid.encode_utf16().chain(std::iter::once(0)).collect();

        for key in [&wide_inproc, &wide_clsid] {
            let res = RegDeleteKeyW(HKEY_CLASSES_ROOT, PCWSTR(key.as_ptr()));
            if res != ERROR_SUCCESS && res != ERROR_FILE_NOT_FOUND {
                record(res.ok());
            }
        }

        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(windows)]
pub use win32_register::*;
