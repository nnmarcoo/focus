use crate::scanner::ButtonInfo;
use egui::StrokeKind;
use enigo::{Button, Coordinate, Direction, Enigo, Mouse, Settings};

const HINT_KEYS: &[char] = &[
    'a', 's', 'd', 'f', 'j', 'k', 'l', 'g', 'h', 'q', 'w', 'e', 'r', 'u', 'i', 'o', 'p', 'z',
    'x', 'c', 'v', 'b', 'n', 'm',
];

pub fn assign_labels(count: usize) -> Vec<String> {
    let n = HINT_KEYS.len();
    if count <= n {
        HINT_KEYS[..count].iter().map(|c| c.to_string()).collect()
    } else {
        (0..count)
            .map(|i| format!("{}{}", HINT_KEYS[(i / n) % n], HINT_KEYS[i % n]))
            .collect()
    }
}

pub struct FocusApp {
    hints: Vec<(String, ButtonInfo)>,
    typed: String,
}

impl FocusApp {
    pub fn new(_cc: &eframe::CreationContext, hints: Vec<(String, ButtonInfo)>) -> Self {
        Self { hints, typed: String::new() }
    }
}

impl eframe::App for FocusApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut close = false;

        ctx.input(|i| {
            for event in &i.events {
                match event {
                    egui::Event::Text(t) => {
                        for ch in t.chars() {
                            if HINT_KEYS.contains(&ch) {
                                self.typed.push(ch);
                            }
                        }
                    }
                    egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => {
                        close = true;
                    }
                    egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => {
                        self.typed.pop();
                    }
                    _ => {}
                }
            }
        });

        if !self.typed.is_empty() {
            if let Some((_, btn)) = self.hints.iter().find(|(label, _)| label == &self.typed) {
                let cx = btn.x + btn.width / 2;
                let cy = btn.y + btn.height / 2;
                if let Ok(mut enigo) = Enigo::new(&Settings::default()) {
                    let _ = enigo.move_mouse(cx, cy, Coordinate::Abs);
                    let _ = enigo.button(Button::Left, Direction::Click);
                }
                close = true;
            }
        }

        if close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("hints"),
        ));

        // AT-SPI on Wayland returns logical pixels; egui also uses logical pixels.
        let ppp = ctx.pixels_per_point();
        let _ = ppp;
        let scale = 1.0;
        eprintln!("focus: pixels_per_point={ppp}  viewport={:?}", ctx.viewport_rect());
        let typed_len = self.typed.len();
        let char_w = ctx.fonts_mut(|f| f.glyph_width(&egui::FontId::monospace(12.0), 'a'));

        for (label, btn) in &self.hints {
            let matches = label.starts_with(&self.typed);

            let btn_rect = egui::Rect::from_min_size(
                egui::pos2(btn.x as f32 * scale, btn.y as f32 * scale),
                egui::vec2(btn.width as f32 * scale, btn.height as f32 * scale),
            );

            if !matches {
                painter.rect_filled(
                    btn_rect,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(0, 0, 0, 80),
                );
                continue;
            }

            painter.rect_filled(
                btn_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(255, 200, 0, 30),
            );

            let badge_w = label.len() as f32 * char_w + 12.0;
            let badge_rect = egui::Rect::from_min_size(
                btn_rect.min + egui::vec2(2.0, 2.0),
                egui::vec2(badge_w, 20.0),
            );

            painter.rect_filled(badge_rect, 3.0, egui::Color32::from_rgb(230, 180, 0));
            painter.rect_stroke(
                badge_rect,
                3.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 90, 0)),
                StrokeKind::Middle,
            );

            let typed_part = &label[..typed_len.min(label.len())];
            let remaining = &label[typed_len.min(label.len())..];
            let font = egui::FontId::monospace(12.0);
            let origin = badge_rect.min + egui::vec2(6.0, 4.0);

            if !typed_part.is_empty() {
                painter.text(
                    origin,
                    egui::Align2::LEFT_TOP,
                    typed_part,
                    font.clone(),
                    egui::Color32::from_rgb(140, 100, 0),
                );
            }
            painter.text(
                origin + egui::vec2(typed_part.len() as f32 * char_w, 0.0),
                egui::Align2::LEFT_TOP,
                remaining,
                font,
                egui::Color32::BLACK,
            );

            // Button name shown beneath the badge for diagnosis.
            if !btn.name.is_empty() && btn.name != "<unnamed>" {
                painter.text(
                    badge_rect.left_bottom() + egui::vec2(0.0, 2.0),
                    egui::Align2::LEFT_TOP,
                    &btn.name,
                    egui::FontId::proportional(10.0),
                    egui::Color32::WHITE,
                );
            }
        }

        if !self.typed.is_empty() {
            let screen = ctx.viewport_rect();
            let bar_w = (self.typed.len() as f32 * 14.0 + 24.0).max(80.0);
            let bar_rect = egui::Rect::from_center_size(
                egui::pos2(screen.center().x, screen.bottom() - 30.0),
                egui::vec2(bar_w, 28.0),
            );
            painter.rect_filled(bar_rect, 6.0, egui::Color32::from_rgb(30, 30, 30));
            painter.text(
                bar_rect.center(),
                egui::Align2::CENTER_CENTER,
                &self.typed,
                egui::FontId::monospace(16.0),
                egui::Color32::YELLOW,
            );
        }

        ctx.request_repaint();
    }
}
