//! Window resizes settle before sending; divider drags send only their final grid.

use super::model::GridSize;
use std::time::{Duration, Instant};

pub(super) const DEBOUNCE: Duration = Duration::from_millis(100);

pub(super) fn due(
    pending: &mut Option<(GridSize, Instant)>,
    desired: GridSize,
    changed: bool,
    dragging: bool,
    released: bool,
    now: Instant,
) -> bool {
    if dragging || !changed {
        *pending = None;
        return false;
    }
    let since = match *pending {
        Some((size, since)) if size == desired => since,
        _ => {
            *pending = Some((desired, now));
            now
        }
    };
    if released || now.duration_since(since) >= DEBOUNCE {
        *pending = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divider_drag_never_sends_even_when_paused_then_release_sends_once() {
        let now = Instant::now();
        let desired = GridSize { cols: 40, rows: 20 };
        let mut pending = Some((desired, now));
        for second in 1..5 {
            assert!(!due(&mut pending, desired, true, true, false, now + Duration::from_secs(second)));
        }
        assert!(pending.is_none());
        assert!(due(&mut pending, desired, true, false, true, now + Duration::from_secs(5)));
        assert!(!due(&mut pending, desired, false, false, false, now + Duration::from_secs(6)));
    }

    #[test]
    fn window_resize_keeps_debounce_and_resets_on_each_grid_change() {
        let now = Instant::now();
        let a = GridSize { cols: 40, rows: 20 };
        let b = GridSize { cols: 50, rows: 20 };
        let mut pending = None;
        assert!(!due(&mut pending, a, true, false, false, now));
        assert!(!due(&mut pending, b, true, false, false, now + DEBOUNCE));
        assert!(!due(&mut pending, b, true, false, false, now + DEBOUNCE + Duration::from_millis(99)));
        assert!(due(&mut pending, b, true, false, false, now + DEBOUNCE * 2));
    }
}
