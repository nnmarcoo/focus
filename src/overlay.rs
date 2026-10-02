use crate::scanner::Element;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};
use std::sync::{Arc, Mutex};

const HINT_KEYS: &[u8] = b"asdfjklghqweruiopzxcvbnm";

const FONT_SIZE: f32 = 13.0;
const PAD_X: f32 = 4.0;
const BADGE_H: f32 = 18.0;
const BADGE_BG: Color32 = Color32::from_rgba_premultiplied(22, 24, 30, 240);
const BADGE_FG: Color32 = Color32::from_rgb(250, 250, 250);
const TYPED_FG: Color32 = Color32::from_rgb(110, 114, 124);
const ACCENT: Color32 = Color32::from_rgb(255, 184, 64);
const SHADOW: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 90);

const NOTCH: f32 = 5.0;
const AMBIGUITY_MARGIN: f32 = 12.0;
const CROWDED_WITHIN: f32 = 8.0;
const REFINE_PASSES: usize = 3;

pub fn assign_labels(count: usize) -> Vec<String> {
    let n = HINT_KEYS.len();
    let singles = (0..=n)
        .rev()
        .find(|&s| s + (n - s) * n >= count)
        .unwrap_or(0);
    let one = HINT_KEYS[..singles.min(count)]
        .iter()
        .map(|&c| char::from(c).to_string());
    let two = HINT_KEYS[singles..].iter().flat_map(|&p| {
        HINT_KEYS
            .iter()
            .map(move |&c| format!("{}{}", char::from(p), char::from(c)))
    });
    one.chain(two).take(count).collect()
}

struct Hint {
    keys: String,
    text: String,
    element: Element,
}

struct Placed {
    target: Rect,
    badge: Rect,
    displaced: bool,
}

pub struct FocusApp {
    hints: Vec<Hint>,
    typed: String,
    output_origin: Option<(i32, i32)>,
    selection: Arc<Mutex<Option<Element>>>,
    layout: Vec<Placed>,
}

impl FocusApp {
    pub fn new(
        elements: Vec<Element>,
        output_origin: Option<(i32, i32)>,
        selection: Arc<Mutex<Option<Element>>>,
    ) -> Self {
        let hints = assign_labels(elements.len())
            .into_iter()
            .zip(elements)
            .map(|(keys, element)| Hint {
                text: keys.to_ascii_uppercase(),
                keys,
                element,
            })
            .collect();
        Self {
            hints,
            typed: String::new(),
            output_origin,
            selection,
            layout: Vec::new(),
        }
    }

    fn to_screen(&self, ppp: f32, e: &Element) -> Rect {
        let (ox, oy, scale) = match self.output_origin {
            Some((ox, oy)) => (ox as f32, oy as f32, 1.0),
            None => (0.0, 0.0, 1.0 / ppp),
        };
        Rect::from_min_size(
            pos2((e.x as f32 - ox) * scale, (e.y as f32 - oy) * scale),
            vec2(e.width as f32 * scale, e.height as f32 * scale),
        )
    }

    fn visible(&self) -> impl Iterator<Item = (&Hint, &Placed)> {
        self.hints
            .iter()
            .zip(&self.layout)
            .filter(|(h, _)| h.keys.starts_with(&self.typed))
    }
}

impl eframe::App for FocusApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut close = false;
        ctx.input(|i| {
            for event in &i.events {
                match event {
                    egui::Event::Text(t) => self.typed.extend(
                        t.chars()
                            .map(|c| c.to_ascii_lowercase())
                            .filter(|c| c.is_ascii() && HINT_KEYS.contains(&(*c as u8))),
                    ),
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => close = true,
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } => {
                        self.typed.pop();
                    }
                    _ => {}
                }
            }
        });

        if !self.typed.is_empty() {
            if let Some(hit) = self.hints.iter().find(|h| h.keys == self.typed) {
                if let Ok(mut sel) = self.selection.lock() {
                    *sel = Some(hit.element.clone());
                }
                close = true;
            } else if !self.hints.iter().any(|h| h.keys.starts_with(&self.typed)) {
                self.typed.pop();
            }
        }
        if close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let screen = ctx.viewport_rect();
        let font = FontId::monospace(FONT_SIZE);

        if self.layout.len() != self.hints.len() {
            let char_w = ctx.fonts_mut(|f| f.glyph_width(&font, 'M'));
            let ppp = ctx.pixels_per_point();
            let targets: Vec<_> = self
                .hints
                .iter()
                .map(|h| self.to_screen(ppp, &h.element))
                .collect();
            let sizes: Vec<_> = self
                .hints
                .iter()
                .map(|h| vec2(h.keys.len() as f32 * char_w + PAD_X * 2.0, BADGE_H))
                .collect();
            self.layout = layout_badges(&targets, &sizes, screen);
        }
        if ctx.input(|i| i.key_down(egui::Key::Space)) {
            return;
        }

        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("hints"),
        ));
        let typed = self.typed.len();
        let outline = Stroke::new(
            1.5,
            ACCENT.gamma_multiply(if typed > 0 { 0.9 } else { 0.5 }),
        );

        for (_, placed) in self.visible() {
            if placed.displaced || typed > 0 {
                painter.rect_stroke(placed.target.expand(1.0), 3.0, outline, StrokeKind::Outside);
            }
        }
        for (hint, placed) in self.visible() {
            let badge = placed.badge;
            painter.rect_filled(badge.translate(vec2(0.0, 1.5)).expand(1.0), 5.0, SHADOW);
            painter.rect_filled(badge, 4.0, BADGE_BG);
            painter.rect_stroke(badge, 4.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);

            let mut job = LayoutJob::default();
            job.append(
                &hint.text[..typed],
                0.0,
                TextFormat::simple(font.clone(), TYPED_FG),
            );
            job.append(
                &hint.text[typed..],
                0.0,
                TextFormat::simple(font.clone(), BADGE_FG),
            );
            let galley = painter.layout_job(job);
            painter.galley(badge.center() - galley.size() / 2.0, galley, BADGE_FG);
        }

        if typed > 0 {
            let text = self.typed.to_ascii_uppercase();
            let bar = Rect::from_center_size(
                pos2(screen.center().x, screen.bottom() - 40.0),
                vec2((text.len() as f32 * 14.0 + 32.0).max(80.0), 32.0),
            );
            painter.rect_filled(bar.translate(vec2(0.0, 2.0)), 8.0, SHADOW);
            painter.rect_filled(bar, 8.0, BADGE_BG);
            painter.rect_stroke(bar, 8.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
            painter.text(
                bar.center(),
                egui::Align2::CENTER_CENTER,
                text,
                FontId::monospace(18.0),
                ACCENT,
            );
        }
    }
}

fn gap(a: &Rect, b: &Rect) -> f32 {
    let dx = (b.left() - a.right()).max(a.left() - b.right()).max(0.0);
    let dy = (b.top() - a.bottom()).max(a.top() - b.bottom()).max(0.0);
    dx.hypot(dy)
}

fn dist_to(p: Pos2, r: &Rect) -> f32 {
    let dx = (r.left() - p.x).max(p.x - r.right()).max(0.0);
    let dy = (r.top() - p.y).max(p.y - r.bottom()).max(0.0);
    dx.hypot(dy)
}

fn hidden(t: &Rect, b: &Rect) -> f32 {
    let o = t.intersect(*b);
    if o.is_positive() {
        o.area() / t.area().max(1.0)
    } else {
        0.0
    }
}

fn candidates(r: Rect, s: Vec2) -> [(Rect, f32); 12] {
    let at = |x: f32, y: f32| Rect::from_min_size(pos2(x, y), s);
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let (mid_x, mid_y) = (r.center().x - s.x / 2.0, r.center().y - s.y / 2.0);
    let (out_l, out_t) = (l - s.x + NOTCH, t - s.y + NOTCH);
    let (out_r, out_b) = (rt - NOTCH, b - NOTCH);
    [
        (at(out_l, out_t), 0.0),
        (at(mid_x, out_t), 0.2),
        (at(out_r, out_t), 0.3),
        (at(out_l, out_b), 0.4),
        (at(out_r, out_b), 0.5),
        (at(mid_x, out_b), 0.5),
        (at(out_l, mid_y), 0.6),
        (at(out_r, mid_y), 0.8),
        (at(l, out_t), 0.9),
        (at(l, out_b), 1.0),
        (at(l + 2.0, mid_y), 2.5),
        (Rect::from_center_size(r.center(), s), 4.0),
    ]
}

fn layout_badges(targets: &[Rect], sizes: &[Vec2], screen: Rect) -> Vec<Placed> {
    let n = targets.len();
    let cands: Vec<_> = targets
        .iter()
        .zip(sizes)
        .map(|(&t, &s)| candidates(t, s))
        .collect();
    let reach = sizes.iter().map(|s| s.x.max(s.y)).fold(0.0, f32::max) + AMBIGUITY_MARGIN;

    let mut by_x: Vec<usize> = (0..n).collect();
    by_x.sort_unstable_by(|&a, &b| targets[a].left().total_cmp(&targets[b].left()));
    let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (k, &i) in by_x.iter().enumerate() {
        for &j in &by_x[k + 1..] {
            if targets[j].left() - targets[i].right() > reach {
                break;
            }
            if gap(&targets[i], &targets[j]) <= reach {
                neighbours[i].push(j);
                neighbours[j].push(i);
            }
        }
    }

    let cost = |i: usize, b: &Rect, pref: f32, placed: &[Option<Rect>]| -> Option<f32> {
        if !screen.contains_rect(*b) {
            return None;
        }
        let center = b.center();
        let own = dist_to(center, &targets[i]);
        let mut c = pref + hidden(&targets[i], b) * 12.0;
        for &j in &neighbours[i] {
            if let Some(o) = placed[j] {
                if o.expand(1.0).intersects(*b) {
                    return None;
                }
                let g = gap(b, &o);
                if g < CROWDED_WITHIN {
                    c += (1.0 - g / CROWDED_WITHIN) * 2.0;
                }
            }
            let t = &targets[j];
            c += hidden(t, b) * 8.0;
            let lead = dist_to(center, t) - own;
            if lead < AMBIGUITY_MARGIN {
                c += (1.0 - lead / AMBIGUITY_MARGIN).min(2.0) * 4.0;
            }
        }
        Some(c)
    };
    let best = |i: usize, placed: &[Option<Rect>]| {
        cands[i]
            .iter()
            .filter_map(|&(b, pref)| Some((cost(i, &b, pref, placed)?, b, pref)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    };

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| targets[a].area().total_cmp(&targets[b].area()));

    let mut placed: Vec<Option<Rect>> = vec![None; n];
    let mut prefs = vec![f32::INFINITY; n];
    for &i in &order {
        let (badge, pref) = best(i, &placed).map_or_else(
            || (clamp_into(cands[i][0].0, screen), f32::INFINITY),
            |(_, b, p)| (b, p),
        );
        placed[i] = Some(badge);
        prefs[i] = pref;
    }
    for _ in 0..REFINE_PASSES {
        let mut moved = false;
        for &i in &order {
            let current = placed[i].take();
            let current_cost = current.and_then(|b| cost(i, &b, prefs[i], &placed));
            match (best(i, &placed), current_cost) {
                (Some((c, b, p)), Some(cc)) if c + 0.01 < cc => {
                    (placed[i], prefs[i], moved) = (Some(b), p, true)
                }
                (Some((_, b, p)), None) => (placed[i], prefs[i], moved) = (Some(b), p, true),
                _ => placed[i] = current,
            }
        }
        if !moved {
            break;
        }
    }

    targets
        .iter()
        .zip(placed)
        .map(|(&target, badge)| {
            let badge = badge.unwrap_or(target);
            Placed {
                target,
                badge,
                displaced: !target.contains(badge.center()),
            }
        })
        .collect()
}

fn clamp_into(r: Rect, screen: Rect) -> Rect {
    let dx = (screen.left() - r.left()).max(0.0) - (r.right() - screen.right()).max(0.0);
    let dy = (screen.top() - r.top()).max(0.0) - (r.bottom() - screen.bottom()).max(0.0);
    r.translate(vec2(dx, dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(targets: &[Rect]) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1280.0));
        let sizes = vec![vec2(24.0, BADGE_H); targets.len()];
        let placed = layout_badges(targets, &sizes, screen);
        for (i, p) in placed.iter().enumerate() {
            assert!(
                p.badge.intersects(targets[i]),
                "badge {i} detached from its element"
            );
            let own = dist_to(p.badge.center(), &targets[i]);
            for (j, t) in targets.iter().enumerate().filter(|&(j, _)| j != i) {
                assert!(
                    dist_to(p.badge.center(), t) > own,
                    "badge {i} is closer to element {j}"
                );
            }
            for q in &placed[i + 1..] {
                assert!(!p.badge.intersects(q.badge), "badges overlap");
            }
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(w, h))
    }

    #[test]
    fn toolbar_row() {
        check(
            &(0..12)
                .map(|i| rect(100.0 + i as f32 * 40.0, 600.0, 40.0, 40.0))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn stacked_rows() {
        check(
            &(0..15)
                .map(|i| rect(300.0, 200.0 + i as f32 * 36.0, 1200.0, 36.0))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn dense_grid() {
        check(
            &(0..64)
                .map(|i| {
                    rect(
                        400.0 + (i % 8) as f32 * 34.0,
                        300.0 + (i / 8) as f32 * 34.0,
                        32.0,
                        32.0,
                    )
                })
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn labels_are_prefix_free() {
        for count in [1, 24, 25, 100, 576] {
            let labels = assign_labels(count);
            assert_eq!(labels.len(), count);
            for a in &labels {
                assert_eq!(
                    labels.iter().filter(|b| b.starts_with(a.as_str())).count(),
                    1,
                    "{a} in {count}"
                );
            }
        }
    }
}
