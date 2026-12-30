// Windows taskbar Input Indicator mode icon (TSF language bar item)
//
// Implements ITfLangBarItemButton with GUID_LBI_INPUTMODE so the Windows 11
// Input Indicator displays the current IME mode icon (中 / 英) and lets the
// user click it to switch modes.

#[cfg(windows)]
mod win32_lang_bar {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use windows::core::{implement, Interface, Ref, Result, BOOL, BSTR, GUID, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{E_INVALIDARG, POINT, RECT};
    use windows::Win32::UI::TextServices::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, HICON as WINDOWS_HICON, IMAGE_FLAGS, IMAGE_ICON, SM_CXSMICON,
        SM_CYSMICON,
    };

    use crate::composition::CompositionEngine;
    use crate::register::CLSID_NONE_IME;

    // Resource IDs from include/resource.h (ImeModeOn.ico / ImeModeOff.ico).
    const IDI_IME_MODE_ON: u16 = 21; // 中
    const IDI_IME_MODE_OFF: u16 = 22; // 英

    pub type SinkSlot = Rc<RefCell<Option<ITfLangBarItemSink>>>;

    // Standard COM connection-point errors (not exposed by the windows crate).
    const CONNECT_E_ADVISELIMIT: HRESULT = HRESULT(0x80040201u32 as i32);
    const CONNECT_E_NOCONNECTION: HRESULT = HRESULT(0x80040200u32 as i32);

    #[implement(ITfLangBarItemButton, ITfSource)]
    pub struct LangBarButton {
        engine: Rc<RefCell<CompositionEngine>>,
        sink_slot: SinkSlot,
        cookie: Cell<u32>,
    }

    impl LangBarButton {
        pub fn new(engine: Rc<RefCell<CompositionEngine>>, sink_slot: SinkSlot) -> Self {
            Self {
                engine,
                sink_slot,
                cookie: Cell::new(0),
            }
        }
    }

    pub fn notify_mode_changed(sink_slot: &SinkSlot) {
        // Clone the sink out of the cell before calling into TSF so a re-entrant
        // AdviseSink/UnadviseSink during OnUpdate cannot cause a RefCell panic.
        let sink = sink_slot.borrow().clone();
        if let Some(sink) = sink {
            let flags = TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_STATUS;
            unsafe {
                let _ = sink.OnUpdate(flags);
            }
        }
    }

    impl ITfLangBarItem_Impl for LangBarButton_Impl {
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> Result<()> {
            if pinfo.is_null() {
                return Err(windows_core::Error::from_hresult(E_INVALIDARG));
            }
            let mut sz_description = [0u16; 32];
            let desc: Vec<u16> = "None IME".encode_utf16().collect();
            let max_len = sz_description.len().saturating_sub(1);
            for (slot, unit) in sz_description.iter_mut().take(max_len).zip(desc) {
                *slot = unit;
            }
            let info = TF_LANGBARITEMINFO {
                clsidService: CLSID_NONE_IME,
                guidItem: GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON
                    | TF_LBI_STYLE_SHOWNINTRAY
                    | TF_LBI_STYLE_TEXTCOLORICON,
                ulSort: 0,
                szDescription: sz_description,
            };
            unsafe {
                *pinfo = info;
            }
            Ok(())
        }

        fn GetStatus(&self) -> Result<u32> {
            Ok(0)
        }

        fn Show(&self, _fshow: BOOL) -> Result<()> {
            Ok(())
        }

        fn GetTooltipString(&self) -> Result<BSTR> {
            let chinese = self.engine.borrow().ime_mode_chinese;
            Ok(BSTR::from(if chinese {
                "None IME — 中文"
            } else {
                "None IME — English"
            }))
        }
    }

    impl ITfLangBarItemButton_Impl for LangBarButton_Impl {
        // TSF invokes language-bar callbacks on the TIP thread, which is also where
        // the thread-local ACTIVE_SERVICE is registered in ActivateEx.
        fn OnClick(&self, click: TfLBIClick, _pt: &POINT, _prcarea: *const RECT) -> Result<()> {
            if click == TF_LBI_CLK_LEFT {
                crate::tsf::toggle_mode_from_lang_bar(&self.engine, &self.sink_slot);
            }
            Ok(())
        }

        fn InitMenu(&self, _pmenu: Ref<'_, ITfMenu>) -> Result<()> {
            Ok(())
        }

        fn OnMenuSelect(&self, _wid: u32) -> Result<()> {
            Ok(())
        }

        fn GetIcon(&self) -> Result<WINDOWS_HICON> {
            let resource_id = if self.engine.borrow().ime_mode_chinese {
                IDI_IME_MODE_ON
            } else {
                IDI_IME_MODE_OFF
            };
            unsafe {
                let size = GetSystemMetrics(SM_CXSMICON).max(16);
                let height = GetSystemMetrics(SM_CYSMICON).max(16);
                let handle = LoadImageW(
                    Some(crate::dll_instance()),
                    PCWSTR(resource_id as usize as *const u16),
                    IMAGE_ICON,
                    size,
                    height,
                    IMAGE_FLAGS(0),
                )?;
                Ok(WINDOWS_HICON(handle.0))
            }
        }

        fn GetText(&self) -> Result<BSTR> {
            let chinese = self.engine.borrow().ime_mode_chinese;
            Ok(BSTR::from(if chinese { "中" } else { "英" }))
        }
    }

    impl ITfSource_Impl for LangBarButton_Impl {
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn AdviseSink(
            &self,
            riid: *const GUID,
            punk: Ref<'_, windows_core::IUnknown>,
        ) -> Result<u32> {
            if riid.is_null() {
                return Err(windows_core::Error::from_hresult(E_INVALIDARG));
            }
            unsafe {
                if *riid != ITfLangBarItemSink::IID {
                    return Err(windows_core::Error::from_hresult(E_INVALIDARG));
                }
            }
            let sink: ITfLangBarItemSink = punk.ok()?.cast()?;
            let mut slot = self.sink_slot.borrow_mut();
            if slot.is_some() {
                return Err(windows_core::Error::from_hresult(CONNECT_E_ADVISELIMIT));
            }
            *slot = Some(sink);
            drop(slot);
            let cookie = self.cookie.get().wrapping_add(1).max(1);
            self.cookie.set(cookie);
            Ok(cookie)
        }

        fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
            if dwcookie == 0 || dwcookie != self.cookie.get() {
                return Err(windows_core::Error::from_hresult(CONNECT_E_NOCONNECTION));
            }
            let mut slot = self.sink_slot.borrow_mut();
            if slot.take().is_none() {
                return Err(windows_core::Error::from_hresult(CONNECT_E_NOCONNECTION));
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win32_lang_bar::*;
