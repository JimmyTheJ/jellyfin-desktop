//! Picture-in-picture video rectangle positioning.
//!
//! Computes mpv `video-zoom` / `video-align-x` / `video-align-y` from a
//! CSS-logical target rect and drives the Windows ClearView hole when
//! active.

use parking_lot::Mutex;
use std::sync::OnceLock;

use jfn_mpv::api::{jfn_mpv_set_video_align_x, jfn_mpv_set_video_align_y, jfn_mpv_set_video_zoom};

#[derive(Clone, Copy, Debug, Default)]
struct PipParams {
    active: bool,
    /// CSS logical pixels.
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    video_ar: f64,
}

static STATE: OnceLock<Mutex<PipParams>> = OnceLock::new();

fn state() -> &'static Mutex<PipParams> {
    STATE.get_or_init(|| Mutex::new(PipParams::default()))
}

/// Physical-pixel hole for the platform compositor (`w == 0` clears).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipHole {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Apply a PiP target rect. `(x, y, w, h)` are CSS logical pixels;
/// `w <= 0` or `h <= 0` restores fullscreen video.
pub fn jfn_pip_set_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    video_ar_hint: f64,
    window_pw: i32,
    window_ph: i32,
    display_scale: f64,
) -> PipHole {
    let dpr = if display_scale > 0.0 {
        display_scale
    } else {
        1.0
    };
    let win_lw = window_pw as f64 / dpr;
    let win_lh = window_ph as f64 / dpr;

    if w <= 0 || h <= 0 {
        let mut st = state().lock();
        *st = PipParams::default();
        unsafe {
            jfn_mpv_set_video_zoom(0.0);
            jfn_mpv_set_video_align_x(0.0);
            jfn_mpv_set_video_align_y(0.0);
        }
        return PipHole::default();
    }

    let x = x as f64;
    let y = y as f64;
    let w = w as f64;
    let h = h as f64;

    let video_ar = if video_ar_hint > 0.0 {
        video_ar_hint
    } else if h > 0.0 {
        w / h
    } else if win_lh > 1e-6 {
        win_lw / win_lh
    } else {
        16.0 / 9.0
    };

    let win_ar = if win_lh > 1e-6 { win_lw / win_lh } else { 1.0 };

    let (natural_lw, natural_lh) = if video_ar <= win_ar {
        (win_lh * video_ar, win_lh)
    } else {
        (win_lw, win_lw / video_ar)
    };

    let scale = (if natural_lw > 1e-6 {
        w / natural_lw
    } else {
        0.25
    })
    .min(if natural_lh > 1e-6 {
        h / natural_lh
    } else {
        0.25
    });

    unsafe {
        jfn_mpv_set_video_zoom(scale.log2());
    }

    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    let video_lw = natural_lw * scale;
    let video_lh = natural_lh * scale;
    let denom_x = win_lw - video_lw;
    let denom_y = win_lh - video_lh;
    let ax = if denom_x > 1e-6 {
        2.0 * (cx - win_lw / 2.0) / denom_x
    } else {
        0.0
    };
    let ay = if denom_y > 1e-6 {
        2.0 * (cy - win_lh / 2.0) / denom_y
    } else {
        0.0
    };
    unsafe {
        jfn_mpv_set_video_align_x(ax.clamp(-1.0, 1.0));
        jfn_mpv_set_video_align_y(ay.clamp(-1.0, 1.0));
    }

    {
        let mut st = state().lock();
        *st = PipParams {
            active: true,
            x,
            y,
            w,
            h,
            video_ar,
        };
    }

    PipHole {
        x: (x * dpr).round() as i32,
        y: (y * dpr).round() as i32,
        w: (w * dpr).round() as i32,
        h: (h * dpr).round() as i32,
    }
}

/// Reapply the stored PiP rect after a window resize or DPR change.
pub fn jfn_pip_on_window_resize(window_pw: i32, window_ph: i32, display_scale: f64) -> PipHole {
    let params = *state().lock();
    if !params.active {
        return PipHole::default();
    }
    jfn_pip_set_rect(
        params.x.round() as i32,
        params.y.round() as i32,
        params.w.round() as i32,
        params.h.round() as i32,
        params.video_ar,
        window_pw,
        window_ph,
        display_scale,
    )
}

/// Clear PiP state without touching mpv (used when playback stops).
pub fn jfn_pip_reset() {
    *state().lock() = PipParams::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_rect_zeros_hole() {
        let hole = jfn_pip_set_rect(0, 0, 0, 0, 0.0, 1920, 1080, 1.0);
        assert_eq!(hole, PipHole::default());
        assert!(!state().lock().active);
    }

    #[test]
    fn active_rect_produces_physical_hole_at_dpr2() {
        let hole = jfn_pip_set_rect(100, 200, 320, 180, 16.0 / 9.0, 1920, 1080, 2.0);
        assert_eq!(hole.x, 200);
        assert_eq!(hole.y, 400);
        assert_eq!(hole.w, 640);
        assert_eq!(hole.h, 360);
        assert!(state().lock().active);
        jfn_pip_reset();
    }
}
