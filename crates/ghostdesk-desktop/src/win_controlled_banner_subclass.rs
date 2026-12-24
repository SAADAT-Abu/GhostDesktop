//! @author kongweiguang

use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerMouseButton, BannerOutcome, InputOrigin,
    classify_pointer_origin, fallback_outcome_for_missing_state,
};

mod win32 {
    use std::{sync::OnceLock, time::Instant};

    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        UI::{
            Input::KeyboardAndMouse::{
                GetCapture, GetKeyState, ReleaseCapture, SetCapture, VK_LBUTTON,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GetMessageExtraInfo, PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
                SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED,
                WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
                WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
                WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMBUTTONDBLCLK,
                WM_NCMBUTTONDOWN, WM_NCMBUTTONUP, WM_NCMOUSEMOVE, WM_NCRBUTTONDBLCLK,
                WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_NCXBUTTONDBLCLK, WM_NCXBUTTONDOWN,
                WM_NCXBUTTONUP, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSCHAR,
                WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_UNICHAR, WM_XBUTTONDBLCLK,
                WM_XBUTTONDOWN, WM_XBUTTONUP,
            },
        },
    };

    use super::{
        BannerInputContext, BannerInputEvent, BannerMouseButton, BannerOutcome, InputOrigin,
        classify_pointer_origin, fallback_outcome_for_missing_state,
    };

    const SUBCLASS_ID: usize = 1;
    const MK_LBUTTON: u32 = 0x0001;
    const WM_APP_BANNER_AVOIDANCE: u32 = WM_APP + 0x4E44;

    fn monotonic_now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    pub(crate) fn install_subclass(hwnd: HWND, generation: usize) -> bool {
        // SAFETY: The caller verified the HWND is live and ours; the subclass is installed on the
        // same thread without a lock.
        unsafe {
            SetWindowSubclass(
                hwnd,
                Some(controlled_banner_subclass_proc),
                SUBCLASS_ID,
                generation,
            ) != 0
        }
    }

    pub(crate) fn uninstall_subclass(hwnd: HWND) -> bool {
        // SAFETY: The caller holds a verified handle; removes our fixed-ID subclass on the same
        // thread.
        unsafe {
            RemoveWindowSubclass(hwnd, Some(controlled_banner_subclass_proc), SUBCLASS_ID) != 0
        }
    }

    fn decode_message(msg: u32, wparam: WPARAM) -> Option<(BannerInputEvent, bool)> {
        let xbutton = || ((wparam >> 16) & 0xFFFF) as u16;
        let hit_test = (wparam & 0xFFFF) as u32;
        let event = match msg {
            WM_LBUTTONDOWN => BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            WM_LBUTTONDBLCLK => BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Left,
            },
            WM_RBUTTONDOWN => BannerInputEvent::ClientDown {
                button: BannerMouseButton::Right,
            },
            WM_RBUTTONDBLCLK => BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Right,
            },
            WM_MBUTTONDOWN => BannerInputEvent::ClientDown {
                button: BannerMouseButton::Middle,
            },
            WM_MBUTTONDBLCLK => BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Middle,
            },
            WM_XBUTTONDOWN => BannerInputEvent::ClientDown {
                button: BannerMouseButton::X(xbutton()),
            },
            WM_XBUTTONDBLCLK => BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::X(xbutton()),
            },
            WM_LBUTTONUP => BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            WM_RBUTTONUP => BannerInputEvent::ClientUp {
                button: BannerMouseButton::Right,
            },
            WM_MBUTTONUP => BannerInputEvent::ClientUp {
                button: BannerMouseButton::Middle,
            },
            WM_XBUTTONUP => BannerInputEvent::ClientUp {
                button: BannerMouseButton::X(xbutton()),
            },
            WM_MOUSEMOVE => BannerInputEvent::ClientMove,
            WM_MOUSEACTIVATE => BannerInputEvent::MouseActivate,
            WM_MOUSEWHEEL => BannerInputEvent::ClientWheelVertical,
            WM_MOUSEHWHEEL => BannerInputEvent::ClientWheelHorizontal,
            WM_NCLBUTTONDOWN => BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Left,
                hit_test,
            },
            WM_NCLBUTTONDBLCLK => BannerInputEvent::NonClientDoubleClick {
                button: BannerMouseButton::Left,
                hit_test,
            },
            WM_NCRBUTTONDOWN => BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Right,
                hit_test,
            },
            WM_NCRBUTTONDBLCLK => BannerInputEvent::NonClientDoubleClick {
                button: BannerMouseButton::Right,
                hit_test,
            },
            WM_NCMBUTTONDOWN => BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Middle,
                hit_test,
            },
            WM_NCMBUTTONDBLCLK => BannerInputEvent::NonClientDoubleClick {
                button: BannerMouseButton::Middle,
                hit_test,
            },
            WM_NCXBUTTONDOWN => BannerInputEvent::NonClientDown {
                button: BannerMouseButton::X(xbutton()),
                hit_test,
            },
            WM_NCXBUTTONDBLCLK => BannerInputEvent::NonClientDoubleClick {
                button: BannerMouseButton::X(xbutton()),
                hit_test,
            },
            WM_NCLBUTTONUP => BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Left,
            },
            WM_NCRBUTTONUP => BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Right,
            },
            WM_NCMBUTTONUP => BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Middle,
            },
            WM_NCXBUTTONUP => BannerInputEvent::NonClientUp {
                button: BannerMouseButton::X(xbutton()),
            },
            WM_NCMOUSEMOVE => BannerInputEvent::NonClientMove,
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR
            | WM_DEADCHAR | WM_SYSDEADCHAR | WM_UNICHAR => BannerInputEvent::Keyboard,
            WM_CANCELMODE => BannerInputEvent::CancelMode,
            WM_CAPTURECHANGED => BannerInputEvent::CaptureChanged,
            WM_ACTIVATE => BannerInputEvent::Activate {
                active: (wparam & 0xFFFF) as u32 != WA_INACTIVE,
            },
            WM_KILLFOCUS => BannerInputEvent::KillFocus,
            _ => return None,
        };
        let needs_extra_info = !matches!(
            event,
            BannerInputEvent::CancelMode
                | BannerInputEvent::CaptureChanged
                | BannerInputEvent::Activate { .. }
                | BannerInputEvent::KillFocus
        );
        Some((event, needs_extra_info))
    }

    fn signed_coord(value: isize) -> (i32, i32) {
        let low = (value & 0xFFFF) as u16 as i16 as i32;
        let high = ((value >> 16) & 0xFFFF) as u16 as i16 as i32;
        (low, high)
    }

    fn is_move_event(event: BannerInputEvent) -> bool {
        matches!(
            event,
            BannerInputEvent::ClientMove | BannerInputEvent::NonClientMove
        )
    }

    fn message_context(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        origin: InputOrigin,
    ) -> BannerInputContext {
        let (x, y) = signed_coord(lparam);
        let is_nonclient = matches!(msg, WM_NCMOUSEMOVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK);
        let cursor_screen = if is_nonclient {
            (x, y)
        } else {
            let mut point = POINT { x, y };
            // SAFETY: hwnd is valid and point is on the stack; only converts to screen coordinates.
            unsafe {
                let _ = ClientToScreen(hwnd, &mut point);
            }
            (point.x, point.y)
        };
        let window_rect = super::super::layout::query_window_rect(hwnd);
        let window_origin = if matches!(msg, WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK) {
            window_rect.map(|r| (r.x, r.y)).unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let left_button_down = if origin == InputOrigin::Untagged {
            match msg {
                WM_MOUSEMOVE => (wparam & (MK_LBUTTON as usize)) != 0,
                // SAFETY: GetKeyState follows the queue state of the received message, including
                // background windows.
                WM_NCMOUSEMOVE => unsafe { GetKeyState(VK_LBUTTON as i32) < 0 },
                _ => false,
            }
        } else {
            false
        };
        // SAFETY: hwnd is the valid window whose subclass message is being handled.
        let has_capture = unsafe { GetCapture() == hwnd };
        BannerInputContext {
            cursor_screen,
            window_origin,
            window_rect,
            left_button_down,
            has_capture,
            now_ms: monotonic_now_ms(),
        }
    }

    fn needs_geometry(origin: InputOrigin, event: BannerInputEvent) -> bool {
        if origin == InputOrigin::GhostDeskTagged {
            return is_move_event(event);
        }
        matches!(
            event,
            BannerInputEvent::NonClientDown { .. }
                | BannerInputEvent::NonClientDoubleClick { .. }
                | BannerInputEvent::ClientMove
                | BannerInputEvent::NonClientMove
        )
    }

    fn apply_side_effects(hwnd: HWND, generation: usize, outcome: BannerOutcome) {
        // SAFETY: hwnd is the live subclassed window, and no state lock is held here.
        unsafe {
            if outcome.set_capture {
                SetCapture(hwnd);
                if GetCapture() != hwnd {
                    super::super::layout::lock_states().clear_drag(hwnd as isize, generation);
                }
            }
            if let Some((x, y)) = outcome.move_window_to {
                let _ = SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if outcome.release_capture && GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            if outcome.request_avoidance {
                let _ = PostMessageW(hwnd, WM_APP_BANNER_AVOIDANCE, generation, 0);
            }
        }
        if let Some(fallback_origin) = outcome.drag_committed {
            super::super::layout::notify_drag_committed(hwnd, generation, fallback_origin);
        }
    }

    unsafe extern "system" fn controlled_banner_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass_id: usize,
        ref_data: usize,
    ) -> LRESULT {
        if subclass_id != SUBCLASS_ID {
            // SAFETY: Forwards to the next subclass/WndProc without holding the state lock.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_APP_BANNER_AVOIDANCE {
            if wparam == ref_data {
                super::super::layout::execute_pending_avoidance(hwnd, ref_data, monotonic_now_ms());
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            let removed =
                super::super::layout::lock_states().remove_window(hwnd as isize, ref_data);
            if removed {
                // SAFETY: Removes this subclass first, then forwards the destroy message to finish
                // cleanup.
                unsafe {
                    RemoveWindowSubclass(hwnd, Some(controlled_banner_subclass_proc), SUBCLASS_ID);
                }
            }
            // SAFETY: Forwards WM_NCDESTROY without holding the state lock.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        let Some((event, needs_extra_info)) = decode_message(msg, wparam) else {
            // SAFETY: Passes messages this module does not handle straight to GPUI and the system.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        };
        let origin = if needs_extra_info {
            // SAFETY: GetMessageExtraInfo only reads the extra info of the current message.
            classify_pointer_origin((unsafe { GetMessageExtraInfo() }) as usize)
        } else {
            InputOrigin::Untagged
        };
        let ctx = if needs_geometry(origin, event) {
            message_context(hwnd, msg, wparam, lparam, origin)
        } else {
            BannerInputContext::default()
        };
        let outcome = super::super::layout::lock_states().process_message(
            hwnd as isize,
            ref_data,
            origin,
            event,
            ctx,
        );
        let Some(outcome) = outcome else {
            if let Some(return_value) = fallback_outcome_for_missing_state(origin, event) {
                return return_value;
            }
            // SAFETY: Without matching state, only ordinary local messages go to the next window
            // procedure.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        };
        apply_side_effects(hwnd, ref_data, outcome);
        if outcome.consume {
            return outcome.return_value;
        }
        // SAFETY: Forwards without the state lock so GPUI can run the click handler that consumes
        // the one-time grant.
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        if outcome.clear_up_dispatch_state_after_forward {
            super::super::layout::lock_states().finish_forwarded_mouse_up(hwnd as isize, ref_data);
        }
        result
    }
}

#[cfg(windows)]
pub(crate) use win32::{install_subclass, uninstall_subclass};
