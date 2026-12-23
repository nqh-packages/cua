// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Where to aim a pointer at an element: a point that is on screen inside the
//! element, scrolled into view first when its scroll area hides it.
//!
//! An accessibility frame says where an element is laid out, not whether it is
//! visible: a table row far down a list reports a point below its window. An
//! event sent there reaches nothing, or another control, and still looks sent.

use std::time::{Duration, Instant};

use core_foundation::base::{CFRelease, CFTypeRef};

use super::bindings::{
    copy_element_attr, copy_number_attr, copy_string_attr, element_at_screen_position,
    element_screen_rect, kAXErrorSuccess, perform_action, set_number_attr, AXUIElementRef,
};
use super::reveal_scroll::intersect;
use crate::fast_path_guard::is_self_or_ancestor;

type Rect = [f64; 4];

/// Ancestors searched for scroll areas.
const MAX_ASCENT: usize = 40;
/// How long a scroll may take to show in the element's frame.
const SETTLE: Duration = Duration::from_millis(400);
const SETTLE_POLL: Duration = Duration::from_millis(20);

/// A point to click, and whether the element was scrolled into view for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Aim {
    pub x: f64,
    pub y: f64,
    pub scrolled: bool,
}

fn center([x, y, w, h]: Rect) -> (f64, f64) {
    (x + w / 2.0, y + h / 2.0)
}

fn contains([x, y, w, h]: Rect, (px, py): (f64, f64)) -> bool {
    px >= x && px <= x + w && py >= y && py <= y + h
}

/// The element's center when it is inside every rectangle that clips it.
fn unclipped_center(element: Rect, clips: &[Rect]) -> Option<(f64, f64)> {
    let point = center(element);
    clips
        .iter()
        .all(|clip| contains(*clip, point))
        .then_some(point)
}

/// The center of the part of the element left by every clip.
fn clipped_center(element: Rect, clips: &[Rect]) -> Option<(f64, f64)> {
    clips
        .iter()
        .try_fold(element, |part, clip| intersect(part, *clip))
        .map(center)
}

/// Scroll bar value (0 to 1) that brings an element's middle to `target`,
/// from where the middle was at two values: `(value, middle)`. Measuring the
/// movement needs no content size, which AppKit does not report. `None` when
/// the element did not move.
fn bar_value(first: (f64, f64), second: (f64, f64), target: f64) -> Option<f64> {
    let per_unit = (second.1 - first.1) / (second.0 - first.0);
    (per_unit.is_finite() && per_unit.abs() > 1.0)
        .then(|| (first.0 + (target - first.1) / per_unit).clamp(0.0, 1.0))
}

struct ScrollAreas(Vec<AXUIElementRef>);

impl Drop for ScrollAreas {
    fn drop(&mut self) {
        for area in &self.0 {
            unsafe { CFRelease(*area as CFTypeRef) };
        }
    }
}

/// Scroll areas around `element`, nearest first.
unsafe fn scroll_areas(element: AXUIElementRef) -> ScrollAreas {
    let mut areas = ScrollAreas(Vec::new());
    let mut current = copy_element_attr(element, "AXParent");
    for _ in 0..MAX_ASCENT {
        let Some(parent) = current else { break };
        let role = copy_string_attr(parent, "AXRole").unwrap_or_default();
        current = copy_element_attr(parent, "AXParent");
        if role == "AXScrollArea" {
            areas.0.push(parent);
        } else {
            CFRelease(parent as CFTypeRef);
        }
        if role == "AXWindow" {
            break;
        }
    }
    if let Some(rest) = current {
        CFRelease(rest as CFTypeRef);
    }
    areas
}

unsafe fn clips(areas: &ScrollAreas, window: Rect) -> Vec<Rect> {
    areas
        .0
        .iter()
        .filter_map(|area| element_screen_rect(*area))
        .chain(std::iter::once(window))
        .collect()
}

/// Whether something else in the app takes a click at `point`: a table header
/// over the row under it, for example. An unanswered hit test covers nothing.
unsafe fn covered(pid: i32, element: AXUIElementRef, (x, y): (f64, f64)) -> bool {
    let Some(hit) = element_at_screen_position(pid, x, y) else {
        return false;
    };
    let related = is_self_or_ancestor(hit, element) || is_self_or_ancestor(element, hit);
    CFRelease(hit as CFTypeRef);
    !related
}

/// The element's middle along `axis` once it differs from `before`, or its
/// last reading when it stays.
unsafe fn middle_after(element: AXUIElementRef, axis: usize, before: f64) -> Option<f64> {
    let deadline = Instant::now() + SETTLE;
    loop {
        let rect = element_screen_rect(element)?;
        let middle = rect[axis] + rect[axis + 2] / 2.0;
        if (middle - before).abs() > 0.5 || Instant::now() >= deadline {
            return Some(middle);
        }
        std::thread::sleep(SETTLE_POLL);
    }
}

/// Move one scroll area so the element is in the middle of it.
unsafe fn scroll_area_to(area: AXUIElementRef, element: AXUIElementRef) {
    let (Some(view), Some(rect)) = (element_screen_rect(area), element_screen_rect(element)) else {
        return;
    };
    let point = [center(rect).0, center(rect).1];
    let hidden =
        [0, 1].map(|axis| point[axis] < view[axis] || point[axis] > view[axis] + view[axis + 2]);
    for (name, axis) in [("AXVerticalScrollBar", 1), ("AXHorizontalScrollBar", 0)] {
        // With nothing hidden, something covers the element: move it from
        // under that.
        if !hidden[axis] && hidden.contains(&true) {
            continue;
        }
        let Some(bar) = copy_element_attr(area, name) else {
            continue;
        };
        if let Some(value) = copy_number_attr(bar, "AXValue") {
            let trial = if value < 0.5 { 1.0 } else { 0.0 };
            set_number_attr(bar, "AXValue", trial);
            let target = view[axis] + view[axis + 2] / 2.0;
            let settled = middle_after(element, axis, point[axis])
                .and_then(|moved| bar_value((value, point[axis]), (trial, moved), target))
                .unwrap_or(value);
            set_number_attr(bar, "AXValue", settled);
        }
        CFRelease(bar as CFTypeRef);
    }
}

/// Aim at `element` in the window whose frame is `window`. An element its
/// scroll area hides is scrolled into view first. `None` when no part of it
/// can be shown, so the caller sends nothing.
///
/// # Safety
///
/// `element` must be a valid, live `AXUIElementRef` for the duration of the call.
pub(crate) unsafe fn aim(pid: i32, element: AXUIElementRef, window: Rect) -> Option<Aim> {
    let areas = scroll_areas(element);
    let visible = || {
        let point = unclipped_center(element_screen_rect(element)?, &clips(&areas, window))?;
        (!covered(pid, element, point)).then_some(point)
    };
    if let Some((x, y)) = visible() {
        return Some(Aim {
            x,
            y,
            scrolled: false,
        });
    }

    // Web content scrolls itself; AppKit rejects the action but takes a scroll
    // bar position.
    if perform_action(element, "AXScrollToVisible") != kAXErrorSuccess {
        for area in &areas.0 {
            scroll_area_to(*area, element);
        }
    }
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some((x, y)) = visible() {
            return Some(Aim {
                x,
                y,
                scrolled: true,
            });
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(SETTLE_POLL);
    }
    clipped_center(element_screen_rect(element)?, &clips(&areas, window)).map(|(x, y)| Aim {
        x,
        y,
        scrolled: false,
    })
}

/// [`aim`] in window `window_id`, or the reason nothing can be sent.
///
/// # Safety
///
/// As [`aim`].
pub(crate) unsafe fn aim_in_window(
    pid: i32,
    window_id: u32,
    element: AXUIElementRef,
    named: &str,
) -> anyhow::Result<Aim> {
    let bounds = crate::windows::window_bounds_by_id(window_id).ok_or_else(|| {
        anyhow::anyhow!("window {window_id} has no frame to aim in; nothing was sent to {named}")
    })?;
    aim(
        pid,
        element,
        [bounds.x, bounds.y, bounds.width, bounds.height],
    )
    .ok_or_else(|| {
        anyhow::anyhow!(
            "{named} is not visible in its window and could not be scrolled into view; nothing \
             was sent. Scroll its list with `scroll`, read the window again and retry"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = [100.0, 50.0, 800.0, 600.0];
    const LIST: Rect = [400.0, 100.0, 240.0, 270.0];

    #[test]
    fn a_row_scrolled_out_of_its_list_has_no_center_to_click() {
        let shown = [410.0, 200.0, 200.0, 24.0];
        assert_eq!(
            unclipped_center(shown, &[LIST, WINDOW]),
            Some((510.0, 212.0))
        );
        // Inside the window but below the list, over another control.
        let below_list = [410.0, 420.0, 200.0, 24.0];
        assert_eq!(unclipped_center(below_list, &[LIST, WINDOW]), None);
        assert_eq!(clipped_center(below_list, &[LIST, WINDOW]), None);
        // Below the window itself.
        assert_eq!(
            unclipped_center([410.0, 1_110.0, 200.0, 24.0], &[WINDOW]),
            None
        );
    }

    #[test]
    fn an_element_larger_than_its_view_is_clicked_in_the_part_that_shows() {
        let tall = [400.0, 300.0, 240.0, 2_000.0];
        assert_eq!(unclipped_center(tall, &[LIST, WINDOW]), None);
        assert_eq!(clipped_center(tall, &[LIST, WINDOW]), Some((520.0, 335.0)));
    }

    #[test]
    fn the_scroll_bar_value_comes_from_how_far_the_element_moved() {
        // A row at 1122 with the bar at 0 moves up 1192 points by the end.
        let value = bar_value((0.0, 1_122.0), (1.0, -70.0), 247.0).unwrap();
        assert!((1_122.0 - value * 1_192.0 - 247.0).abs() < 0.001);
        // Read from the other end, the answer is the same.
        let back = bar_value((1.0, -70.0), (0.0, 1_122.0), 247.0).unwrap();
        assert!((back - value).abs() < 1e-9);
        // The first and last rows stop at the ends of the list.
        assert_eq!(bar_value((0.5, 0.0), (1.0, -596.0), 5_000.0), Some(0.0));
        assert_eq!(bar_value((0.0, 1_300.0), (1.0, 108.0), 0.0), Some(1.0));
        // A list that does not scroll it.
        assert_eq!(bar_value((0.0, 500.0), (1.0, 500.0), 247.0), None);
    }
}
