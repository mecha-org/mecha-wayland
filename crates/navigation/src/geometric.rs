//! Choosing a member by where its box is.

use geometry::{Point, Rect};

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

/// The index of the lowest score, the first of equals. Compared by the
/// first number, then the second.
fn lowest(scores: impl Iterator<Item = (usize, (f32, f32))>) -> Option<usize> {
    scores
        .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(i, _)| i)
}

/// The box to go to in `direction` out of `from`, preferring one level
/// with `aim`: the focused item, where `from` is it or the group it is
/// leaving.
///
/// A candidate reaches further that way at both edges. One off to the side
/// that also overlaps `from` along the direction is beside it, not that
/// way.
pub(crate) fn toward(
    direction: NavDirection,
    from: Rect,
    aim: Rect,
    boxes: &[Rect],
) -> Option<usize> {
    let from = Extent::new(from, direction);
    let aim = Extent::new(aim, direction);
    lowest(boxes.iter().enumerate().filter_map(|(i, &r)| {
        let to = Extent::new(r, direction);
        let further = to.along.0 > from.along.0 && to.along.1 > from.along.1;
        let beside = to.along.0 < from.along.1 && gap(from.across, to.across) > 0.0;
        // A step to the side costs double: a move should look straight.
        let distance = gap(from.along, to.along) + 2.0 * gap(aim.across, to.across);
        (further && !beside).then_some((i, (distance, offset(aim.across, to.across))))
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
        (i, (gaps, offsets))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use NavDirection::{Down, Left, Right, Up};

    fn go(direction: NavDirection, from: Rect, boxes: &[Rect]) -> Option<usize> {
        toward(direction, from, from, boxes)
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
        assert_eq!(toward(Right, group, item, &boxes), Some(1));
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
