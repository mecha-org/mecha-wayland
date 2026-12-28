//! Choosing a member by where its box is.

use std::cmp::Ordering;

use geometry::{Point, Rect};

use crate::group::Arrangement;
use crate::intent::NavDirection;

pub(crate) fn center(r: Rect) -> Point {
    Point::new(r.x() + r.width() / 2.0, r.y() + r.height() / 2.0)
}

/// A box as its extent along a direction, growing that way, and across it.
#[derive(Clone, Copy)]
struct Extent {
    along: (f32, f32),
    across: (f32, f32),
}

impl Extent {
    fn new(r: Rect, direction: NavDirection) -> Self {
        let (x, y) = ((r.x(), r.right()), (r.y(), r.bottom()));
        let flip = |(near, far): (f32, f32)| (-far, -near);
        let (along, across) = match direction {
            NavDirection::Right => (x, y),
            NavDirection::Left => (flip(x), y),
            NavDirection::Down => (y, x),
            NavDirection::Up => (flip(y), x),
        };
        Self { along, across }
    }
}

/// The distance between two spans; zero when they meet.
fn gap(a: (f32, f32), b: (f32, f32)) -> f32 {
    (b.0 - a.1).max(a.0 - b.1).max(0.0)
}

/// The distance between the middles of two spans.
fn offset(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 + a.1) - (b.0 + b.1)).abs() / 2.0
}

/// Whether two spans share more than an edge.
fn overlap(a: (f32, f32), b: (f32, f32)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The index of the lowest score, the first of equals. Compared by the
/// first number, then the next.
fn lowest<const N: usize>(scores: impl Iterator<Item = (usize, [f32; N])>) -> Option<usize> {
    scores
        .min_by(|(_, a), (_, b)| {
            let mut pairs = a.iter().zip(b).map(|(a, b)| a.total_cmp(b));
            pairs.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
        })
        .map(|(i, _)| i)
}

/// The box to go to in `direction` out of `from`, preferring one level
/// with `aim`: the focused item, where `from` is it or the group it is
/// leaving.
///
/// A candidate reaches further that way at both edges. Then, by
/// `arrangement`:
/// - a row or a column only goes along itself, to the next box however the
///   boxes are aligned, and one edge may be level: a button over the end of a
///   text field is after it;
/// - a grid's sideways moves only go to boxes level with `from`;
/// - otherwise one off to the side that also overlaps `from` along the
///   direction is beside it, not that way.
pub(crate) fn toward(
    arrangement: Arrangement,
    direction: NavDirection,
    from: Rect,
    aim: Rect,
    boxes: &[Rect],
) -> Option<usize> {
    let sideways = matches!(direction, NavDirection::Left | NavDirection::Right);
    let in_line = match arrangement {
        Arrangement::Row if sideways => true,
        Arrangement::Column if !sideways => true,
        Arrangement::Row | Arrangement::Column => return None,
        Arrangement::Grid | Arrangement::Geometric => false,
    };
    let from = Extent::new(from, direction);
    let aim = Extent::new(aim, direction);
    lowest(boxes.iter().enumerate().filter_map(|(i, &r)| {
        let to = Extent::new(r, direction);
        let (near, far) = (to.along.0 - from.along.0, to.along.1 - from.along.1);
        let further = if in_line {
            near >= 0.0 && far >= 0.0 && near + far > 0.0
        } else {
            near > 0.0 && far > 0.0
        };
        if !further {
            return None;
        }
        let ahead = gap(from.along, to.along);
        // Boxes that overlap are told apart by their middles.
        let middles = offset(from.along, to.along);
        if in_line {
            return Some((i, [ahead, middles, 0.0]));
        }
        let level = overlap(from.across, to.across);
        let must_be_level = arrangement == Arrangement::Grid && sideways;
        if !level && (must_be_level || overlap(from.along, to.along)) {
            return None;
        }
        // A step to the side costs double: a move should look straight.
        let distance = ahead + 2.0 * gap(aim.across, to.across);
        Some((i, [distance, offset(aim.across, to.across), middles]))
    }))
}

/// The box nearest to `from`.
pub(crate) fn nearest(from: Rect, boxes: &[Rect]) -> Option<usize> {
    let of = |r| Extent::new(r, NavDirection::Right);
    let from = of(from);
    lowest(boxes.iter().enumerate().map(|(i, &r)| {
        let to = of(r);
        let gaps = gap(from.along, to.along).hypot(gap(from.across, to.across));
        let offsets = offset(from.along, to.along).hypot(offset(from.across, to.across));
        (i, [gaps, offsets])
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use NavDirection::{Down, Left, Right, Up};

    fn go(direction: NavDirection, from: Rect, boxes: &[Rect]) -> Option<usize> {
        toward(Arrangement::Geometric, direction, from, from, boxes)
    }

    #[test]
    fn picks_the_nearest_that_way() {
        let mid = Rect::new(100.0, 100.0, 50.0, 50.0);
        let boxes = [
            mid,
            Rect::new(200.0, 100.0, 50.0, 50.0),
            Rect::new(300.0, 100.0, 50.0, 50.0),
            Rect::new(0.0, 100.0, 50.0, 50.0),
            Rect::new(100.0, 0.0, 50.0, 50.0),
        ];
        assert_eq!(go(Right, mid, &boxes), Some(1));
        assert_eq!(go(Left, mid, &boxes), Some(3));
        assert_eq!(go(Up, mid, &boxes), Some(4));
        assert_eq!(go(Down, mid, &boxes), None);
    }

    #[test]
    fn a_level_box_beats_a_nearer_one_off_to_the_side() {
        let from = Rect::new(0.0, 0.0, 50.0, 50.0);
        let boxes = [
            Rect::new(60.0, 80.0, 50.0, 50.0),
            Rect::new(100.0, 0.0, 50.0, 50.0),
        ];
        assert_eq!(go(Right, from, &boxes), Some(1));
        assert_eq!(go(Right, from, &boxes[..1]), Some(0), "better than none");
    }

    #[test]
    fn a_box_below_and_a_little_right_is_not_right() {
        let from = Rect::new(0.0, 0.0, 100.0, 50.0);
        let below = [Rect::new(50.0, 60.0, 100.0, 50.0)];
        assert_eq!(go(Right, from, &below), None);
        assert_eq!(go(Down, from, &below), Some(0));
    }

    #[test]
    fn leaving_a_group_lands_level_with_the_item() {
        let group = Rect::new(0.0, 0.0, 100.0, 300.0);
        let item = Rect::new(0.0, 200.0, 100.0, 50.0);
        let boxes = [
            Rect::new(110.0, 0.0, 50.0, 50.0),
            Rect::new(110.0, 200.0, 50.0, 50.0),
        ];
        assert_eq!(
            toward(Arrangement::Geometric, Right, group, item, &boxes),
            Some(1)
        );
    }

    /// `n` 50×50 boxes in rows of `columns`, `gap` apart.
    fn tiles(n: usize, columns: usize, gap: f32) -> Vec<Rect> {
        let at = |k: usize| k as f32 * (50.0 + gap);
        (0..n)
            .map(|i| Rect::new(at(i % columns), at(i / columns), 50.0, 50.0))
            .collect()
    }

    #[test]
    fn a_grid_stops_at_its_edges_and_reaches_a_short_last_row() {
        // 0 1 2
        // 3 4
        for gap in [0.0, 8.0] {
            let boxes = tiles(5, 3, gap);
            let step = |i: usize, d| toward(Arrangement::Grid, d, boxes[i], boxes[i], &boxes);
            assert_eq!(step(0, Right), Some(1));
            assert_eq!(step(2, Right), None);
            assert_eq!(step(3, Left), None);
            assert_eq!(step(4, Right), None, "2 is right of it, a row up");
            assert_eq!(step(1, Down), Some(4));
            assert_eq!(step(2, Down), Some(4), "nothing below it, but a row there");
            assert_eq!(step(4, Down), None);
            assert_eq!(step(4, Up), Some(1));
            assert_eq!(step(1, Up), None);
        }
    }

    #[test]
    fn a_row_takes_the_next_box_and_only_goes_sideways() {
        // Overlapping like fanned cards, unevenly aligned.
        let boxes = [
            Rect::new(0.0, 0.0, 100.0, 50.0),
            Rect::new(40.0, 60.0, 100.0, 50.0),
            Rect::new(80.0, 0.0, 100.0, 50.0),
        ];
        let step = |i: usize, d| toward(Arrangement::Row, d, boxes[i], boxes[i], &boxes);
        assert_eq!(step(0, Right), Some(1));
        assert_eq!(step(1, Right), Some(2));
        assert_eq!(step(2, Left), Some(1));
        assert_eq!(step(0, Down), None);
        let step = |i: usize, d| toward(Arrangement::Column, d, boxes[i], boxes[i], &boxes);
        assert_eq!(step(0, Down), Some(1));
        assert_eq!(step(0, Right), None);
    }

    #[test]
    fn a_box_over_the_end_of_another_is_after_it_in_a_row() {
        let boxes = [
            Rect::new(0.0, 0.0, 200.0, 40.0),
            Rect::new(160.0, 0.0, 40.0, 40.0),
        ];
        let step = |i: usize, d| toward(Arrangement::Row, d, boxes[i], boxes[i], &boxes);
        assert_eq!((step(0, Right), step(1, Right)), (Some(1), None));
        assert_eq!((step(1, Left), step(0, Left)), (Some(0), None));
    }

    #[test]
    fn nearest_goes_by_edges_then_middles() {
        let from = Rect::new(100.0, 100.0, 10.0, 10.0);
        let boxes = [
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Rect::new(90.0, 120.0, 100.0, 10.0),
            Rect::new(95.0, 120.0, 20.0, 10.0),
        ];
        assert_eq!(nearest(from, &boxes), Some(2));
        assert_eq!(nearest(from, &[]), None);
    }
}
