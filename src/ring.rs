//! The rings: the folder being viewed in the middle, what it holds on the
//! first ring, what those hold on the next, and so on (`LEVELS` deep). Each
//! arc spans its share of its parent, starting at the top, clockwise,
//! biggest first. Hue follows the angle, so a folder and what it holds share
//! a color; outer rings are lighter, files paler.

use crate::tree::Id;
use crate::tree::Kind;
use crate::tree::Tree;
use egui::Color32;
use egui::Mesh;
use egui::Pos2;
use egui::Rect;
use egui::Shape;
use egui::Stroke;
use egui::ecolor::HsvaGamma;
use egui::epaint::PathShape;
use egui::vec2;
use std::f32::consts::TAU;

pub const LEVELS: usize = 4;
/// Arcs thinner than this (radians, about 0.6°) are not drawn: they would
/// be a hairline.
const MIN_ANGLE: f32 = 0.011;
/// One vertex every this many radians along an arc.
const STEP: f32 = 0.025;

pub struct Segment {
    pub id: Id,
    pub depth: usize,
    pub a0: f32,
    pub a1: f32,
    pub color: Color32,
}

pub enum Hit {
    Center,
    Segment(usize),
}

pub struct Ring {
    pub center: Pos2,
    /// Radius of the middle circle.
    pub hole: f32,
    pub width: f32,
    pub segments: Vec<Segment>,
}

pub fn color(angle: f32, depth: usize, file: bool) -> Color32 {
    let hue = (angle / TAU).rem_euclid(1.0);
    let d = depth as f32;
    // Deeper: a little paler and lighter, still clearly colored.
    let (s, v) = if file { (0.12, 0.62 + 0.03 * d) } else { (0.52 - 0.06 * d, 0.80 + 0.03 * d) };
    HsvaGamma { h: hue, s, v, a: 1.0 }.into()
}

impl Ring {
    pub fn layout(tree: &Tree, view: Id, rect: Rect) -> Ring {
        let radius = rect.width().min(rect.height()) / 2.0 - 8.0;
        let hole = radius * 0.24;
        let mut ring = Ring { center: rect.center(), hole, width: (radius - hole) / LEVELS as f32, segments: Vec::new() };
        ring.add(tree, view, 0, 0.0, TAU);
        ring
    }

    fn add(&mut self, tree: &Tree, parent: Id, depth: usize, a0: f32, a1: f32) {
        let total = tree.node(parent).size;
        if total == 0 {
            return;
        }
        let mut at = a0;
        for &kid in tree.children(parent) {
            let node = tree.node(kid);
            let span = (a1 - a0) * (node.size as f64 / total as f64) as f32;
            if span < MIN_ANGLE {
                // Biggest first: the rest are smaller still.
                break;
            }
            let file = node.kind == Kind::File;
            self.segments.push(Segment { id: kid, depth, a0: at, a1: at + span, color: color(at + span / 2.0, depth, file) });
            if !file && depth + 1 < LEVELS {
                self.add(tree, kid, depth + 1, at, at + span);
            }
            at += span;
        }
    }

    fn point(&self, angle: f32, r: f32) -> Pos2 {
        self.center + vec2(angle.sin(), -angle.cos()) * r
    }

    fn radii(&self, depth: usize) -> (f32, f32) {
        let r0 = self.hole + 2.0 + depth as f32 * self.width;
        (r0, r0 + self.width - 2.0)
    }

    pub fn hit(&self, p: Pos2) -> Option<Hit> {
        let d = p - self.center;
        let r = d.length();
        if r <= self.hole {
            return Some(Hit::Center);
        }
        let angle = d.x.atan2(-d.y).rem_euclid(TAU);
        self.segments
            .iter()
            .position(|s| {
                let (r0, r1) = self.radii(s.depth);
                r >= r0 && r <= r1 + 2.0 && angle >= s.a0 && angle < s.a1
            })
            .map(Hit::Segment)
    }

    fn outline(&self, s: &Segment) -> Vec<Pos2> {
        let (r0, r1) = self.radii(s.depth);
        let steps = ((s.a1 - s.a0) / STEP).ceil().max(1.0) as usize;
        let mut points = Vec::with_capacity(2 * steps + 2);
        for i in 0..=steps {
            points.push(self.point(s.a0 + (s.a1 - s.a0) * i as f32 / steps as f32, r1));
        }
        for i in (0..=steps).rev() {
            points.push(self.point(s.a0 + (s.a1 - s.a0) * i as f32 / steps as f32, r0));
        }
        points
    }

    /// `hovered`: that arc lighter and outlined; `gap`: the background, for
    /// the thin lines between arcs.
    /// `fading`: arcs being removed, drawn `fade` (0-1) of the way to the
    /// background.
    pub fn paint(&self, painter: &egui::Painter, hovered: Option<Id>, gap: Color32, outline: Color32, fading: &std::collections::HashSet<Id>, fade: f32) {
        let mut mesh = Mesh::default();
        let mut lines = Vec::new();
        for s in &self.segments {
            let (r0, r1) = self.radii(s.depth);
            let color = if hovered == Some(s.id) { lighten(s.color) } else { s.color };
            let color = if fading.contains(&s.id) { mix(color, gap, fade) } else { color };
            let steps = ((s.a1 - s.a0) / STEP).ceil().max(1.0) as usize;
            let base = mesh.vertices.len() as u32;
            for i in 0..=steps {
                let a = s.a0 + (s.a1 - s.a0) * i as f32 / steps as f32;
                mesh.colored_vertex(self.point(a, r0), color);
                mesh.colored_vertex(self.point(a, r1), color);
            }
            for i in 0..steps as u32 {
                let k = base + 2 * i;
                mesh.add_triangle(k, k + 1, k + 2);
                mesh.add_triangle(k + 1, k + 3, k + 2);
            }
            // The edge, in the background color: separates arcs and smooths
            // the mesh's jagged border.
            lines.push(Shape::Path(PathShape::closed_line(self.outline(s), Stroke::new(1.0, gap))));
        }
        painter.add(Shape::mesh(mesh));
        painter.extend(lines);
        if let Some(s) = self.segments.iter().find(|s| Some(s.id) == hovered) {
            painter.add(Shape::Path(PathShape::closed_line(self.outline(s), Stroke::new(1.5, outline))));
        }
    }

    pub fn rect(&self) -> Rect {
        let r = self.hole + LEVELS as f32 * self.width;
        Rect::from_center_size(self.center, vec2(2.0 * r, 2.0 * r))
    }
}

pub fn lighten(c: Color32) -> Color32 {
    let mut h = HsvaGamma::from(c);
    h.v = (h.v + 0.12).min(1.0);
    h.s *= 0.8;
    h.into()
}

/// `a` moved `t` (0-1) of the way to `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}
