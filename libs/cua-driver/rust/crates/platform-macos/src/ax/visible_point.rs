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
    copy_element_attr, copy_string_attr, element_at_screen_position, element_screen_rect,
    kAXErrorSuccess, perform_action, set_number_attr, AXUIElementRef,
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

/// Scroll bar position (0 to 1) that puts the middle of `element` in the
/// middle of `view`, for content laid out from `content`. Each is a start and
/// a length along one axis. `None` when the content fits its view.
fn bar_position(content: (f64, f64), view: (f64, f64), element: (f64, f64)) -> Option<f64> {
    let travel = content.1 - view.1;
    (travel > 1.0).then(|| {
        let middle = element.0 + element.1 / 2.0 - content.0;
        ((middle - view.1 / 2.0) / travel).clamp(0.0, 1.0)
    })
}

/// A scroll area above the element, with its child the element is inside.
struct ScrollArea {
    area: AXUIElementRef,
    content: Option<Rect>,
}

struct ScrollAreas(Vec<ScrollArea>);

impl Drop for ScrollAreas {
    fn drop(&mut self) {
        for entry in &self.0 {
            unsafe { CFRelease(entry.area as CFTypeRef) };
        }
    }
}

/// Scroll areas around `element`, nearest first.
unsafe fn scroll_areas(element: AXUIElementRef) -> ScrollAreas {
    let mut areas = ScrollAreas(Vec::new());
    let mut child_rect = element_screen_rect(element);
    let mut current = copy_element_attr(element, "AXParent");
    for _ in 0..MAX_ASCENT {
        let Some(parent) = current else { break };
        let role = copy_string_attr(parent, "AXRole").unwrap_or_default();
        current = copy_element_attr(parent, "AXParent");
        let rect = element_screen_rect(parent);
        if role == "AXScrollArea" {
            areas.0.push(ScrollArea {
                area: parent,
                content: child_rect,
            });
        } else {
            CFRelease(parent as CFTypeRef);
        }
        if role == "AXWindow" {
            break;
        }
        child_rect = rect;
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
        .filter_map(|entry| element_screen_rect(entry.area))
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

/// Move one scroll area so the element is in the middle of it.
unsafe fn scroll_area_to(entry: &ScrollArea, element: AXUIElementRef) {
    let (Some(view), Some(content), Some(rect)) = (
        element_screen_rect(entry.area),
        entry.content,
        element_screen_rect(element),
    ) else {
        return;
    };
    let point = center(rect);
    let hidden_along = |axis: usize| {
        let at = [point.0, point.1][axis];
        at < view[axis] || at > view[axis] + view[axis + 2]
    };
    let nothing_hidden = !hidden_along(0) && !hidden_along(1);
    for (bar, axis) in [("AXVerticalScrollBar", 1), ("AXHorizontalScrollBar", 0)] {
        // With nothing hidden, something covers the element: move it from
        // under that.
        if !hidden_along(axis) && !nothing_hidden {
            continue;
        }
        let along = |r: Rect| (r[axis], r[axis + 2]);
        let Some(position) = bar_position(along(content), along(view), along(rect)) else {
            continue;
        };
        if let Some(bar) = copy_element_attr(entry.area, bar) {
            set_number_attr(bar, "AXValue", position);
            CFRelease(bar as CFTypeRef);
        }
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
        for entry in &areas.0 {
            scroll_area_to(entry, element);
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
    fn the_scroll_bar_position_centers_the_element_within_its_travel() {
        let (content, view) = ((139.0, 1_462.0), (112.0, 270.0));
        let position = bar_position(content, view, (1_110.0, 24.0)).unwrap();
        let shown_from = position * (1_462.0 - 270.0);
        let middle = 1_110.0 + 12.0 - 139.0;
        assert!((shown_from + 135.0 - middle).abs() < 0.001);
        assert_eq!(bar_position(content, view, (139.0, 24.0)), Some(0.0));
        assert_eq!(bar_position(content, view, (1_577.0, 24.0)), Some(1.0));
        assert_eq!(bar_position((0.0, 200.0), view, (10.0, 24.0)), None);
    }
}
