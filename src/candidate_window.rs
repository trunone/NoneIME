// Candidate Window Win32 UI implementation
//
// Styled after the Windows 11 Fluent TSF IME candidate window:
// - rounded card (#F9F9F9, 8px radius, subtle border, soft shadow)
// - vertical candidate list with a light selected-row background and accent bar
// - small gray numbers, hover highlight, and pager arrows for multi-page lists
// Rendered with GDI+ into a per-pixel-alpha layered window (works on Windows 10/11).

#[cfg(windows)]
mod win32 {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{
        GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, SIZE,
        WPARAM,
    };
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Graphics::GdiPlus::*;
    use windows::Win32::UI::Accessibility::NotifyWinEvent;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows_core::{w, PCWSTR};

    use crate::composition::{CompositionEngine, PAGE_SIZE};
    use crate::config::{get_config, Config};

    const WINDOW_CLASS_NAME: PCWSTR = w!("NoneIMECandidateWindow");
    // PixelFormat32bppPARGB = 11 | (32 << 8) | PAlpha | Alpha | GDI (from gdipluspixelformats.h)
    const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
    const FONT_FALLBACK: &str = "Segoe UI";
    // Defined in Win32::UI::Controls in windows-rs, but it is a plain window message.
    const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;

    // Fluent light-theme palette (matching Windows 11 Microsoft IME candidate window)
    const COLOR_CARD_BG: u32 = 0xFFF9_F9F9;
    const COLOR_CARD_BORDER: u32 = 0x1A00_0000; // rgba(0, 0, 0, 0.10)
    const COLOR_TEXT: u32 = 0xFF1A_1A1A;
    const COLOR_NUMBER: u32 = 0xFF5F_5F5F;
    const COLOR_SELECTED_BG: u32 = 0xFFEA_EAEA;
    const COLOR_HOVER_BG: u32 = 0xFFF0_F0F0;
    const COLOR_PAGER_HOVER: u32 = 0x3380_8080;
    const COLOR_SHADOW_LAYER: u32 = 0x0400_0000; // accumulated over 16 layers

    thread_local! {
        static CANDIDATE_WINDOW_HWND: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
        static TARGET: Cell<Option<Target>> = const { Cell::new(None) };
        static IS_SHOWN: Cell<bool> = const { Cell::new(false) };
        static LAYOUT: Cell<LayoutCache> = const { Cell::new(LayoutCache::EMPTY) };
        static HOVER_TARGET: Cell<i32> = const { Cell::new(NONE_TARGET) };
        static WINDOW_POS: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    }

    const NONE_TARGET: i32 = -1;
    const PAGER_PREV_TARGET: i32 = -2;
    const PAGER_NEXT_TARGET: i32 = -3;

    #[derive(Clone, Copy)]
    struct Target {
        left: i32,
        top: i32,
        bottom: i32,
        /// HWND of the focused application window that owns the candidate window.
        owner: *mut c_void,
    }

    // IME light-dismiss / accessibility window events (winuser.h)
    const EVENT_OBJECT_IME_SHOW: u32 = 0x8005;
    const EVENT_OBJECT_IME_HIDE: u32 = 0x8006;
    const EVENT_OBJECT_IME_CHANGE: u32 = 0x8007;
    const OBJID_CLIENT_ID: i32 = -4;
    const CHILDID_SELF_ID: i32 = 0;

    #[derive(Clone, Copy)]
    struct Metrics {
        scale: f32,
        em: f32,
        card_radius: f32,
        card_pad: f32,
        row_radius: f32,
        row_pad_left: f32,
        row_pad_right: f32,
        number_gap: f32,
        row_h: i32,
        row_gap: i32,
        bar_w: f32,
        bar_h: f32,
        min_card_w: f32,
        pager_btn_w: i32,
        pager_btn_h: i32,
    }

    #[derive(Clone, Copy)]
    struct Computed {
        metrics: Metrics,
        card_w: i32,
        card_h: i32,
        pad_x: i32,
        pad_top: i32,
        pad_bottom: i32,
        row_x: i32,
        row_w: i32,
        rows_top: i32,
        num_x: i32,
        num_w: i32,
        val_x: i32,
        has_pager: bool,
        pager_y: i32,
        prev_x: i32,
        next_x: i32,
        pager_w: i32,
        pager_h: i32,
        page_count: usize,
        current_page: usize,
    }

    /// Layout in window coordinates, kept for hit-testing mouse input.
    #[derive(Clone, Copy)]
    struct LayoutCache {
        card_x: i32,
        card_y: i32,
        card_w: i32,
        card_h: i32,
        row_x: i32,
        row_w: i32,
        rows_top: i32,
        row_h: i32,
        row_gap: i32,
        row_count: i32,
        has_pager: bool,
        pager_y: i32,
        prev_x: i32,
        prev_w: i32,
        prev_h: i32,
        prev_enabled: bool,
        next_x: i32,
        next_w: i32,
        next_h: i32,
        next_enabled: bool,
    }

    impl LayoutCache {
        const EMPTY: Self = Self {
            card_x: 0,
            card_y: 0,
            card_w: 0,
            card_h: 0,
            row_x: 0,
            row_w: 0,
            rows_top: 0,
            row_h: 0,
            row_gap: 0,
            row_count: 0,
            has_pager: false,
            pager_y: 0,
            prev_x: 0,
            prev_w: 0,
            prev_h: 0,
            prev_enabled: false,
            next_x: 0,
            next_w: 0,
            next_h: 0,
            next_enabled: false,
        };

        fn contains(x: i32, y: i32, rx: i32, ry: i32, rw: i32, rh: i32) -> bool {
            x >= rx && x < rx + rw && y >= ry && y < ry + rh
        }

        fn in_card(&self, x: i32, y: i32) -> bool {
            Self::contains(x, y, self.card_x, self.card_y, self.card_w, self.card_h)
        }

        fn hit(&self, x: i32, y: i32) -> i32 {
            if self.has_pager {
                if self.prev_enabled
                    && Self::contains(x, y, self.prev_x, self.pager_y, self.prev_w, self.prev_h)
                {
                    return PAGER_PREV_TARGET;
                }
                if self.next_enabled
                    && Self::contains(x, y, self.next_x, self.pager_y, self.next_w, self.next_h)
                {
                    return PAGER_NEXT_TARGET;
                }
            }
            if x >= self.row_x && x < self.row_x + self.row_w {
                let rel = y - self.rows_top;
                if rel >= 0 && self.row_count > 0 {
                    let step = self.row_h + self.row_gap;
                    if step > 0 {
                        let idx = rel / step;
                        if idx < self.row_count && (rel % step) < self.row_h {
                            return idx;
                        }
                    }
                }
            }
            NONE_TARGET
        }
    }

    pub struct CandidateWindow;

    impl CandidateWindow {
        pub fn register_class(instance: windows::Win32::Foundation::HINSTANCE) -> bool {
            unsafe {
                let wnd_class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW | CS_IME,
                    lpfnWndProc: Some(candidate_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: instance,
                    hIcon: HICON::default(),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    // Layered window paints itself; no class background brush.
                    hbrBackground: HBRUSH::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: WINDOW_CLASS_NAME,
                    hIconSm: HICON::default(),
                };

                RegisterClassExW(&wnd_class) != 0
                    || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
            }
        }

        pub fn get_or_create() -> Option<HWND> {
            crate::ensure_initialized();

            let existing = CANDIDATE_WINDOW_HWND.with(|cell| cell.get());
            if !existing.is_null() && unsafe { IsWindow(Some(HWND(existing))).as_bool() } {
                return Some(HWND(existing));
            }

            // Owned by the currently focused application window (TSF requirement for
            // displaying over Windows apps / immersive hosts).
            let owner = TARGET
                .with(|cell| cell.get())
                .map(|t| t.owner)
                .filter(|o| !o.is_null())
                .map(HWND);

            unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                    WINDOW_CLASS_NAME,
                    w!("NoneIME Candidates"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    owner,
                    None,
                    Some(crate::dll_instance()),
                    None,
                );

                if let std::result::Result::Ok(hwnd) = hwnd {
                    if !hwnd.0.is_null() {
                        CANDIDATE_WINDOW_HWND.with(|cell| cell.set(hwnd.0));
                        LAYOUT.with(|cell| cell.set(LayoutCache::EMPTY));
                        HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
                        return Some(hwnd);
                    }
                }
            }
            None
        }

        pub fn set_target_position(left: i32, top: i32, bottom: i32, owner: *mut c_void) {
            TARGET.with(|cell| {
                cell.set(Some(Target {
                    left,
                    top,
                    bottom,
                    owner,
                }))
            });
        }

        pub fn hide() {
            let hwnd_ptr = CANDIDATE_WINDOW_HWND.with(|cell| cell.get());
            HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
            if IS_SHOWN.replace(false) && !hwnd_ptr.is_null() {
                unsafe {
                    NotifyWinEvent(
                        EVENT_OBJECT_IME_HIDE,
                        HWND(hwnd_ptr),
                        OBJID_CLIENT_ID,
                        CHILDID_SELF_ID,
                    );
                }
            }
            if !hwnd_ptr.is_null() {
                unsafe {
                    let hwnd = HWND(hwnd_ptr);
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
        }

        pub fn update_and_show(engine: &CompositionEngine) {
            let cfg = get_config();
            if cfg.hide_candidate_window || !engine.has_candidates() {
                Self::hide();
                return;
            }

            let hwnd = match Self::get_or_create() {
                Some(h) => h,
                None => return,
            };

            let computed = match compute_layout(hwnd, &cfg, engine) {
                Some(c) => c,
                None => {
                    Self::hide();
                    return;
                }
            };

            let target = TARGET.with(|cell| cell.get()).unwrap_or(Target {
                left: 100,
                top: 100,
                bottom: 120,
                owner: std::ptr::null_mut(),
            });
            let gap = (2.0 * computed.metrics.scale).round().max(2.0) as i32;

            let mut card_x = target.left;
            let mut card_y = target.bottom + gap;

            // Keep the candidate card inside the work area of the nearest monitor.
            // Prefer flipping above the caret when there is not enough room below.
            unsafe {
                let monitor = MonitorFromPoint(
                    POINT {
                        x: target.left,
                        y: target.bottom,
                    },
                    MONITOR_DEFAULTTONEAREST,
                );
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    let work = info.rcWork;
                    if card_x + computed.card_w > work.right {
                        card_x = work.right - computed.card_w;
                    }
                    if card_x < work.left {
                        card_x = work.left;
                    }
                    if card_y + computed.card_h > work.bottom {
                        let above = target.top - gap - computed.card_h;
                        if above >= work.top {
                            card_y = above;
                        } else {
                            card_y = work.bottom - computed.card_h;
                        }
                    }
                    if card_y < work.top {
                        card_y = work.top;
                    }
                }
            }

            let win_pos = (card_x - computed.pad_x, card_y - computed.pad_top);
            WINDOW_POS.with(|cell| cell.set(win_pos));
            HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
            render(hwnd, &cfg, engine, &computed, NONE_TARGET, win_pos);
            unsafe {
                // Keep the candidate window owned by the focused application window
                // (GetWnd / GetFocus) so it stays above that app's window band.
                let owner = target.owner;
                if !owner.is_null()
                    && owner != hwnd.0
                    && GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) != owner as isize
                {
                    SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner as isize);
                }
                // Re-assert topmost z-order every time the window is shown; otherwise
                // after a hide/show cycle another topmost app window can cover it.
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    win_pos.0,
                    win_pos.1,
                    computed.card_w + 2 * computed.pad_x,
                    computed.card_h + computed.pad_top + computed.pad_bottom,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let was_shown = IS_SHOWN.replace(true);
                NotifyWinEvent(
                    if was_shown {
                        EVENT_OBJECT_IME_CHANGE
                    } else {
                        EVENT_OBJECT_IME_SHOW
                    },
                    hwnd,
                    OBJID_CLIENT_ID,
                    CHILDID_SELF_ID,
                );
            }
        }
    }

    fn metrics_for(cfg: &Config) -> Metrics {
        let dpi = current_dpi().max(48) as f32;
        let scale = dpi / 96.0;
        // CandidateFontSize is specified in points (1pt = 1/72 inch).
        let em = (cfg.candidate_font_size as f32 * dpi / 72.0).max(8.0);
        Metrics {
            scale,
            em,
            card_radius: 8.0 * scale,
            card_pad: 0.3 * em,
            row_radius: 4.0 * scale,
            row_pad_left: 0.76 * em,
            row_pad_right: 0.9 * em,
            number_gap: 0.2 * em,
            row_h: (1.82 * em).round().max(18.0) as i32,
            row_gap: (2.0 * scale).round().max(1.0) as i32,
            bar_w: (0.24 * em).max(3.0 * scale),
            bar_h: 1.1 * em,
            min_card_w: 7.0 * em,
            pager_btn_w: (1.0 * em).round().max(14.0) as i32,
            pager_btn_h: (1.0 * em).round().max(14.0) as i32,
        }
    }

    fn current_dpi() -> u32 {
        unsafe {
            let hwnd = CANDIDATE_WINDOW_HWND.with(|cell| cell.get());
            if !hwnd.is_null() {
                let dpi = GetDpiForWindow(HWND(hwnd));
                if dpi != 0 {
                    return dpi;
                }
            }
        }
        96
    }

    fn gdiplus_ready() -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| unsafe {
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            let mut token: usize = 0;
            GdiplusStartup(&mut token, &input, std::ptr::null_mut()).0 == 0
        })
    }

    struct TextObjects {
        family: *mut GpFontFamily,
        font: *mut GpFont,
        format: *mut GpStringFormat,
    }

    impl Drop for TextObjects {
        fn drop(&mut self) {
            unsafe {
                if !self.format.is_null() {
                    let _ = GdipDeleteStringFormat(self.format);
                }
                if !self.font.is_null() {
                    let _ = GdipDeleteFont(self.font);
                }
                if !self.family.is_null() {
                    let _ = GdipDeleteFontFamily(self.family);
                }
            }
        }
    }

    unsafe fn create_text_objects(font_px: f32) -> Option<TextObjects> {
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        let primary: Vec<u16> = "Microsoft JhengHei UI\0".encode_utf16().collect();
        let mut status = GdipCreateFontFamilyFromName(PCWSTR(primary.as_ptr()), std::ptr::null_mut(), &mut family);
        if status.0 != 0 || family.is_null() {
            let fallback: Vec<u16> = FONT_FALLBACK.encode_utf16().chain(std::iter::once(0)).collect();
            status = GdipCreateFontFamilyFromName(PCWSTR(fallback.as_ptr()), std::ptr::null_mut(), &mut family);
            if status.0 != 0 || family.is_null() {
                return None;
            }
        }

        let mut font: *mut GpFont = std::ptr::null_mut();
        if GdipCreateFont(family, font_px, FontStyleRegular.0, UnitPixel, &mut font).0 != 0
            || font.is_null()
        {
            let _ = GdipDeleteFontFamily(family);
            return None;
        }

        let mut format: *mut GpStringFormat = std::ptr::null_mut();
        if GdipCreateStringFormat(0, 0, &mut format).0 != 0 || format.is_null() {
            let _ = GdipDeleteFont(font);
            let _ = GdipDeleteFontFamily(family);
            return None;
        }
        let _ = GdipSetStringFormatFlags(format, StringFormatFlagsNoWrap.0);
        let _ = GdipSetStringFormatAlign(format, StringAlignmentNear);
        let _ = GdipSetStringFormatLineAlign(format, StringAlignmentCenter);
        let _ = GdipSetStringFormatTrimming(format, StringTrimmingNone);

        Some(TextObjects {
            family,
            font,
            format,
        })
    }

    unsafe fn create_measure_graphics() -> Option<(*mut GpBitmap, *mut GpGraphics)> {
        let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
        if GdipCreateBitmapFromScan0(1, 1, 4, PIXEL_FORMAT_32BPP_PARGB, None, &mut bitmap).0 != 0
            || bitmap.is_null()
        {
            return None;
        }
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        if GdipGetImageGraphicsContext(bitmap as *mut GpImage, &mut graphics).0 != 0
            || graphics.is_null()
        {
            let _ = GdipDisposeImage(bitmap as *mut GpImage);
            return None;
        }
        let _ = GdipSetTextRenderingHint(graphics, TextRenderingHintAntiAliasGridFit);
        Some((bitmap, graphics))
    }

    unsafe fn measure_text(
        graphics: *mut GpGraphics,
        text_obj: &TextObjects,
        text: &str,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let len = wide.len() as i32;
        wide.push(0);
        let layout = RectF {
            X: 0.0,
            Y: 0.0,
            Width: 100_000.0,
            Height: 100_000.0,
        };
        let mut bounds = RectF::default();
        let mut fitted = 0i32;
        let mut lines = 0i32;
        let status = GdipMeasureString(
            graphics,
            PCWSTR(wide.as_ptr()),
            len,
            text_obj.font,
            &layout,
            text_obj.format,
            &mut bounds,
            &mut fitted,
            &mut lines,
        );
        if status.0 == 0 {
            bounds.Width
        } else {
            text.chars().count() as f32 * 0.8 * 16.0
        }
    }

    fn compute_layout(_hwnd: HWND, cfg: &Config, engine: &CompositionEngine) -> Option<Computed> {
        let candidates = engine.current_page_candidates();
        if candidates.is_empty() || !gdiplus_ready() {
            return None;
        }
        let metrics = metrics_for(cfg);
        let text_obj = unsafe { create_text_objects(metrics.em)? };
        let (measure_bitmap, measure_g) = unsafe { create_measure_graphics()? };

        let mut num_w = 0.0f32;
        for digit in '0'..='9' {
            num_w = num_w.max(unsafe { measure_text(measure_g, &text_obj, &digit.to_string()) });
        }
        let mut max_text_w = 0.0f32;
        for item in candidates {
            max_text_w = max_text_w.max(unsafe { measure_text(measure_g, &text_obj, &item.value) });
        }

        unsafe {
            let _ = GdipDeleteGraphics(measure_g);
            let _ = GdipDisposeImage(measure_bitmap as *mut GpImage);
        }
        drop(text_obj);

        let card_pad = metrics.card_pad.round() as i32;
        let row_pad_left = metrics.row_pad_left.round() as i32;
        let row_pad_right = metrics.row_pad_right.round() as i32;
        let number_gap = metrics.number_gap.round().max(2.0) as i32;
        let num_w_i = num_w.ceil().max(1.0) as i32;
        let text_w_i = max_text_w.ceil().max(1.0) as i32;

        let content_w = 2 * card_pad + row_pad_left + num_w_i + number_gap + text_w_i + row_pad_right;
        let card_w = content_w.max(metrics.min_card_w.ceil() as i32);
        let row_w = card_w - 2 * card_pad;

        let row_count = candidates.len() as i32;
        let rows_h = row_count * metrics.row_h + (row_count - 1).max(0) * metrics.row_gap;

        let page_count = engine.page_count();
        let has_pager = page_count > 1;
        let pager_gap = if has_pager {
            (2.0 * metrics.scale).round().max(1.0) as i32
        } else {
            0
        };
        let pager_h = if has_pager { metrics.pager_btn_h } else { 0 };

        let card_h = 2 * card_pad + rows_h + pager_gap + pager_h;

        // Extra transparent padding so the soft shadow is not clipped.
        let pad_x = (18.0 * metrics.scale).ceil() as i32;
        let pad_top = (16.0 * metrics.scale).ceil() as i32;
        let pad_bottom = (22.0 * metrics.scale).ceil() as i32;

        let row_x = pad_x + card_pad;
        let rows_top = pad_top + card_pad;
        let num_x = row_x + row_pad_left;
        let val_x = num_x + num_w_i + number_gap;

        let pager_y = rows_top + rows_h + pager_gap;
        let pager_w = metrics.pager_btn_w;
        let pager_h_btn = metrics.pager_btn_h;
        let pager_gap_x = (2.0 * metrics.scale).round().max(1.0) as i32;
        // Chevron buttons are centered under the number column.
        let prev_x = num_x - ((pager_w - num_w_i) / 2).max(0);
        let next_x = prev_x + pager_w + pager_gap_x;

        Some(Computed {
            metrics,
            card_w,
            card_h,
            pad_x,
            pad_top,
            pad_bottom,
            row_x,
            row_w,
            rows_top,
            num_x,
            num_w: num_w_i,
            val_x,
            has_pager,
            pager_y,
            prev_x,
            next_x,
            pager_w,
            pager_h: pager_h_btn,
            page_count,
            current_page: engine.current_page,
        })
    }

    fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
        ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    unsafe fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path).0 != 0 || path.is_null() {
            return path;
        }
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        if r <= 0.5 {
            let _ = GdipAddPathRectangle(path, x, y, w, h);
            return path;
        }
        let d = r * 2.0;
        let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        let _ = GdipClosePathFigure(path);
        path
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn fill_rounded(
        graphics: *mut GpGraphics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: u32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let path = rounded_rect_path(x, y, w, h, radius);
        if path.is_null() {
            return;
        }
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(color, &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipFillPath(graphics, brush as *mut GpBrush, path);
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
        let _ = GdipDeletePath(path);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn stroke_rounded(
        graphics: *mut GpGraphics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        width: f32,
        color: u32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let path = rounded_rect_path(x, y, w, h, radius);
        if path.is_null() {
            return;
        }
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if GdipCreatePen1(color, width, UnitPixel, &mut pen).0 == 0 && !pen.is_null() {
            let _ = GdipDrawPath(graphics, pen, path);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeletePath(path);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_text(
        graphics: *mut GpGraphics,
        text_obj: &TextObjects,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: u32,
    ) {
        if text.is_empty() {
            return;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let len = wide.len() as i32;
        wide.push(0);
        let rect = RectF {
            X: x,
            Y: y,
            Width: w.max(1.0),
            Height: h.max(1.0),
        };
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(color, &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipDrawString(
                graphics,
                PCWSTR(wide.as_ptr()),
                len,
                text_obj.font,
                &rect,
                text_obj.format,
                brush as *const GpBrush,
            );
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
    }

    unsafe fn draw_pager_arrow(
        graphics: *mut GpGraphics,
        cx: f32,
        cy: f32,
        em: f32,
        point_left: bool,
        color: u32,
    ) {
        let hw = 0.235 * em;
        let hh = 0.28 * em;
        let points = if point_left {
            [
                PointF { X: cx + hw, Y: cy - hh },
                PointF { X: cx + hw, Y: cy + hh },
                PointF { X: cx - hw, Y: cy },
            ]
        } else {
            [
                PointF { X: cx - hw, Y: cy - hh },
                PointF { X: cx - hw, Y: cy + hh },
                PointF { X: cx + hw, Y: cy },
            ]
        };
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(color, &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipFillPolygon(
                graphics,
                brush as *mut GpBrush,
                points.as_ptr(),
                points.len() as i32,
                FillModeAlternate,
            );
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        hwnd: HWND,
        cfg: &Config,
        engine: &CompositionEngine,
        layout: &Computed,
        hover_target: i32,
        win_pos: (i32, i32),
    ) {
        unsafe {
            if !gdiplus_ready() {
                return;
            }
            let Some(text_obj) = create_text_objects(layout.metrics.em) else {
                return;
            };

            let win_w = layout.card_w + 2 * layout.pad_x;
            let win_h = layout.card_h + layout.pad_top + layout.pad_bottom;
            if win_w <= 0 || win_h <= 0 {
                return;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: win_w,
                    biHeight: -win_h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let std::result::Result::Ok(hbitmap) =
                CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return;
            };
            if hbitmap.0.is_null() || bits.is_null() {
                return;
            }
            let mem_dc = CreateCompatibleDC(None);
            let old_bitmap = SelectObject(mem_dc, hbitmap.into());

            let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
            let mut graphics: *mut GpGraphics = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(
                win_w,
                win_h,
                win_w * 4,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(bits as *const u8),
                &mut bitmap,
            )
            .0 != 0
                || bitmap.is_null()
                || GdipGetImageGraphicsContext(bitmap as *mut GpImage, &mut graphics).0 != 0
                || graphics.is_null()
            {
                if !bitmap.is_null() {
                    let _ = GdipDisposeImage(bitmap as *mut GpImage);
                }
                SelectObject(mem_dc, old_bitmap);
                let _ = DeleteObject(hbitmap.into());
                let _ = DeleteDC(mem_dc);
                return;
            }

            let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            let _ = GdipSetTextRenderingHint(graphics, TextRenderingHintAntiAliasGridFit);
            let _ = GdipSetCompositingQuality(graphics, CompositingQualityHighQuality);
            let _ = GdipSetPixelOffsetMode(graphics, PixelOffsetModeHighQuality);
            let _ = GdipGraphicsClear(graphics, 0x0000_0000);

            let scale = layout.metrics.scale;
            let card_x = layout.pad_x as f32;
            let card_y = layout.pad_top as f32;
            let card_w = layout.card_w as f32;
            let card_h = layout.card_h as f32;

            // Soft drop shadow: layered rounded rectangles with low alpha approximate
            // the Fluent box-shadow (0 4px 16px rgba(0,0,0,.22)).
            let shadow_layers = 16i32;
            let max_grow = 14.0 * scale;
            let offset_x = 2.0 * scale;
            let offset_y = 4.0 * scale;
            for i in (0..shadow_layers).rev() {
                let t = i as f32 / (shadow_layers - 1) as f32;
                let grow = max_grow * t;
                fill_rounded(
                    graphics,
                    card_x + offset_x - grow,
                    card_y + offset_y - grow,
                    card_w + 2.0 * grow,
                    card_h + 2.0 * grow,
                    layout.metrics.card_radius + grow,
                    COLOR_SHADOW_LAYER,
                );
            }

            // Card background + subtle border
            fill_rounded(
                graphics,
                card_x,
                card_y,
                card_w,
                card_h,
                layout.metrics.card_radius,
                COLOR_CARD_BG,
            );
            let border_width = scale.max(1.0);
            stroke_rounded(
                graphics,
                card_x + border_width * 0.5,
                card_y + border_width * 0.5,
                card_w - border_width,
                card_h - border_width,
                (layout.metrics.card_radius - border_width * 0.5).max(0.0),
                border_width,
                COLOR_CARD_BORDER,
            );

            // Candidate rows (vertical list)
            let candidates = engine.current_page_candidates();
            let selected_rel = engine
                .selected_index
                .saturating_sub(engine.current_page * PAGE_SIZE) as i32;
            let accent_r = cfg.highlight_color.r();
            let accent_g = cfg.highlight_color.g();
            let accent_b = cfg.highlight_color.b();
            let accent = argb(0xFF, accent_r, accent_g, accent_b);
            let row_x = layout.row_x as f32;
            let row_w = layout.row_w as f32;
            let row_h = layout.metrics.row_h as f32;
            let row_gap = layout.metrics.row_gap;
            let rows_top = layout.rows_top;

            for (idx, item) in candidates.iter().enumerate() {
                let idx_i = idx as i32;
                let y = rows_top + idx_i * (layout.metrics.row_h + row_gap);
                let y_f = y as f32;

                if idx_i == selected_rel {
                    fill_rounded(
                        graphics,
                        row_x,
                        y_f,
                        row_w,
                        row_h,
                        layout.metrics.row_radius,
                        COLOR_SELECTED_BG,
                    );
                    let bar_x = row_x;
                    let bar_y = y_f + (row_h - layout.metrics.bar_h) * 0.5;
                    fill_rounded(
                        graphics,
                        bar_x,
                        bar_y,
                        layout.metrics.bar_w,
                        layout.metrics.bar_h,
                        layout.metrics.bar_w * 0.5,
                        accent,
                    );
                } else if idx_i == hover_target {
                    fill_rounded(
                        graphics,
                        row_x,
                        y_f,
                        row_w,
                        row_h,
                        layout.metrics.row_radius,
                        COLOR_HOVER_BG,
                    );
                }

                let num = format!("{}", (idx + 1) % 10);
                draw_text(
                    graphics,
                    &text_obj,
                    &num,
                    layout.num_x as f32,
                    y_f,
                    layout.num_w as f32,
                    row_h,
                    COLOR_NUMBER,
                );
                draw_text(
                    graphics,
                    &text_obj,
                    &item.value,
                    layout.val_x as f32,
                    y_f,
                    (layout.row_x + layout.row_w - layout.val_x).max(1) as f32,
                    row_h,
                    COLOR_TEXT,
                );
            }

            // Pager arrows (only when there is more than one page)
            if layout.has_pager {
                let prev_enabled = layout.current_page > 0;
                let next_enabled = layout.current_page + 1 < layout.page_count;
                let pager_y = layout.pager_y;
                let btn_w = layout.pager_w;
                let btn_h = layout.pager_h;
                let btn_r = 4.0 * scale;
                let cy = pager_y as f32 + btn_h as f32 * 0.5;

                if hover_target == PAGER_PREV_TARGET && prev_enabled {
                    fill_rounded(
                        graphics,
                        layout.prev_x as f32,
                        pager_y as f32,
                        btn_w as f32,
                        btn_h as f32,
                        btn_r,
                        COLOR_PAGER_HOVER,
                    );
                }
                if hover_target == PAGER_NEXT_TARGET && next_enabled {
                    fill_rounded(
                        graphics,
                        layout.next_x as f32,
                        pager_y as f32,
                        btn_w as f32,
                        btn_h as f32,
                        btn_r,
                        COLOR_PAGER_HOVER,
                    );
                }

                let prev_color = if prev_enabled { COLOR_TEXT } else { 0x4D1A_1A1A };
                let next_color = if next_enabled {
                    COLOR_TEXT
                } else {
                    0x4D1A_1A1A
                };
                draw_pager_arrow(
                    graphics,
                    layout.prev_x as f32 + btn_w as f32 * 0.5,
                    cy,
                    layout.metrics.em,
                    true,
                    prev_color,
                );
                draw_pager_arrow(
                    graphics,
                    layout.next_x as f32 + btn_w as f32 * 0.5,
                    cy,
                    layout.metrics.em,
                    false,
                    next_color,
                );
            }

            let _ = GdipDeleteGraphics(graphics);
            let _ = GdipDisposeImage(bitmap as *mut GpImage);

            // Present premultiplied ARGB bitmap as a layered window
            let screen_dc = GetDC(None);
            let dst_pt = POINT {
                x: win_pos.0,
                y: win_pos.1,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: win_w,
                cy: win_h,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen_dc),
                Some(&dst_pt),
                Some(&size),
                Some(mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(Some(hwnd), screen_dc);

            SelectObject(mem_dc, old_bitmap);
            let _ = DeleteObject(hbitmap.into());
            let _ = DeleteDC(mem_dc);

            // Cache hit-test layout in window coordinates
            LAYOUT.with(|cell| {
                cell.set(LayoutCache {
                    card_x: layout.pad_x,
                    card_y: layout.pad_top,
                    card_w: layout.card_w,
                    card_h: layout.card_h,
                    row_x: layout.row_x,
                    row_w: layout.row_w,
                    rows_top: layout.rows_top,
                    row_h: layout.metrics.row_h,
                    row_gap: layout.metrics.row_gap,
                    row_count: candidates.len() as i32,
                    has_pager: layout.has_pager,
                    pager_y: layout.pager_y,
                    prev_x: layout.prev_x,
                    prev_w: layout.pager_w,
                    prev_h: layout.pager_h,
                    prev_enabled: layout.current_page > 0,
                    next_x: layout.next_x,
                    next_w: layout.pager_w,
                    next_h: layout.pager_h,
                    next_enabled: layout.current_page + 1 < layout.page_count,
                })
            });
        }
    }

    fn rerender_with_hover() {
        let hwnd_ptr = CANDIDATE_WINDOW_HWND.with(|cell| cell.get());
        if hwnd_ptr.is_null() {
            return;
        }
        let hwnd = HWND(hwnd_ptr);
        let cfg = get_config();
        if cfg.hide_candidate_window {
            return;
        }
        if let Some(engine) = crate::tsf::get_active_composition_engine() {
            if engine.has_candidates() {
                if let Some(computed) = compute_layout(hwnd, &cfg, &engine) {
                    let hover = HOVER_TARGET.with(|cell| cell.get());
                    let pos = WINDOW_POS.with(|cell| cell.get());
                    render(hwnd, &cfg, &engine, &computed, hover, pos);
                }
            }
        }
    }

    unsafe extern "system" fn candidate_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                // Content is presented via UpdateLayeredWindow; just validate.
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let x = lparam.0 as i16 as i32;
                let y = ((lparam.0 >> 16) as i16) as i32;
                let target = LAYOUT.with(|cell| cell.get()).hit(x, y);
                if target != HOVER_TARGET.with(|cell| cell.get()) {
                    HOVER_TARGET.with(|cell| cell.set(target));
                    rerender_with_hover();
                }
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                LRESULT(0)
            }
            WM_MOUSELEAVE_MESSAGE => {
                if HOVER_TARGET.with(|cell| cell.get()) != NONE_TARGET {
                    HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
                    rerender_with_hover();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = lparam.0 as i16 as i32;
                let y = ((lparam.0 >> 16) as i16) as i32;
                let layout = LAYOUT.with(|cell| cell.get());
                let target = layout.hit(x, y);
                if target >= 0 {
                    HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
                    crate::tsf::select_active_candidate(target as usize);
                } else if target == PAGER_PREV_TARGET {
                    crate::tsf::page_active_candidates(-1);
                } else if target == PAGER_NEXT_TARGET {
                    crate::tsf::page_active_candidates(1);
                }
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as _),
            WM_NCHITTEST => {
                // Card area captures the mouse; the transparent shadow margin lets
                // clicks fall through to the application underneath.
                let x = lparam.0 as i16 as i32;
                let y = ((lparam.0 >> 16) as i16) as i32;
                let pos = WINDOW_POS.with(|c| c.get());
                if LAYOUT.with(|cell| cell.get()).in_card(x - pos.0, y - pos.1) {
                    LRESULT(HTCLIENT as _)
                } else {
                    LRESULT(HTTRANSPARENT as _)
                }
            }
            // Keep the default arrow cursor (matches Windows built-in IME window).
            WM_SETCURSOR => {
                let _ = SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                LRESULT(1)
            }
            WM_DESTROY => {
                CANDIDATE_WINDOW_HWND.with(|cell| cell.set(std::ptr::null_mut()));
                LAYOUT.with(|cell| cell.set(LayoutCache::EMPTY));
                HOVER_TARGET.with(|cell| cell.set(NONE_TARGET));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(windows)]
pub use win32::CandidateWindow;

#[cfg(not(windows))]
pub struct CandidateWindow;

#[cfg(not(windows))]
impl CandidateWindow {
    pub fn hide() {}
    pub fn set_target_position(
        _left: i32,
        _top: i32,
        _bottom: i32,
        _owner: *mut std::ffi::c_void,
    ) {
    }
    pub fn update_and_show(_engine: &crate::composition::CompositionEngine) {}
}
