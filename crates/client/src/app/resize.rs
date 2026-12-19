//! Resize ownership and debounce, independent of native window events.

use std::time::Instant;
use winit::dpi::PhysicalSize;

use super::RESIZE_DEBOUNCE;

type Size = (u32, u32);

#[derive(Default)]
pub(super) struct ResizeSync {
    pending: Option<(Instant, Size)>,
    correction: Option<(Size, Size)>,
}

impl ResizeSync {
    pub fn viewport_changed(&mut self, target: Size, now: Instant) {
        self.correction = None;
        self.pending = Some((now, target));
    }

    pub fn remote_changed(&mut self, target: Size, remote: Size, now: Instant) {
        if target == remote {
            self.correction = None;
            self.pending = None;
        } else if self.correction != Some((target, remote)) {
            // An identical reply can be a server's configured size limit.
            // Correct it once; do not turn it into an endless request/reply
            // loop. A successful resize or a new viewport resets this guard.
            self.correction = Some((target, remote));
            // A stream of desktop resize events must not postpone a request
            // already queued for the current viewport indefinitely.
            if !self.pending.is_some_and(|(_, size)| size == target) {
                self.pending = Some((now, target));
            }
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn take_due(&mut self, now: Instant, remote: Size) -> Option<Size> {
        let (since, target) = self.pending?;
        if now.saturating_duration_since(since) < RESIZE_DEBOUNCE {
            return None;
        }
        self.pending = None;
        let target = (target.0.min(u16::MAX as u32), target.1.min(u16::MAX as u32));
        (target != remote && target.0 >= 64 && target.1 >= 64).then_some(target)
    }
}

pub(super) fn initial_window_size(
    remote: Size,
    scale: u32,
    monitor: Option<PhysicalSize<u32>>,
    automatic: bool,
) -> PhysicalSize<u32> {
    let requested = PhysicalSize::new(
        remote.0.saturating_mul(scale.max(1)),
        remote.1.saturating_mul(scale.max(1)),
    );
    if let (true, Some(monitor)) = (automatic, monitor) {
        if monitor.width > 0 && monitor.height > 0 {
            return PhysicalSize::new(
                requested.width.min(monitor.width),
                requested.height.min(monitor.height),
            );
        }
    }
    requested
}

/// The window for a screen that stays its own size: that size, magnified,
/// or -- when that is more than nine tenths of the monitor either way --
/// the largest window of the screen's shape that fits in that, which the
/// screen is then shrunk to fill.
pub(super) fn fit_window_size(
    remote: Size,
    scale: u32,
    monitor: Option<PhysicalSize<u32>>,
) -> PhysicalSize<u32> {
    let want = (
        remote.0.saturating_mul(scale.max(1)),
        remote.1.saturating_mul(scale.max(1)),
    );
    let Some(m) = monitor.filter(|m| m.width > 0 && m.height > 0) else {
        return PhysicalSize::new(want.0, want.1);
    };
    let room = (m.width * 9 / 10, m.height * 9 / 10);
    if want.0 <= room.0 && want.1 <= room.1 || want.0 == 0 || want.1 == 0 {
        return PhysicalSize::new(want.0, want.1);
    }
    let ratio = (f64::from(room.0) / f64::from(want.0)).min(f64::from(room.1) / f64::from(want.1));
    PhysicalSize::new(
        ((f64::from(want.0) * ratio) as u32).max(1),
        ((f64::from(want.1) * ratio) as u32).max(1),
    )
}

/// A Windows desktop's first window: four fifths of the monitor each way,
/// in its pixels, since Windows is asked to be whatever size the window is.
/// Without a monitor to go by, 1280x800.
pub(super) fn rdp_window_size(monitor: Option<PhysicalSize<u32>>) -> PhysicalSize<u32> {
    match monitor {
        Some(m) if m.width >= 400 && m.height >= 400 => {
            PhysicalSize::new((m.width * 4 / 5) & !1, (m.height * 4 / 5) & !1)
        }
        _ => PhysicalSize::new(1280, 800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_desktop_opens_most_of_the_monitor() {
        assert_eq!(
            rdp_window_size(Some(PhysicalSize::new(3024, 1964))),
            PhysicalSize::new(2418, 1570),
            "a 2x laptop: its pixels, which Windows draws at 200%"
        );
        assert_eq!(
            rdp_window_size(Some(PhysicalSize::new(1921, 1081))),
            PhysicalSize::new(1536, 864)
        );
        assert_eq!(rdp_window_size(None), PhysicalSize::new(1280, 800));
    }

    #[test]
    fn a_fixed_screen_opens_at_its_size_or_shrunk_to_fit_the_monitor() {
        let laptop = Some(PhysicalSize::new(3024, 1964));
        assert_eq!(
            fit_window_size((1920, 1080), 1, laptop),
            PhysicalSize::new(1920, 1080),
            "fits: its own size"
        );
        assert_eq!(
            fit_window_size((5120, 2880), 1, laptop),
            PhysicalSize::new(2721, 1530),
            "a 5K Mac: nine tenths of the laptop's width, its shape kept"
        );
        assert_eq!(
            fit_window_size((1024, 768), 2, laptop),
            PhysicalSize::new(2048, 1536),
            "magnified, where that fits"
        );
        assert_eq!(
            fit_window_size((5120, 2880), 1, None),
            PhysicalSize::new(5120, 2880)
        );
    }

    #[test]
    fn a_late_desktop_resize_is_corrected_after_an_earlier_request_completed() {
        let now = Instant::now();
        let target = (1728, 1084);
        let mut sync = ResizeSync::default();
        sync.viewport_changed(target, now);
        assert_eq!(
            sync.take_due(now + RESIZE_DEBOUNCE, (1920, 1080)),
            Some(target)
        );
        sync.remote_changed(target, target, now + RESIZE_DEBOUNCE);
        assert!(!sync.is_pending());
        let later = now + RESIZE_DEBOUNCE * 2;
        sync.remote_changed(target, (4096, 2160), later);
        assert_eq!(sync.take_due(later, (4096, 2160)), None);
        assert_eq!(
            sync.take_due(later + RESIZE_DEBOUNCE, (4096, 2160)),
            Some(target)
        );
    }

    #[test]
    fn a_clamped_reply_does_not_cause_an_endless_resize_exchange() {
        let now = Instant::now();
        let target = (2560, 1440);
        let limit = (1600, 1200);
        let mut sync = ResizeSync::default();
        sync.remote_changed(target, limit, now);
        assert_eq!(sync.take_due(now + RESIZE_DEBOUNCE, limit), Some(target));
        for n in 2..10 {
            let later = now + RESIZE_DEBOUNCE * n;
            sync.remote_changed(target, limit, later);
            assert!(!sync.is_pending());
            assert_eq!(sync.take_due(later + RESIZE_DEBOUNCE, limit), None);
        }
        // A user resize or reconnect gives the same target a fresh attempt.
        sync.viewport_changed(target, now);
        assert_eq!(sync.take_due(now + RESIZE_DEBOUNCE, limit), Some(target));
    }

    #[test]
    fn a_successful_resize_allows_a_later_desktop_change_to_be_corrected_again() {
        let now = Instant::now();
        let target = (1000, 700);
        let other = (1600, 1200);
        let mut sync = ResizeSync::default();
        for n in 0..3 {
            let later = now + RESIZE_DEBOUNCE * (n * 2);
            sync.remote_changed(target, other, later);
            assert_eq!(sync.take_due(later + RESIZE_DEBOUNCE, other), Some(target));
            sync.remote_changed(target, target, later + RESIZE_DEBOUNCE);
        }
    }

    #[test]
    fn server_events_do_not_postpone_the_latest_viewport_request() {
        let now = Instant::now();
        let target = (1200, 800);
        let mut sync = ResizeSync::default();
        sync.viewport_changed((1000, 700), now);
        let later = now + RESIZE_DEBOUNCE;
        sync.viewport_changed(target, later);
        sync.remote_changed(target, (4096, 2160), later + RESIZE_DEBOUNCE / 2);
        assert_eq!(
            sync.take_due(later + RESIZE_DEBOUNCE, (4096, 2160)),
            Some(target)
        );
    }

    #[test]
    fn minimized_or_already_matched_viewports_do_not_send_requests() {
        let now = Instant::now();
        let mut sync = ResizeSync::default();
        for target in [(0, 0), (32, 700), (800, 600)] {
            sync.viewport_changed(target, now);
            assert_eq!(sync.take_due(now + RESIZE_DEBOUNCE, (800, 600)), None);
            assert!(!sync.is_pending());
        }
    }

    #[test]
    fn automatic_initial_windows_fit_the_monitor_at_the_chosen_scale() {
        assert_eq!(
            initial_window_size((4096, 2160), 2, Some(PhysicalSize::new(3456, 2234)), true),
            PhysicalSize::new(3456, 2234)
        );
        assert_eq!(
            initial_window_size((800, 600), 1, Some(PhysicalSize::new(1920, 1080)), true),
            PhysicalSize::new(800, 600)
        );
        assert_eq!(
            initial_window_size((4096, 2160), 2, Some(PhysicalSize::new(3456, 2234)), false),
            PhysicalSize::new(8192, 4320)
        );
        assert_eq!(
            initial_window_size((800, 600), 2, None, true),
            PhysicalSize::new(1600, 1200)
        );
    }
}
