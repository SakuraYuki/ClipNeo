use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub(super) struct Wheel(Rc<Cell<Pacing>>);

#[derive(Clone, Copy, Default)]
struct Pacing {
    pending: bool,
    due: Option<Instant>,
}

impl Wheel {
    pub(super) fn handler(&self, list: ListState, view: EntityId) -> Div {
        let wheel = self.clone();
        // Handle only wheel events. Clicks and thumb drags still reach the rows and scrollbar.
        div()
            .absolute()
            .inset_0()
            .on_scroll(move |event, window, cx| {
                cx.stop_propagation();
                let y = list.scroll_px_offset_for_scrollbar().y;
                let next = (y + event.delta.pixel_delta(px(20.)).y)
                    .clamp(-list.max_offset_for_scrollbar().y, px(0.));
                if next == y {
                    return;
                }
                list.set_offset_from_scrollbar(point(px(0.), next));
                let mut pacing = wheel.0.get();
                if !pacing.pending {
                    pacing.pending = true;
                    wheel.0.set(pacing);
                    wheel.clone().schedule(list.clone(), y, view, window);
                }
            })
    }

    // Notifying inside a wheel event makes GPUI keep presenting the same bitmap
    // at display rate, even after scrolling stops. Invalidate on frame boundaries.
    fn schedule(self, list: ListState, from: Pixels, view: EntityId, window: &Window) {
        window.on_next_frame(move |window, cx| {
            let mut pacing = self.0.get();
            let distance = (list.scroll_px_offset_for_scrollbar().y - from).abs();
            if distance > px(0.) {
                if !pacing.ready(Instant::now(), distance) {
                    self.schedule(list, from, view, window);
                    return;
                }
                cx.notify(view);
            }
            pacing.pending = false;
            self.0.set(pacing);
        });
    }
}

impl Pacing {
    fn ready(&mut self, now: Instant, distance: Pixels) -> bool {
        const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);
        let due = self.due.unwrap_or(now);
        // Don't miss a whole tick on 60 Hz screens for sub-millisecond scheduling jitter.
        let early = due.saturating_duration_since(now) > Duration::from_millis(1);
        // Fast gestures can use the next refresh once they cover a compact row.
        if early && distance < px(30.) {
            return false;
        }
        // Carry fractional frames across refresh ticks on 90/144 Hz displays.
        let base = if early || now >= due + FRAME {
            now
        } else {
            due
        };
        self.due = Some(base + FRAME);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Instant, Pacing, px};

    #[test]
    fn slow_scroll_keeps_sixty_frames_on_a_high_refresh_display() {
        let mut pacing = Pacing::default();
        let start = Instant::now();
        let frames = (0..144)
            .filter(|tick| {
                pacing.ready(start + Duration::from_secs_f64(*tick as f64 / 144.), px(4.))
            })
            .count();
        assert_eq!(frames, 60);
    }

    #[test]
    fn fast_scroll_and_resuming_after_idle_do_not_wait() {
        let mut pacing = Pacing::default();
        let start = Instant::now();
        assert!(pacing.ready(start, px(1.)));
        let next = start + Duration::from_millis(7);
        assert!(!pacing.ready(next, px(3.)));
        assert!(pacing.ready(next, px(32.)));
        assert!(pacing.ready(next + Duration::from_secs(1), px(1.)));
    }
}
