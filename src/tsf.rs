// Windows Text Services Framework (TSF) COM interfaces implementation

#[cfg(windows)]
mod win32_tsf {
    use std::cell::{Cell, RefCell};
    use std::mem::ManuallyDrop;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicI32, Ordering};
    use windows::Win32::Foundation::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
    use windows::Win32::System::Variant::{VARIANT, VT_I4};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetFocus, GetKeyboardLayout, GetKeyboardState, GetKeyState, MapVirtualKeyW, ToUnicodeEx,
        VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, MAPVK_VK_TO_VSC,
    };
    use windows::Win32::UI::TextServices::*;
    use windows_core::{implement, Interface, IUnknownImpl, PCWSTR, Ref, Result, BOOL, GUID};

    use crate::candidate_window::CandidateWindow;
    use crate::composition::{CompositionEngine, CompositionResult};
    use crate::key_handler::{classify_key, KeyAction, MAX_COMPOSITION_LEN};
    use crate::lang_bar::{notify_mode_changed, LangBarButton, SinkSlot};

    pub static DLL_REF_COUNT: AtomicI32 = AtomicI32::new(0);

    pub const GUID_PRESERVED_KEY_IME_MODE: GUID = GUID::from_u128(0x4b62b54b_f828_43b5_9095_a96df9cbdf38);
    // Shift key-up preserved key. Only documented TF_MOD_* flags are used here.
    pub const TF_MOD_ON_KEYUP_SHIFT_ONLY: u32 = TF_MOD_ON_KEYUP;

    struct ActiveService {
        client_id: u32,
        thread_mgr: ITfThreadMgr,
        engine: Rc<RefCell<CompositionEngine>>,
        composition: Rc<RefCell<Option<ITfComposition>>>,
        text_processor: ITfTextInputProcessor,
        lang_bar_sink: SinkSlot,
    }

    thread_local! {
        static ACTIVE_SERVICE: RefCell<Option<ActiveService>> = const { RefCell::new(None) };
    }

    pub fn get_active_composition_engine() -> Option<CompositionEngine> {
        ACTIVE_SERVICE.with(|cell| cell.borrow().as_ref().map(|s| s.engine.borrow().clone()))
    }

    pub fn select_active_candidate(idx: usize) {
        let service = ACTIVE_SERVICE.with(|c| {
            c.borrow().as_ref().map(|s| {
                (
                    s.client_id,
                    s.thread_mgr.clone(),
                    s.engine.clone(),
                    s.composition.clone(),
                    s.text_processor.clone(),
                )
            })
        });

        if let Some((tid, tm, engine_rc, comp_rc, processor)) = service {
            let mut engine = engine_rc.borrow_mut();
            let actual_idx = engine.current_page * crate::composition::PAGE_SIZE + idx;
            if actual_idx >= engine.candidates.len() {
                return;
            }
            let text = engine.candidates[actual_idx].value.clone();
            let snapshot = engine.clone();
            engine.clear();
            drop(engine);

            let mut committed = false;
            unsafe {
                if let Ok(doc_mgr) = tm.GetFocus() {
                    if let Ok(context) = doc_mgr.GetTop() {
                        let session = EditSession::new_commit(
                            text,
                            context.clone(),
                            processor,
                            comp_rc.clone(),
                        );
                        let ok = session.ok.clone();
                        let edit_session: ITfEditSession = session.into();
                        let request = context.RequestEditSession(
                            tid,
                            &edit_session,
                            TF_ES_SYNC | TF_ES_READWRITE,
                        );
                        if matches!(request, Ok(hr) if hr.is_ok()) && ok.get() {
                            committed = true;
                        }
                    }
                }
            }

            if committed {
                *comp_rc.borrow_mut() = None;
                CandidateWindow::hide();
            } else {
                // Commit failed: restore the candidate list so the user can retry.
                *engine_rc.borrow_mut() = snapshot;
            }
        }
    }

    /// Write a diagnostic message to the debugger output when one is attached.
    fn debug_log(msg: &str) {
        let wide: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            OutputDebugStringW(PCWSTR(wide.as_ptr()));
        }
    }

    /// Publish the current input mode in the TSF conversion-mode compartment.
    /// Returns false if the compartment could not be updated.
    fn update_conversion_compartment(tm: &ITfThreadMgr, tid: u32, chinese: bool) -> bool {
        unsafe {
            let mgr = match tm.cast::<ITfCompartmentMgr>() {
                Ok(mgr) => mgr,
                Err(e) => {
                    debug_log(&format!("NoneIME: ITfCompartmentMgr unavailable: {e}"));
                    return false;
                }
            };
            let compartment =
                match mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) {
                    Ok(compartment) => compartment,
                    Err(e) => {
                        debug_log(&format!("NoneIME: GetCompartment(conversion) failed: {e}"));
                        return false;
                    }
                };
            let mut variant = VARIANT::default();
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = if chinese {
                TF_CONVERSIONMODE_NATIVE as i32
            } else {
                TF_CONVERSIONMODE_ALPHANUMERIC as i32
            };
            match compartment.SetValue(tid, &variant) {
                Ok(()) => true,
                Err(e) => {
                    debug_log(&format!("NoneIME: SetValue(conversion) failed: {e}"));
                    false
                }
            }
        }
    }

    /// Shared mode-toggle path used by the Shift preserved key and the
    /// taskbar Input Indicator icon click. Returns true when the mode changed.
    #[allow(clippy::too_many_arguments)]
    fn toggle_mode_core(
        context: Option<ITfContext>,
        tid: u32,
        tm: &ITfThreadMgr,
        engine: &Rc<RefCell<CompositionEngine>>,
        composition: &Rc<RefCell<Option<ITfComposition>>>,
        processor: &ITfTextInputProcessor,
        sink_slot: &SinkSlot,
    ) -> bool {
        let previous = engine.borrow().clone();
        let chinese = {
            let mut e = engine.borrow_mut();
            e.ime_mode_chinese = !e.ime_mode_chinese;
            e.clear();
            e.ime_mode_chinese
        };

        let context = context.or_else(|| unsafe {
            tm.GetFocus().ok().and_then(|dm| dm.GetTop().ok())
        });

        // End any active TSF composition so no stale preedit remains in the document.
        if let Some(ctx) = context {
            if composition.borrow().is_some() {
                let session = EditSession::new_commit(
                    String::new(),
                    ctx.clone(),
                    processor.clone(),
                    composition.clone(),
                );
                let ok = session.ok.clone();
                let edit_session: ITfEditSession = session.into();
                let requested = unsafe {
                    ctx.RequestEditSession(
                        tid,
                        &edit_session,
                        TF_ES_SYNC | TF_ES_READWRITE,
                    )
                };
                let cleared = matches!(requested, Ok(hr) if hr.is_ok()) && ok.get();
                if cleared {
                    *composition.borrow_mut() = None;
                } else {
                    // Keep the engine and document preedit consistent if cleanup failed.
                    debug_log("NoneIME: failed to end composition during mode toggle; rolling back");
                    *engine.borrow_mut() = previous;
                    return false;
                }
            }
        }

        CandidateWindow::hide();
        // The taskbar icon reflects engine state; compartment sync is best-effort.
        let _ = update_conversion_compartment(tm, tid, chinese);
        notify_mode_changed(sink_slot);
        true
    }

    /// Toggle mode from the taskbar Input Indicator mode icon click.
    pub fn toggle_mode_from_lang_bar(
        engine: &Rc<RefCell<CompositionEngine>>,
        sink_slot: &SinkSlot,
    ) {
        let service = ACTIVE_SERVICE.with(|c| {
            c.borrow().as_ref().map(|s| {
                (
                    s.client_id,
                    s.thread_mgr.clone(),
                    s.engine.clone(),
                    s.composition.clone(),
                    s.text_processor.clone(),
                    s.lang_bar_sink.clone(),
                )
            })
        });

        if let Some((tid, tm, engine_rc, comp_rc, processor, sink)) = service {
            if Rc::ptr_eq(&engine_rc, engine) {
                let _ = toggle_mode_core(
                    None,
                    tid,
                    &tm,
                    &engine_rc,
                    &comp_rc,
                    &processor,
                    &sink,
                );
                return;
            }
        }

        // No active service: still toggle the shared engine and refresh the icon.
        {
            let mut e = engine.borrow_mut();
            e.ime_mode_chinese = !e.ime_mode_chinese;
            e.clear();
        }
        CandidateWindow::hide();
        notify_mode_changed(sink_slot);
    }

    /// Move to the previous/next candidate page from the candidate window pager.
    pub fn page_active_candidates(delta: i32) {
        let engine_rc = ACTIVE_SERVICE.with(|c| c.borrow().as_ref().map(|s| s.engine.clone()));
        if let Some(engine_rc) = engine_rc {
            let mut engine = engine_rc.borrow_mut();
            if !engine.has_candidates() {
                return;
            }
            let changed = if delta < 0 {
                engine.select_prev_page()
            } else {
                engine.select_next_page()
            };
            if changed {
                CandidateWindow::update_and_show(&engine);
            }
        }
    }

    fn is_key_down(vk: u16) -> bool {
        unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
    }

    /// Translate a virtual key to the character produced by the active keyboard layout.
    /// Uses ToUnicodeEx with the "do not change keyboard state" flag so dead-key state
    /// is left untouched.
    fn produced_char(vk: u32, lparam: LPARAM) -> Option<char> {
        if vk == 0 || vk > 0xFE {
            return None;
        }
        let scan = {
            let from_lparam = ((lparam.0 >> 16) & 0xFF) as u32;
            if from_lparam != 0 {
                from_lparam
            } else {
                unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) }
            }
        };
        let mut state = [0u8; 256];
        unsafe {
            GetKeyboardState(&mut state).ok()?;
        }
        let hkl = unsafe { GetKeyboardLayout(0) };
        let mut buf = [0u16; 8];
        // 0x2: do not modify the keyboard state
        let count = unsafe { ToUnicodeEx(vk, scan, &state, &mut buf, 0x2, Some(hkl)) };
        if count > 0 {
            char::from_u32(buf[0] as u32)
        } else {
            None
        }
    }

    fn key_modifiers() -> (bool, bool, bool) {
        (
            is_key_down(VK_CONTROL.0),
            is_key_down(VK_MENU.0),
            is_key_down(VK_SHIFT.0),
        )
    }

    /// The action OnKeyDown would take for the current engine state, without mutating it.
    fn effective_action(
        engine: &CompositionEngine,
        vk: u32,
        ch: char,
        ctrl_down: bool,
        alt_down: bool,
        shift_down: bool,
    ) -> KeyAction {
        if !engine.ime_mode_chinese {
            return KeyAction::None;
        }
        let action = classify_key(
            vk,
            ch,
            ctrl_down,
            alt_down,
            shift_down,
            engine.is_composing(),
            engine.has_candidates(),
        );
        match action {
            KeyAction::AddChar(_) if engine.composition_buffer.len() >= MAX_COMPOSITION_LEN => {
                KeyAction::EatOnly
            }
            other => other,
        }
    }

    #[implement(
        ITfTextInputProcessor,
        ITfTextInputProcessorEx,
        ITfThreadMgrEventSink,
        ITfKeyEventSink,
        ITfCompositionSink
    )]
    pub struct NoneIME {
        client_id: RefCell<u32>,
        thread_mgr: RefCell<Option<ITfThreadMgr>>,
        pub engine: Rc<RefCell<CompositionEngine>>,
        pub composition: Rc<RefCell<Option<ITfComposition>>>,
        shift_chord: Cell<bool>,
        lang_bar_item: RefCell<Option<ITfLangBarItem>>,
        lang_bar_sink: SinkSlot,
    }

    impl NoneIME {
        pub fn new() -> Self {
            DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
            Self {
                client_id: RefCell::new(0),
                thread_mgr: RefCell::new(None),
                engine: Rc::new(RefCell::new(CompositionEngine::new())),
                composition: Rc::new(RefCell::new(None)),
                shift_chord: Cell::new(false),
                lang_bar_item: RefCell::new(None),
                lang_bar_sink: Rc::new(RefCell::new(None)),
            }
        }
    }

    impl Default for NoneIME {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for NoneIME {
        fn drop(&mut self) {
            DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl ITfTextInputProcessor_Impl for NoneIME_Impl {
        fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
            self.ActivateEx(ptim, tid, 0)
        }

        fn Deactivate(&self) -> Result<()> {
            // Remove the taskbar Input Indicator mode icon item.
            let lang_item = self.lang_bar_item.borrow_mut().take();
            if let (Some(tm), Some(item)) = (self.thread_mgr.borrow().clone(), lang_item) {
                if let Ok(mgr) = tm.cast::<ITfLangBarItemMgr>() {
                    unsafe {
                        let _ = mgr.RemoveItem(&item);
                    }
                }
            }
            if let Ok(mut sink) = self.lang_bar_sink.try_borrow_mut() {
                *sink = None;
            }

            if let Some(ref tm) = *self.thread_mgr.borrow() {
                if let Ok(key_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                    let tid = *self.client_id.borrow();
                    unsafe {
                        let _ = key_mgr.UnadviseKeyEventSink(tid);
                        let preserved = TF_PRESERVEDKEY {
                            uVKey: VK_SHIFT.0 as u32,
                            uModifiers: TF_MOD_ON_KEYUP_SHIFT_ONLY,
                        };
                        let _ = key_mgr.UnpreserveKey(&GUID_PRESERVED_KEY_IME_MODE, &preserved);
                    }
                }
            }

            CandidateWindow::hide();
            *self.composition.borrow_mut() = None;
            *self.thread_mgr.borrow_mut() = None;
            *self.client_id.borrow_mut() = 0;
            self.shift_chord.set(false);
            self.engine.borrow_mut().clear();

            ACTIVE_SERVICE.with(|cell| {
                *cell.borrow_mut() = None;
            });

            Ok(())
        }
    }

    impl ITfTextInputProcessorEx_Impl for NoneIME_Impl {
        fn ActivateEx(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32, _flags: u32) -> Result<()> {
            // Deferred from DllMain so file/registry/Win32 initialization happens
            // on a normal TSF thread, not under the loader lock.
            crate::ensure_initialized();

            *self.client_id.borrow_mut() = tid;
            let tm = ptim.ok()?;
            *self.thread_mgr.borrow_mut() = Some(tm.clone());
            self.shift_chord.set(false);

            // Advise key event sink
            if let Ok(key_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                unsafe {
                    let sink: ITfKeyEventSink = self.to_interface();
                    key_mgr.AdviseKeyEventSink(tid, &sink, true)?;

                    // Register Shift key as PreservedKey to toggle IME Mode.
                    // Failure here only disables the Shift toggle, so activation continues.
                    let preserved = TF_PRESERVEDKEY {
                        uVKey: VK_SHIFT.0 as u32,
                        uModifiers: TF_MOD_ON_KEYUP_SHIFT_ONLY,
                    };
                    let desc: Vec<u16> = "Chinese/English input (Shift)".encode_utf16().collect();
                    let _ = key_mgr.PreserveKey(tid, &GUID_PRESERVED_KEY_IME_MODE, &preserved, &desc);
                }
            }

            // Sync shared service pointer with thread local before exposing any
            // language-bar callbacks that depend on it.
            ACTIVE_SERVICE.with(|cell| {
                *cell.borrow_mut() = Some(ActiveService {
                    client_id: tid,
                    thread_mgr: tm.clone(),
                    engine: self.engine.clone(),
                    composition: self.composition.clone(),
                    text_processor: self.to_interface(),
                    lang_bar_sink: self.lang_bar_sink.clone(),
                });
            });

            // Register the taskbar Input Indicator mode icon (中 / 英).
            self.setup_lang_bar(tm);

            // Publish the current conversion mode so apps and the input indicator
            // can query Chinese vs English mode.
            let _ = update_conversion_compartment(tm, tid, self.engine.borrow().ime_mode_chinese);

            Ok(())
        }
    }

    impl ITfThreadMgrEventSink_Impl for NoneIME_Impl {
        fn OnInitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
            Ok(())
        }
        fn OnUninitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> Result<()> {
            Ok(())
        }
        fn OnSetFocus(
            &self,
            _pdimfocus: Ref<'_, ITfDocumentMgr>,
            _pdimprevfocus: Ref<'_, ITfDocumentMgr>,
        ) -> Result<()> {
            Ok(())
        }
        fn OnPushContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Ok(())
        }
        fn OnPopContext(&self, _pic: Ref<'_, ITfContext>) -> Result<()> {
            Ok(())
        }
    }

    impl ITfKeyEventSink_Impl for NoneIME_Impl {
        fn OnSetFocus(&self, _fforeground: BOOL) -> Result<()> {
            Ok(())
        }

        fn OnTestKeyDown(
            &self,
            _pic: Ref<'_, ITfContext>,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> Result<BOOL> {
            let vk = wparam.0 as u32;
            if is_key_down(VK_LWIN.0) || is_key_down(VK_RWIN.0) {
                return Ok(BOOL(0));
            }
            let (ctrl_down, alt_down, shift_down) = key_modifiers();
            let ch = produced_char(vk, lparam).unwrap_or('\0');
            let engine = self.engine.borrow();
            let action =
                effective_action(&engine, vk, ch, ctrl_down, alt_down, shift_down);
            Ok(BOOL((action != KeyAction::None) as i32))
        }

        fn OnKeyDown(
            &self,
            pic: Ref<'_, ITfContext>,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> Result<BOOL> {
            let context = pic.ok()?;
            let vk = wparam.0 as u32;

            // Track whether Shift was used as a modifier (Shift+letter, Shift+digit, ...)
            // so releasing it afterwards does not toggle the IME mode.
            if vk == VK_SHIFT.0 as u32 {
                self.shift_chord.set(false);
            } else if is_key_down(VK_SHIFT.0) {
                self.shift_chord.set(true);
            }

            // Windows-key shortcuts always belong to the shell/application.
            if is_key_down(VK_LWIN.0) || is_key_down(VK_RWIN.0) {
                return Ok(BOOL(0));
            }

            let (ctrl_down, alt_down, shift_down) = key_modifiers();
            let ch = produced_char(vk, lparam).unwrap_or('\0');

            let (result, snapshot) = {
                let mut engine = self.engine.borrow_mut();
                let snapshot = engine.clone();
                let result = engine.on_key_down(vk, ch, ctrl_down, alt_down, shift_down);
                (result, snapshot)
            };

            match result {
                CompositionResult::DoNothing => Ok(BOOL(0)),
                CompositionResult::Eaten => Ok(BOOL(1)),
                CompositionResult::UpdateUI => {
                    if self.update_composition_ui(context).is_ok() {
                        Ok(BOOL(1))
                    } else {
                        // The edit session was rejected; roll the engine back so state
                        // and document stay consistent instead of silently losing input.
                        *self.engine.borrow_mut() = snapshot;
                        Ok(BOOL(0))
                    }
                }
                CompositionResult::CommitText(text) => {
                    if self.commit_text(context, &text).is_ok() {
                        Ok(BOOL(1))
                    } else {
                        *self.engine.borrow_mut() = snapshot;
                        Ok(BOOL(0))
                    }
                }
            }
        }

        fn OnTestKeyUp(&self, _pic: Ref<'_, ITfContext>, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
            Ok(BOOL(0))
        }

        fn OnKeyUp(&self, _pic: Ref<'_, ITfContext>, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
            Ok(BOOL(0))
        }

        fn OnPreservedKey(&self, pic: Ref<'_, ITfContext>, _rguid: *const GUID) -> Result<BOOL> {
            // If Shift was used as a modifier since it went down, this key-up is part
            // of a chord (Shift+A, Shift+1, ...) and must not toggle the IME mode.
            if self.shift_chord.replace(false) {
                return Ok(BOOL(0));
            }

            // Only consume the key when the mode actually changed; if ending the
            // composition failed the toggle is rolled back.
            let context = pic.ok().ok().cloned();
            Ok(BOOL(self.toggle_mode(context) as i32))
        }
    }

    impl ITfCompositionSink_Impl for NoneIME_Impl {
        fn OnCompositionTerminated(
            &self,
            _ecwrite: u32,
            _pcomposition: Ref<'_, ITfComposition>,
        ) -> Result<()> {
            *self.composition.borrow_mut() = None;
            self.engine.borrow_mut().clear();
            CandidateWindow::hide();
            Ok(())
        }
    }

    impl NoneIME_Impl {
        fn setup_lang_bar(&self, tm: &ITfThreadMgr) {
            if self.lang_bar_item.borrow().is_some() {
                return;
            }
            let Ok(mgr) = tm.cast::<ITfLangBarItemMgr>() else {
                return;
            };
            let button: ITfLangBarItemButton =
                LangBarButton::new(self.engine.clone(), self.lang_bar_sink.clone()).into();
            let Ok(lang_item) = button.cast::<ITfLangBarItem>() else {
                return;
            };
            unsafe {
                if mgr.AddItem(&lang_item).is_ok() {
                    let _ = lang_item.Show(true);
                    *self.lang_bar_item.borrow_mut() = Some(lang_item);
                }
            }
        }

        /// Toggle Chinese/English mode and update all related UI/state.
        fn toggle_mode(&self, context: Option<ITfContext>) -> bool {
            let tid = *self.client_id.borrow();
            if let Some(tm) = self.thread_mgr.borrow().as_ref() {
                return toggle_mode_core(
                    context,
                    tid,
                    tm,
                    &self.engine,
                    &self.composition,
                    &self.to_interface(),
                    &self.lang_bar_sink,
                );
            }
            false
        }

        fn update_composition_ui(&self, context: &ITfContext) -> Result<()> {
            let (is_composing, display, composition_present) = {
                let engine = self.engine.borrow();
                (
                    engine.is_composing(),
                    engine.composition_buffer_display(),
                    self.composition.borrow().is_some(),
                )
            };
            let tid = *self.client_id.borrow();

            if is_composing {
                let session = EditSession::new_composition(
                    display,
                    context.clone(),
                    self.to_interface(),
                    self.composition.clone(),
                );
                let ok = session.ok.clone();
                let edit_session: ITfEditSession = session.into();
                unsafe {
                    context.RequestEditSession(tid, &edit_session, TF_ES_SYNC | TF_ES_READWRITE)?.ok()?;
                }
                if !ok.get() {
                    return Err(windows_core::Error::from_hresult(E_FAIL));
                }

                let engine = self.engine.borrow();
                CandidateWindow::update_and_show(&engine);
            } else {
                // Not composing: terminate/clear any active TSF composition
                if composition_present {
                    let session = EditSession::new_commit(
                        String::new(),
                        context.clone(),
                        self.to_interface(),
                        self.composition.clone(),
                    );
                    let ok = session.ok.clone();
                    let edit_session: ITfEditSession = session.into();
                    unsafe {
                        context.RequestEditSession(tid, &edit_session, TF_ES_SYNC | TF_ES_READWRITE)?.ok()?;
                    }
                    if !ok.get() {
                        return Err(windows_core::Error::from_hresult(E_FAIL));
                    }
                    *self.composition.borrow_mut() = None;
                }
                CandidateWindow::hide();
            }
            Ok(())
        }

        pub fn commit_text(&self, context: &ITfContext, text: &str) -> Result<()> {
            let tid = *self.client_id.borrow();
            let session = EditSession::new_commit(
                text.to_string(),
                context.clone(),
                self.to_interface(),
                self.composition.clone(),
            );
            let ok = session.ok.clone();
            let edit_session: ITfEditSession = session.into();
            unsafe {
                context.RequestEditSession(tid, &edit_session, TF_ES_SYNC | TF_ES_READWRITE)?.ok()?;
            }
            if !ok.get() {
                return Err(windows_core::Error::from_hresult(E_FAIL));
            }
            *self.composition.borrow_mut() = None;
            CandidateWindow::hide();
            Ok(())
        }
    }

    #[implement(ITfEditSession)]
    pub struct EditSession {
        pub text: String,
        pub is_commit: bool,
        pub context: ITfContext,
        pub text_service: ITfTextInputProcessor,
        pub composition: Rc<RefCell<Option<ITfComposition>>>,
        pub ok: Rc<Cell<bool>>,
    }

    impl EditSession {
        pub fn new_composition(
            text: String,
            context: ITfContext,
            text_service: ITfTextInputProcessor,
            composition: Rc<RefCell<Option<ITfComposition>>>,
        ) -> Self {
            Self {
                text,
                is_commit: false,
                context,
                text_service,
                composition,
                ok: Rc::new(Cell::new(false)),
            }
        }

        pub fn new_commit(
            text: String,
            context: ITfContext,
            text_service: ITfTextInputProcessor,
            composition: Rc<RefCell<Option<ITfComposition>>>,
        ) -> Self {
            Self {
                text,
                is_commit: true,
                context,
                text_service,
                composition,
                ok: Rc::new(Cell::new(false)),
            }
        }
    }

    unsafe fn update_target_from_selection(context: &ITfContext, ec: u32, range: &ITfRange) {
        if let Ok(view) = context.GetActiveView() {
            // Per Microsoft TSF IME requirements, the candidate window must be owned
            // by the document window (GetWnd), falling back to the focused window.
            let owner = view
                .GetWnd()
                .ok()
                .filter(|h| !h.0.is_null())
                .unwrap_or_else(|| GetFocus());
            let mut rc = RECT::default();
            let mut clipped = BOOL(0);
            let hr = view.GetTextExt(ec, range, &mut rc, &mut clipped);
            if hr.is_ok() {
                // Some hosts (e.g. Win11 XAML islands such as the File Explorer
                // address bar) report clipped=TRUE with a usable caret rect. Do not
                // hide the candidate window for that; show it at the returned rect
                // (clamped to the monitor work area later).
                CandidateWindow::set_target_position(rc.left, rc.top, rc.bottom, owner.0);
            }
        }
    }

    impl ITfEditSession_Impl for EditSession_Impl {
        fn DoEditSession(&self, ec: u32) -> Result<()> {
            let result: Result<()> = (|| {
                let text_wide: Vec<u16> = self.text.encode_utf16().collect();
                unsafe {
                    let active_comp = self.composition.borrow().clone();

                    if let Some(comp) = active_comp {
                        let range = comp.GetRange()?;
                        range.SetText(ec, 0, &text_wide)?;

                        if !self.is_commit {
                            // Update selection caret to end of composition range
                            let selection_range = range.Clone()?;
                            selection_range.Collapse(ec, TF_ANCHOR_END)?;
                            let tf_sel = TF_SELECTION {
                                range: ManuallyDrop::new(Some(selection_range.clone())),
                                style: TF_SELECTIONSTYLE {
                                    ase: TF_AE_NONE,
                                    fInterimChar: BOOL(0),
                                },
                            };
                            self.context.SetSelection(ec, &[tf_sel])?;

                            // Query caret position for candidate window
                            update_target_from_selection(&self.context, ec, &selection_range);
                        } else {
                            comp.EndComposition(ec)?;
                            *self.composition.borrow_mut() = None;

                            // The text is committed at this point; caret adjustment is best effort.
                            let _ = range.Collapse(ec, TF_ANCHOR_END);
                            let tf_sel = TF_SELECTION {
                                range: ManuallyDrop::new(Some(range)),
                                style: TF_SELECTIONSTYLE {
                                    ase: TF_AE_NONE,
                                    fInterimChar: BOOL(0),
                                },
                            };
                            let _ = self.context.SetSelection(ec, &[tf_sel]);
                        }
                    } else {
                        let insert = self.context.cast::<ITfInsertAtSelection>()?;
                        let range = insert.InsertTextAtSelection(
                            ec,
                            INSERT_TEXT_AT_SELECTION_FLAGS(0),
                            &text_wide,
                        )?;

                        if !self.is_commit {
                            let ctx_comp = self.context.cast::<ITfContextComposition>()?;
                            let sink = self.text_service.cast::<ITfCompositionSink>()?;
                            let new_comp = ctx_comp.StartComposition(ec, &range, &sink)?;
                            *self.composition.borrow_mut() = Some(new_comp);

                            // Set selection and query position
                            let selection_range = range.Clone()?;
                            selection_range.Collapse(ec, TF_ANCHOR_END)?;
                            let tf_sel = TF_SELECTION {
                                range: ManuallyDrop::new(Some(selection_range.clone())),
                                style: TF_SELECTIONSTYLE {
                                    ase: TF_AE_NONE,
                                    fInterimChar: BOOL(0),
                                },
                            };
                            self.context.SetSelection(ec, &[tf_sel])?;
                            update_target_from_selection(&self.context, ec, &selection_range);
                        } else {
                            // Text was inserted directly; caret adjustment is best effort.
                            let _ = range.Collapse(ec, TF_ANCHOR_END);
                            let tf_sel = TF_SELECTION {
                                range: ManuallyDrop::new(Some(range)),
                                style: TF_SELECTIONSTYLE {
                                    ase: TF_AE_NONE,
                                    fInterimChar: BOOL(0),
                                },
                            };
                            let _ = self.context.SetSelection(ec, &[tf_sel]);
                        }
                    }
                }
                Ok(())
            })();

            if result.is_ok() {
                self.ok.set(true);
            }
            result
        }
    }

    #[implement(IClassFactory)]
    pub struct ClassFactory;

    impl ClassFactory {
        pub fn new() -> Self {
            // A live class factory must keep the DLL loaded even before any TIP instance exists.
            DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
            Self
        }
    }

    impl Default for ClassFactory {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for ClassFactory {
        fn drop(&mut self) {
            DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl IClassFactory_Impl for ClassFactory_Impl {
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn CreateInstance(
            &self,
            punkouter: Ref<'_, windows_core::IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut std::ffi::c_void,
        ) -> Result<()> {
            if punkouter.is_some() {
                return Err(windows_core::Error::from_hresult(CLASS_E_NOAGGREGATION));
            }
            if riid.is_null() || ppvobject.is_null() {
                return Err(windows_core::Error::from_hresult(E_INVALIDARG));
            }
            let processor: ITfTextInputProcessor = NoneIME::new().into();
            // SAFETY: riid and ppvobject are non-null and supplied by the COM caller.
            unsafe { processor.query(riid, ppvobject).ok() }
        }

        fn LockServer(&self, flock: BOOL) -> Result<()> {
            if flock.as_bool() {
                DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
            } else {
                DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win32_tsf::*;
