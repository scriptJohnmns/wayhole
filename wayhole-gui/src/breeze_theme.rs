use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// Paleta de cores inspirada no tema Qt / KDE Plasma Breeze.
/// Lê automaticamente `~/.config/kdeglobals` (respeitando Breeze Dark, Breeze Light
/// e a cor de destaque configurada no Plasma) com fallback para Breeze Dark oficial.
#[derive(Debug, Clone, Copy)]
pub struct BreezePalette {
    pub is_dark: bool,
    pub window_bg: Color32,
    pub view_bg: Color32,
    pub alt_view_bg: Color32,
    pub button_bg: Color32,
    pub button_hover_bg: Color32,
    pub border: Color32,
    pub separator: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub positive: Color32,
    pub warning: Color32,
    pub negative: Color32,
}

impl BreezePalette {
    /// Paleta oficial KDE Breeze Dark.
    pub fn breeze_dark() -> Self {
        Self {
            is_dark: true,
            window_bg: Color32::from_rgb(42, 46, 50),      // #2a2e32
            view_bg: Color32::from_rgb(27, 30, 32),        // #1b1e20
            alt_view_bg: Color32::from_rgb(35, 38, 41),    // #232629
            button_bg: Color32::from_rgb(49, 54, 59),      // #31363b
            button_hover_bg: Color32::from_rgb(58, 64, 70),
            border: Color32::from_rgb(77, 83, 89),         // #4d5359
            separator: Color32::from_rgb(61, 66, 71),
            text: Color32::from_rgb(252, 252, 252),        // #fcfcfc
            text_muted: Color32::from_rgb(161, 169, 177),  // #a1a9b1
            accent: Color32::from_rgb(61, 174, 233),       // #3daee9
            accent_text: Color32::from_rgb(252, 252, 252),
            positive: Color32::from_rgb(39, 174, 96),      // #27ae60
            warning: Color32::from_rgb(246, 116, 0),       // #f67400
            negative: Color32::from_rgb(218, 68, 83),      // #da4453
        }
    }

    /// Paleta oficial KDE Breeze Light.
    pub fn breeze_light() -> Self {
        Self {
            is_dark: false,
            window_bg: Color32::from_rgb(239, 240, 241),   // #eff0f1
            view_bg: Color32::from_rgb(252, 252, 252),     // #fcfcfc
            alt_view_bg: Color32::from_rgb(245, 246, 247),
            button_bg: Color32::from_rgb(252, 252, 252),
            button_hover_bg: Color32::from_rgb(235, 244, 250),
            border: Color32::from_rgb(188, 193, 199),
            separator: Color32::from_rgb(214, 218, 222),
            text: Color32::from_rgb(35, 38, 41),           // #232629
            text_muted: Color32::from_rgb(112, 125, 138),
            accent: Color32::from_rgb(61, 174, 233),       // #3daee9
            accent_text: Color32::from_rgb(255, 255, 255),
            positive: Color32::from_rgb(39, 174, 96),
            warning: Color32::from_rgb(246, 116, 0),
            negative: Color32::from_rgb(218, 68, 83),
        }
    }

    /// Carrega automaticamente o esquema ativo do KDE Plasma (`~/.config/kdeglobals`),
    /// caindo para Breeze Dark caso não exista ou não seja legível.
    pub fn load_from_kde_or_default() -> Self {
        let Some(cfg_dir) = dirs_config_path() else {
            return Self::breeze_dark();
        };
        let kdeglobals = cfg_dir.join("kdeglobals");
        let Ok(content) = fs::read_to_string(&kdeglobals) else {
            return Self::breeze_dark();
        };

        let sections = parse_ini_sections(&content);

        let win_bg = get_rgb(&sections, "Colors:Window", "BackgroundNormal");
        let is_dark = win_bg.map(is_dark_color).unwrap_or(true);
        let mut pal = if is_dark {
            Self::breeze_dark()
        } else {
            Self::breeze_light()
        };

        if let Some(c) = win_bg {
            pal.window_bg = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:View", "BackgroundNormal") {
            pal.view_bg = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:View", "BackgroundAlternate") {
            pal.alt_view_bg = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:Button", "BackgroundNormal") {
            pal.button_bg = c;
            pal.button_hover_bg = adjust_brightness(c, if is_dark { 10 } else { -8 });
        }
        if let Some(c) = get_rgb(&sections, "Colors:Window", "ForegroundNormal") {
            pal.text = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:Window", "ForegroundInactive") {
            pal.text_muted = c;
        }
        if let Some(c) = get_rgb(&sections, "General", "AccentColor")
            .or_else(|| get_rgb(&sections, "Colors:Selection", "BackgroundNormal"))
        {
            pal.accent = c;
            pal.accent_text = if is_dark_color(c) {
                Color32::from_rgb(252, 252, 252)
            } else {
                Color32::from_rgb(20, 24, 28)
            };
        }
        if let Some(c) = get_rgb(&sections, "Colors:Window", "ForegroundPositive") {
            pal.positive = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:Window", "ForegroundNeutral") {
            pal.warning = c;
        }
        if let Some(c) = get_rgb(&sections, "Colors:Window", "ForegroundNegative") {
            pal.negative = c;
        }

        pal.border = if is_dark {
            adjust_brightness(pal.window_bg, 28)
        } else {
            adjust_brightness(pal.window_bg, -42)
        };
        pal.separator = if is_dark {
            adjust_brightness(pal.window_bg, 18)
        } else {
            adjust_brightness(pal.window_bg, -24)
        };

        pal
    }

    pub fn selection_fill(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(
            self.accent.r(),
            self.accent.g(),
            self.accent.b(),
            if self.is_dark { 52 } else { 40 },
        )
    }
}

/// Carrega fontes nativas do sistema (Noto Sans / Noto Sans Mono do KDE Plasma)
/// e aplica o estilo visual Qt / KDE Breeze no contexto `egui`.
pub fn apply_breeze_theme(ctx: &egui::Context, pal: &BreezePalette) {
    install_system_fonts(ctx);

    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(16.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
    ]
    .into();

    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size = egui::vec2(36.0, 26.0);
    style.spacing.window_margin = egui::Margin::same(12);

    let mut visuals = if pal.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.override_text_color = Some(pal.text);
    visuals.panel_fill = pal.window_bg;
    visuals.window_fill = pal.window_bg;
    visuals.extreme_bg_color = pal.view_bg;
    visuals.faint_bg_color = pal.alt_view_bg;
    visuals.window_corner_radius = CornerRadius::same(4);
    visuals.menu_corner_radius = CornerRadius::same(4);
    visuals.window_stroke = Stroke::new(1.0_f32, pal.border);

    // Estilo QPushButton / QLineEdit Breeze: cantos 4px, borda 1px nítida, foco accent
    let r4 = CornerRadius::same(4);
    visuals.widgets.noninteractive.bg_fill = pal.view_bg;
    visuals.widgets.noninteractive.weak_bg_fill = pal.view_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.separator);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.text);
    visuals.widgets.noninteractive.corner_radius = r4;

    visuals.widgets.inactive.bg_fill = pal.button_bg;
    visuals.widgets.inactive.weak_bg_fill = pal.button_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, pal.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, pal.text);
    visuals.widgets.inactive.corner_radius = r4;

    visuals.widgets.hovered.bg_fill = pal.button_hover_bg;
    visuals.widgets.hovered.weak_bg_fill = pal.button_hover_bg;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, pal.text);
    visuals.widgets.hovered.corner_radius = r4;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = pal.selection_fill();
    visuals.widgets.active.weak_bg_fill = pal.selection_fill();
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, pal.text);
    visuals.widgets.active.corner_radius = r4;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = pal.button_hover_bg;
    visuals.widgets.open.weak_bg_fill = pal.button_hover_bg;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.open.corner_radius = r4;

    visuals.selection.bg_fill = pal.selection_fill();
    visuals.selection.stroke = Stroke::new(1.0_f32, pal.accent);

    style.visuals = visuals;
    ctx.set_style(style);
}

fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let proportional_candidates = [
        "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    ];
    for path in proportional_candidates {
        if let Ok(bytes) = fs::read(path) {
            fonts
                .font_data
                .insert("kde_sans".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "kde_sans".to_owned());
            break;
        }
    }

    let mono_candidates = [
        "/usr/share/fonts/google-noto/NotoSansMono-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
        "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Regular.ttf",
    ];
    for path in mono_candidates {
        if let Ok(bytes) = fs::read(path) {
            fonts
                .font_data
                .insert("kde_mono".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "kde_mono".to_owned());
            break;
        }
    }

    ctx.set_fonts(fonts);
}

fn dirs_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config"))
}

fn parse_ini_sections(content: &str) -> HashMap<String, HashMap<String, String>> {
    let mut map: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line[1..line.len() - 1].trim().to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            map.entry(current.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn get_rgb(
    sections: &HashMap<String, HashMap<String, String>>,
    section: &str,
    key: &str,
) -> Option<Color32> {
    let raw = sections.get(section)?.get(key)?;
    let mut parts = raw.split(',').map(|s| s.trim().parse::<u8>().ok());
    let r = parts.next()??;
    let g = parts.next()??;
    let b = parts.next()??;
    Some(Color32::from_rgb(r, g, b))
}

fn is_dark_color(c: Color32) -> bool {
    let luma = 0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32;
    luma < 128.0
}

fn adjust_brightness(c: Color32, delta: i16) -> Color32 {
    let clamp = |v: u8| (v as i16 + delta).clamp(0, 255) as u8;
    Color32::from_rgb(clamp(c.r()), clamp(c.g()), clamp(c.b()))
}
