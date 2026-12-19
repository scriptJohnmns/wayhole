use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Sense, Stroke, Vec2};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::PathBuf;
use wayhole_core::{PeerInfo, PeerTrustState, TransferState, TransferStatus};

use crate::breeze_theme::BreezePalette;

#[derive(Debug, Default)]
pub struct DropWidgetActions {
    pub files_to_send: Option<(String, Vec<PathBuf>)>,
    pub close_requested: bool,
}

/// Drop Widget flutuante no estilo KDE Plasma / Breeze applet.
pub fn render_drop_widget_ui(
    ctx: &egui::Context,
    pal: &BreezePalette,
    peers: &[PeerInfo],
    selected_peer_id: &mut Option<String>,
    transfers: &[TransferStatus],
    standalone: bool,
) -> DropWidgetActions {
    let mut actions = DropWidgetActions::default();

    let trusted: Vec<&PeerInfo> = peers
        .iter()
        .filter(|p| p.connected && p.trust == PeerTrustState::Trusted)
        .collect();

    if selected_peer_id
        .as_ref()
        .map(|id| !trusted.iter().any(|p| &p.peer_id == id))
        .unwrap_or(true)
    {
        *selected_peer_id = trusted.first().map(|p| p.peer_id.clone());
    }

    let hovered_count = ctx.input(|i| i.raw.hovered_files.len());
    let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|f| f.path.clone())
            .collect()
    });

    if !dropped_paths.is_empty() {
        if let Some(target) = selected_peer_id.clone() {
            actions.files_to_send = Some((target, dropped_paths));
        }
    }

    let hover_t = ctx.animate_bool_with_time(
        egui::Id::new("wayhole_drop_hover"),
        hovered_count > 0,
        0.16,
    );

    let active_transfer = transfers
        .iter()
        .find(|t| matches!(t.state, TransferState::InProgress | TransferState::Verifying));
    let recent_done = transfers
        .first()
        .filter(|t| t.state == TransferState::Completed);

    if hover_t > 0.01 || active_transfer.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }

    let bg = Color32::from_rgba_unmultiplied(pal.window_bg.r(), pal.window_bg.g(), pal.window_bg.b(), 242);
    let border_col = lerp_color(pal.border, pal.accent, hover_t);

    let frame = egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32 + hover_t * 0.5, border_col))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10));

    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        // Barra superior estilo plasmoid
        ui.horizontal(|ui| {
            let drag = ui.add(
                egui::Label::new(
                    egui::RichText::new("wayhole Drop")
                        .size(11.5)
                        .color(pal.text_muted),
                )
                .sense(Sense::drag()),
            );
            if drag.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("x").size(11.0).color(pal.text_muted))
                            .frame(false),
                    )
                    .clicked()
                {
                    if standalone {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        actions.close_requested = true;
                    }
                }
            });
        });

        ui.separator();

        // Área central arrastável com anel Breeze
        let size = Vec2::new(ui.available_width(), ui.available_height() - 24.0);
        let (rect, resp) = ui.allocate_exact_size(size.max(Vec2::splat(106.0)), Sense::drag());
        if resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let painter = ui.painter_at(rect);
        let center = rect.center();
        let radius = (rect.width().min(rect.height()) * 0.39).max(34.0) + hover_t * 4.0;
        let time = ctx.input(|i| i.time) as f32;

        painter.circle_filled(center, radius, pal.view_bg);
        painter.circle_stroke(center, radius, Stroke::new(1.5_f32, pal.separator));

        if let Some(tr) = active_transfer {
            let frac = if tr.total_bytes > 0 {
                (tr.bytes_transferred as f32 / tr.total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            draw_arc(
                &painter,
                center,
                radius,
                -FRAC_PI_2,
                -FRAC_PI_2 + TAU * frac,
                Stroke::new(2.5_f32, pal.accent),
                56,
            );
            let pct = (frac * 100.0).round() as u32;
            let main_txt = if tr.state == TransferState::Verifying {
                "BLAKE3".to_string()
            } else {
                format!("{pct}%")
            };
            painter.text(
                center - Vec2::new(0.0, 7.0),
                Align2::CENTER_CENTER,
                main_txt,
                FontId::proportional(15.0),
                pal.text,
            );
            painter.text(
                center + Vec2::new(0.0, 10.0),
                Align2::CENTER_CENTER,
                format_speed(tr.speed_bytes_per_sec),
                FontId::proportional(10.5),
                pal.text_muted,
            );
        } else {
            let angle = time * (0.65 + hover_t * 1.8);
            let span = TAU * (0.26 + hover_t * 0.38);
            let arc_col = lerp_color(pal.text_muted, pal.accent, hover_t.max(0.35));
            draw_arc(
                &painter,
                center,
                radius,
                angle,
                angle + span,
                Stroke::new(2.0_f32, arc_col),
                40,
            );

            if hovered_count > 0 {
                let txt = if trusted.is_empty() {
                    "Sem destino".to_string()
                } else {
                    format!("Soltar ({hovered_count})")
                };
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    txt,
                    FontId::proportional(12.5),
                    pal.accent,
                );
            } else if let Some(done) = recent_done {
                painter.text(
                    center - Vec2::new(0.0, 7.0),
                    Align2::CENTER_CENTER,
                    "Enviado",
                    FontId::proportional(12.0),
                    pal.positive,
                );
                painter.text(
                    center + Vec2::new(0.0, 9.0),
                    Align2::CENTER_CENTER,
                    truncate_name(&done.file_name, 15),
                    FontId::proportional(10.5),
                    pal.text_muted,
                );
            } else {
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    "Solte arquivos",
                    FontId::proportional(12.0),
                    pal.text_muted,
                );
            }
        }

        // Destino no rodapé
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            if trusted.is_empty() {
                ui.label(
                    egui::RichText::new("Sem peer conectado")
                        .size(11.0)
                        .color(pal.text_muted),
                );
            } else if trusted.len() == 1 {
                ui.label(
                    egui::RichText::new(&trusted[0].hostname)
                        .size(11.5)
                        .color(pal.text),
                );
            } else {
                let current_idx = trusted
                    .iter()
                    .position(|p| Some(&p.peer_id) == selected_peer_id.as_ref())
                    .unwrap_or(0);
                let label = format!(
                    "{} ({}/{})",
                    trusted[current_idx].hostname,
                    current_idx + 1,
                    trusted.len()
                );
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new(label).size(11.5).color(pal.text))
                            .frame(false),
                    )
                    .on_hover_text("Clique para trocar o destino")
                    .clicked()
                {
                    let next = (current_idx + 1) % trusted.len();
                    *selected_peer_id = Some(trusted[next].peer_id.clone());
                }
            }
        });
    });

    actions
}

fn draw_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    stroke: Stroke,
    segments: usize,
) {
    if segments < 2 {
        return;
    }
    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let a = start_angle + (end_angle - start_angle) * t;
        pts.push(Pos2::new(
            center.x + radius * a.cos(),
            center.y + radius * a.sin(),
        ));
    }
    painter.add(egui::Shape::line(pts, stroke));
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t) as u8,
        (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t) as u8,
        (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t) as u8,
        (a.a() as f32 + (b.a() as f32 - a.a() as f32) * t) as u8,
    )
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.1} MiB", b / MB)
    } else if b >= KB {
        format!("{:.0} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

fn truncate_name(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push_str("...");
        out
    }
}
