use super::Rect;
use serde::{Deserialize, Serialize};

/// An integer point in room or screen coordinates. Serialized as `[x, y]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Point(pub i32, pub i32);

impl Point {
    pub fn x(&self) -> i32 {
        self.0
    }
    pub fn y(&self) -> i32 {
        self.1
    }
}

/// A simple polygon (list of points). Serialized as `[[x,y], ...]`.
pub type Polygon = Vec<Point>;

/// The smallest rectangle around the points (`None` for none).
pub fn bounds(poly: &[Point]) -> Option<Rect> {
    let (x0, x1) = (poly.iter().map(|p| p.0).min()?, poly.iter().map(|p| p.0).max()?);
    let (y0, y1) = (poly.iter().map(|p| p.1).min()?, poly.iter().map(|p| p.1).max()?);
    Some(Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

/// The area enclosed by the points (shoelace formula; self-intersections cancel out).
pub fn polygon_area(poly: &[Point]) -> i64 {
    let n = poly.len();
    let twice: i64 = (0..n)
        .map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            a.0 as i64 * b.1 as i64 - b.0 as i64 * a.1 as i64
        })
        .sum();
    twice.abs() / 2
}

/// Even-odd point-in-polygon test using pixel centers.
pub fn point_in_polygon(poly: &[Point], x: f32, y: f32) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = (poly[i].0 as f32, poly[i].1 as f32);
        let (xj, yj) = (poly[j].0 as f32, poly[j].1 as f32);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_contains() {
        let sq = vec![Point(0, 0), Point(10, 0), Point(10, 10), Point(0, 10)];
        assert!(point_in_polygon(&sq, 5.0, 5.0));
        assert!(!point_in_polygon(&sq, 11.0, 5.0));
        let concave = vec![Point(0, 0), Point(10, 0), Point(10, 10), Point(5, 3), Point(0, 10)];
        assert!(!point_in_polygon(&concave, 5.0, 8.0));
        assert!(point_in_polygon(&concave, 2.0, 2.0));
        assert_eq!(bounds(&concave), Some(Rect::new(0, 0, 11, 11)));
        assert_eq!(bounds(&[]), None);
    }

    #[test]
    fn areas() {
        assert_eq!(polygon_area(&[Point(0, 0), Point(10, 0), Point(10, 10), Point(0, 10)]), 100);
        assert_eq!(polygon_area(&[Point(0, 10), Point(10, 10), Point(10, 0), Point(0, 0)]), 100);
        assert_eq!(polygon_area(&[Point(0, 0), Point(4, 0)]), 0);
        assert_eq!(polygon_area(&[]), 0);
    }
}
