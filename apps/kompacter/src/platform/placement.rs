//! Where the panel opens: against the bar that holds Kompacter's tray icon (a taskbar,
//! panel or menu bar on any edge of the screen), worked out from where the icon or the
//! click on it is. No system calls here, so every system's placement is tested anywhere.

use serde::{Deserialize, Serialize};

use super::{Anchor, At};

/// A screen rectangle in physical pixels: left, top, right, bottom (right and bottom
/// are just outside it).
pub type Rect = (i32, i32, i32, i32);

/// The screen edge a bar runs along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Bottom,
    Top,
    Left,
    Right,
}

/// Where along the bar the panel opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Along {
    /// Centred on this coordinate (x for a top or bottom bar, y for a side one): the
    /// middle of the icon.
    Centre(i32),
    /// In the corner at the left or top end of the bar.
    Start,
    /// In the corner at the right or bottom end of the bar.
    End,
}

/// Where the tray icon was last seen, kept across restarts so the first open after a
/// start goes beside it too, before the shell has said or the icon has been clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraySpot {
    /// The icon's bounds, or the point clicked on it as a one-pixel rectangle.
    pub at: Rect,
    /// `at` is the icon's bounds from the shell, not a click.
    pub exact: bool,
    /// The monitor it was on: once the screens change, the spot is ignored.
    pub monitor: Rect,
}

impl TraySpot {
    /// Far enough from `old` to save again: new bounds, another monitor, or a click more
    /// than a tray icon away (clicks on the same icon land a few pixels apart).
    pub fn moved_from(&self, old: &TraySpot) -> bool {
        if self.exact != old.exact || self.monitor != old.monitor {
            return true;
        }
        if self.exact {
            return self.at != old.at;
        }
        let (a, b) = (centre(self.at), centre(old.at));
        (a.0 - b.0).abs() > 32 || (a.1 - b.1).abs() > 32
    }

    /// The panel beside this spot, on its monitor as it is now.
    pub fn anchor(&self, extra: &[Rect], work: Rect, scale: f64) -> Option<Anchor> {
        if self.exact {
            at_icon(self.at, extra, self.monitor, work, scale)
        } else {
            near_point(centre(self.at), extra, self.monitor, work, scale)
        }
    }
}

pub fn centre(r: Rect) -> (i32, i32) {
    (r.0 + (r.2 - r.0) / 2, r.1 + (r.3 - r.1) / 2)
}

/// A square of `half` pixels around a point: a click's stand-in for the icon under it.
pub fn around((x, y): (i32, i32), half: i32) -> Rect {
    (x - half, y - half, x + half, y + half)
}

/// The edge whose bar holds this point. A bar that reserves screen space leaves the
/// point outside the work area; one that doesn't (auto-hidden, or a shell that keeps the
/// whole screen free) is the screen edge nearest the point.
pub fn edge_of((x, y): (i32, i32), monitor: Rect, work: Rect) -> Edge {
    let outside = [
        (Edge::Bottom, y - (work.3 - 1)),
        (Edge::Top, work.1 - y),
        (Edge::Right, x - (work.2 - 1)),
        (Edge::Left, work.0 - x),
    ];
    let beyond = outside.into_iter().filter(|&(_, d)| d > 0).fold(
        None,
        |best: Option<(Edge, i32)>, (edge, d)| match best {
            Some((_, b)) if b >= d => best,
            _ => Some((edge, d)),
        },
    );
    if let Some((edge, _)) = beyond {
        return edge;
    }
    [
        (Edge::Bottom, monitor.3 - 1 - y),
        (Edge::Top, y - monitor.1),
        (Edge::Right, monitor.2 - 1 - x),
        (Edge::Left, x - monitor.0),
    ]
    .into_iter()
    .min_by_key(|&(_, d)| d)
    .map_or(Edge::Bottom, |(edge, _)| edge)
}

/// The corner of the bar on the same side as the point: the end (right or bottom) half
/// of the screen or the start half.
pub fn half(edge: Edge, (x, y): (i32, i32), monitor: Rect) -> Along {
    let (mx, my) = centre(monitor);
    let end = match edge {
        Edge::Bottom | Edge::Top => x >= mx,
        Edge::Left | Edge::Right => y >= my,
    };
    if end {
        Along::End
    } else {
        Along::Start
    }
}

/// The edge a bar runs along: at least half the monitor long, at most a quarter thick.
pub fn bar_edge(bar: Rect, monitor: Rect) -> Option<Edge> {
    let (w, h) = (bar.2 - bar.0, bar.3 - bar.1);
    let (mw, mh) = (monitor.2 - monitor.0, monitor.3 - monitor.1);
    let (cx, cy) = centre(bar);
    let (mx, my) = centre(monitor);
    if w <= 0 || h <= 0 {
        return None;
    }
    if w >= h {
        (w * 2 >= mw && h * 4 <= mh).then_some(if cy < my { Edge::Top } else { Edge::Bottom })
    } else {
        (h * 2 >= mh && w * 4 <= mw).then_some(if cx < mx { Edge::Left } else { Edge::Right })
    }
}

/// The edge with the widest bar the work area leaves out (bottom if none does).
pub fn widest_edge(monitor: Rect, work: Rect) -> Edge {
    [
        (Edge::Bottom, monitor.3 - work.3),
        (Edge::Top, work.1 - monitor.1),
        (Edge::Right, monitor.2 - work.2),
        (Edge::Left, work.0 - monitor.0),
    ]
    .into_iter()
    .fold(
        (Edge::Bottom, 0),
        |best, (edge, d)| {
            if d > best.1 {
                (edge, d)
            } else {
                best
            }
        },
    )
    .0
}

/// The panel against `edge` of the monitor's work area, at `along`. `bands` are things
/// on that bar the panel must stay clear of when the work area doesn't already leave
/// them out: the icon itself, or an auto-hidden taskbar.
pub fn anchor(
    edge: Edge,
    along: Along,
    bands: &[Rect],
    monitor: Rect,
    work: Rect,
    scale: f64,
) -> Option<Anchor> {
    let mut free = (
        monitor.0.max(work.0),
        monitor.1.max(work.1),
        monitor.2.min(work.2),
        monitor.3.min(work.3),
    );
    let (mx, my) = centre(monitor);
    for &(l, t, r, b) in bands {
        // A band on the bar: past the work area, or on an edge the work area doesn't
        // shrink from. Anything else (the "^" overflow above the taskbar) is left alone.
        match edge {
            Edge::Bottom if t > my && (b > work.3 || work.3 >= monitor.3) => {
                free.3 = free.3.min(t);
            }
            Edge::Top if b < my && (t < work.1 || work.1 <= monitor.1) => {
                free.1 = free.1.max(b);
            }
            Edge::Right if l > mx && (r > work.2 || work.2 >= monitor.2) => {
                free.2 = free.2.min(l);
            }
            Edge::Left if r < mx && (l < work.0 || work.0 <= monitor.0) => {
                free.0 = free.0.max(r);
            }
            _ => {}
        }
    }
    if free.0 >= free.2 || free.1 >= free.3 || !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let horizontal = |along| match along {
        Along::Centre(x) => x,
        Along::Start => free.0,
        Along::End => free.2,
    };
    let vertical = |along| match along {
        Along::Centre(y) => y,
        Along::Start => free.1,
        Along::End => free.3,
    };
    let at = match edge {
        Edge::Bottom => At::Above(horizontal(along)),
        Edge::Top => At::Below(horizontal(along)),
        Edge::Left => At::RightOf(vertical(along)),
        Edge::Right => At::LeftOf(vertical(along)),
    };
    Some(Anchor { free, scale, at })
}

/// The panel beside the icon at `icon`, centred on it.
pub fn at_icon(
    icon: Rect,
    extra: &[Rect],
    monitor: Rect,
    work: Rect,
    scale: f64,
) -> Option<Anchor> {
    let (x, y) = centre(icon);
    let edge = edge_of((x, y), monitor, work);
    let along = match edge {
        Edge::Bottom | Edge::Top => Along::Centre(x),
        Edge::Left | Edge::Right => Along::Centre(y),
    };
    let mut bands = vec![icon];
    bands.extend_from_slice(extra);
    anchor(edge, along, &bands, monitor, work, scale)
}

/// The panel in the corner of the bar nearest a point on it (a click on the icon, whose
/// exact bounds aren't known): centring on the click would sit a little off the icon.
pub fn near_point(
    point: (i32, i32),
    extra: &[Rect],
    monitor: Rect,
    work: Rect,
    scale: f64,
) -> Option<Anchor> {
    let edge = edge_of(point, monitor, work);
    // Half a tray icon (16 points) on either side of the click.
    let mut bands = vec![around(point, (16.0 * scale).round() as i32)];
    bands.extend_from_slice(extra);
    anchor(
        edge,
        half(edge, point, monitor),
        &bands,
        monitor,
        work,
        scale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = (0, 0, 1920, 1080);

    #[test]
    fn a_bottom_taskbar_opens_above_the_icon() {
        let work = (0, 0, 1920, 1032);
        let a = at_icon((1800, 1040, 1824, 1064), &[], SCREEN, work, 1.0).unwrap();
        assert_eq!(a.at, At::Above(1812));
        assert_eq!(a.free, work);
    }

    #[test]
    fn a_top_bar_that_reserves_no_space_opens_below_the_icon() {
        // A menu bar drawn over the screen: the work area is the whole screen.
        let a = at_icon((1000, 4, 1024, 28), &[], SCREEN, SCREEN, 1.0).unwrap();
        assert_eq!(a.at, At::Below(1012));
        assert_eq!(a.free, (0, 28, 1920, 1080));
    }

    #[test]
    fn a_top_taskbar_opens_below_the_icon() {
        let work = (0, 48, 1920, 1080);
        let a = at_icon((1800, 12, 1824, 36), &[], SCREEN, work, 1.0).unwrap();
        assert_eq!(a.at, At::Below(1812));
        assert_eq!(a.free, work);
    }

    #[test]
    fn side_taskbars_open_beside_the_icon() {
        let left = (48, 0, 1920, 1080);
        let a = at_icon((12, 1000, 36, 1024), &[], SCREEN, left, 1.0).unwrap();
        assert_eq!(a.at, At::RightOf(1012));
        assert_eq!(a.free, left);

        let right = (0, 0, 1872, 1080);
        let a = at_icon((1884, 1000, 1908, 1024), &[], SCREEN, right, 1.0).unwrap();
        assert_eq!(a.at, At::LeftOf(1012));
        assert_eq!(a.free, right);
    }

    #[test]
    fn an_icon_near_a_corner_belongs_to_the_bar_it_is_on() {
        // Right taskbar, icon at its bottom: closer to the bottom of the screen than
        // the bar is wide, but outside the work area on the right.
        let work = (0, 0, 1872, 1080);
        assert_eq!(edge_of((1896, 1066), SCREEN, work), Edge::Right);
        // And a bottom taskbar's icon at the far right.
        let work = (0, 0, 1920, 1032);
        assert_eq!(edge_of((1910, 1056), SCREEN, work), Edge::Bottom);
    }

    #[test]
    fn a_second_monitor_uses_its_own_coordinates() {
        let monitor = (-1920, 0, 0, 1080);
        let work = (-1920, 0, 0, 1040);
        let a = at_icon((-200, 1048, -176, 1072), &[], monitor, work, 1.0).unwrap();
        assert_eq!(a.at, At::Above(-188));
        assert_eq!(a.free, work);
    }

    #[test]
    fn the_overflow_above_the_taskbar_does_not_move_the_panel_up() {
        // The "^" overflow sits inside the work area, above a bottom taskbar.
        let work = (0, 0, 1920, 1032);
        let a = at_icon((1700, 960, 1724, 984), &[], SCREEN, work, 1.0).unwrap();
        assert_eq!(a.at, At::Above(1712));
        assert_eq!(a.free, work);
    }

    #[test]
    fn an_auto_hidden_taskbar_is_kept_clear_of() {
        let bar = (0, 1032, 1920, 1080);
        let a = at_icon((1800, 1040, 1824, 1064), &[bar], SCREEN, SCREEN, 1.0).unwrap();
        assert_eq!(a.free, (0, 0, 1920, 1032));
        let a = anchor(Edge::Bottom, Along::End, &[bar], SCREEN, SCREEN, 1.0).unwrap();
        assert_eq!(a.at, At::Above(1920));
        assert_eq!(a.free, (0, 0, 1920, 1032));
    }

    #[test]
    fn a_click_snaps_to_the_corner_on_its_side_of_the_bar() {
        // A click on a menu bar that reserves no space, in the right half.
        let a = near_point((1500, 14), &[], SCREEN, SCREEN, 1.0).unwrap();
        assert_eq!(a.at, At::Below(1920));
        assert_eq!(a.free, (0, 30, 1920, 1080));
        // In the left half.
        let a = near_point((300, 14), &[], SCREEN, SCREEN, 1.0).unwrap();
        assert_eq!(a.at, At::Below(0));
        // On a left taskbar, near the bottom.
        let a = near_point((20, 1000), &[], SCREEN, (48, 0, 1920, 1080), 1.0).unwrap();
        assert_eq!(a.at, At::RightOf(1080));
        assert_eq!(a.free, (48, 0, 1920, 1080));
    }

    #[test]
    fn the_widest_bar_wins_when_nothing_else_is_known() {
        assert_eq!(widest_edge(SCREEN, (0, 0, 1920, 1032)), Edge::Bottom);
        assert_eq!(widest_edge(SCREEN, (0, 32, 1920, 1080)), Edge::Top);
        assert_eq!(widest_edge(SCREEN, (0, 24, 1920, 1032)), Edge::Bottom);
        assert_eq!(widest_edge(SCREEN, (64, 0, 1920, 1080)), Edge::Left);
        assert_eq!(widest_edge(SCREEN, SCREEN), Edge::Bottom);
    }

    #[test]
    fn a_remembered_spot_opens_where_it_did_last_time() {
        let icon = TraySpot {
            at: (1000, 4, 1024, 28),
            exact: true,
            monitor: SCREEN,
        };
        assert_eq!(icon.anchor(&[], SCREEN, 1.0).unwrap().at, At::Below(1012));
        let click = TraySpot {
            at: (1500, 14, 1501, 15),
            exact: false,
            monitor: SCREEN,
        };
        assert_eq!(click.anchor(&[], SCREEN, 1.0).unwrap().at, At::Below(1920));
    }

    #[test]
    fn only_a_real_move_is_saved_again() {
        let click = |x, y| TraySpot {
            at: (x, y, x + 1, y + 1),
            exact: false,
            monitor: SCREEN,
        };
        assert!(!click(1500, 14).moved_from(&click(1510, 18)));
        assert!(click(1500, 14).moved_from(&click(1400, 14)));
        let icon = TraySpot {
            at: (1000, 4, 1024, 28),
            exact: true,
            monitor: SCREEN,
        };
        assert!(icon.moved_from(&click(1012, 16)));
        assert!(!icon.moved_from(&icon));
        let elsewhere = TraySpot {
            monitor: (1920, 0, 3840, 1080),
            ..icon
        };
        assert!(elsewhere.moved_from(&icon));
    }

    #[test]
    fn a_window_is_a_bar_only_when_it_runs_along_an_edge() {
        assert_eq!(bar_edge((0, 0, 1920, 32), SCREEN), Some(Edge::Top));
        assert_eq!(bar_edge((0, 1032, 1920, 1080), SCREEN), Some(Edge::Bottom));
        assert_eq!(bar_edge((0, 0, 48, 1080), SCREEN), Some(Edge::Left));
        assert_eq!(bar_edge((1872, 0, 1920, 1080), SCREEN), Some(Edge::Right));
        // A floating dock in the middle of the bottom, a hidden 0×0 window, a big window.
        assert_eq!(bar_edge((600, 1000, 1320, 1070), SCREEN), None);
        assert_eq!(bar_edge((0, 0, 0, 0), SCREEN), None);
        assert_eq!(bar_edge((0, 0, 1920, 600), SCREEN), None);
    }

    #[test]
    fn no_room_or_no_scale_gives_no_anchor() {
        assert!(anchor(Edge::Bottom, Along::End, &[], SCREEN, (0, 0, 0, 0), 1.0).is_none());
        assert!(anchor(Edge::Bottom, Along::End, &[], SCREEN, SCREEN, 0.0).is_none());
    }
}
