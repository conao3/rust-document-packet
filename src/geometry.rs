//! Placement of overlays in unrotated PDF user space.

use image::metadata::Orientation;

use crate::{manifest::CoordinateSpace, pdf::PageInspection};

type Point = [f64; 2];

const VISIBLE_TOLERANCE: f64 = 0.005;

/// A PDF transformation matrix `[a b c d e f]`.
pub(crate) type Matrix = [f64; 6];

/// Maps manifest coordinates to unrotated PDF user space.
pub(crate) struct Frame {
    x_axis: Point,
    y_axis: Point,
    origin: Point,
    /// User space units per manifest unit.
    pub(crate) scale: f64,
}

impl Frame {
    pub(crate) fn new(space: CoordinateSpace, page: &PageInspection) -> Self {
        let [left, bottom, right, top] = page.visible_box();
        let (x_axis, y_axis, origin) = match (space, page.rotation.rem_euclid(360)) {
            (CoordinateSpace::User, _) => {
                return Self {
                    x_axis: [1.0, 0.0],
                    y_axis: [0.0, 1.0],
                    origin: [0.0, 0.0],
                    scale: 1.0,
                };
            }
            (CoordinateSpace::Display, 90) => ([0.0, 1.0], [-1.0, 0.0], [right, bottom]),
            (CoordinateSpace::Display, 180) => ([-1.0, 0.0], [0.0, -1.0], [right, top]),
            (CoordinateSpace::Display, 270) => ([0.0, -1.0], [1.0, 0.0], [left, top]),
            (CoordinateSpace::Display, _) => ([1.0, 0.0], [0.0, 1.0], [left, bottom]),
        };
        Self {
            x_axis,
            y_axis,
            origin,
            scale: 1.0 / page.user_unit(),
        }
    }

    fn point(&self, [x, y]: Point) -> Point {
        let (x, y) = (x * self.scale, y * self.scale);
        [0, 1].map(|axis| self.origin[axis] + self.x_axis[axis] * x + self.y_axis[axis] * y)
    }

    /// The text matrix for a baseline that starts at `start`.
    pub(crate) fn text_matrix(&self, start: Point) -> Matrix {
        let [e, f] = self.point(start);
        [
            self.x_axis[0],
            self.x_axis[1],
            self.y_axis[0],
            self.y_axis[1],
            e,
            f,
        ]
    }

    /// The matrix that draws the stored image unit square upright in the rectangle.
    pub(crate) fn image_matrix(
        &self,
        [x, y, width, height]: [f64; 4],
        orientation: Orientation,
    ) -> Matrix {
        let corner = |u: f64, v: f64| {
            let (u, v) = match orientation {
                Orientation::NoTransforms => (u, v),
                Orientation::FlipHorizontal => (1.0 - u, v),
                Orientation::Rotate180 => (1.0 - u, 1.0 - v),
                Orientation::FlipVertical => (u, 1.0 - v),
                Orientation::Rotate90FlipH => (1.0 - v, 1.0 - u),
                Orientation::Rotate90 => (v, 1.0 - u),
                Orientation::Rotate270FlipH => (v, u),
                Orientation::Rotate270 => (1.0 - v, u),
            };
            self.point([x + u * width, y + v * height])
        };
        let origin = corner(0.0, 0.0);
        let right = corner(1.0, 0.0);
        let top = corner(0.0, 1.0);
        [
            right[0] - origin[0],
            right[1] - origin[1],
            top[0] - origin[0],
            top[1] - origin[1],
            origin[0],
            origin[1],
        ]
    }

    /// Describes how the rectangle leaves the visible page area, if it does.
    pub(crate) fn visibility_problem(
        &self,
        [x, y, width, height]: [f64; 4],
        page: &PageInspection,
    ) -> Option<&'static str> {
        let first = self.point([x, y]);
        let second = self.point([x + width, y + height]);
        let visible = page.visible_box();
        let axes = [0, 1].map(|axis| {
            let low = first[axis].min(second[axis]);
            let high = first[axis].max(second[axis]);
            let (visible_low, visible_high) = (visible[axis], visible[axis + 2]);
            (
                high <= visible_low || low >= visible_high,
                low < visible_low - VISIBLE_TOLERANCE || high > visible_high + VISIBLE_TOLERANCE,
            )
        });
        if axes.iter().any(|(outside, _)| *outside) {
            Some("lies outside the VisibleBox")
        } else if axes.iter().any(|(_, crosses)| *crosses) {
            Some("extends beyond the VisibleBox")
        } else {
            None
        }
    }
}

/// Formats a number with four decimal places and without a negative zero.
pub(crate) fn number(value: f64) -> String {
    let text = format!("{value:.4}");
    if text == "-0.0000" {
        "0.0000".to_string()
    } else {
        text
    }
}

pub(crate) fn matrix_operands(matrix: Matrix) -> String {
    matrix.map(number).join(" ")
}
