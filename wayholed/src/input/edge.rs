use wayhole_core::{DeviceRole, ScreenEdge, ScreenLayout};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeAction {
    SwitchToEdge(ScreenEdge),
    ReturnToLocal,
}

/// Rastreia a posição virtual do cursor diretamente a partir de deltas `evdev` (`REL_X`/`REL_Y`),
/// permitindo alternar o foco ao arrastar o mouse para as bordas configuradas no `ScreenLayout`
/// (sem depender de X11, XWayland, `libei` ou `xdg-desktop-portal`).
#[derive(Debug)]
pub struct EdgeTracker {
    layout: ScreenLayout,
    x: i32,
    y: i32,
    /// Borda de retorno ativa quando estamos em modo remoto (ex: se saímos pela Direita,
    /// voltamos ao encostar na Esquerda do remoto).
    active_return_edge: Option<ScreenEdge>,
    push_edge: Option<ScreenEdge>,
    push_accum: i32,
}

impl EdgeTracker {
    pub fn new(layout: ScreenLayout) -> Self {
        let cx = (layout.screen_width.max(1) / 2) as i32;
        let cy = (layout.screen_height.max(1) / 2) as i32;
        Self {
            layout,
            x: cx,
            y: cy,
            active_return_edge: None,
            push_edge: None,
            push_accum: 0,
        }
    }

    pub fn update_layout(&mut self, layout: ScreenLayout) {
        let max_x = layout.screen_width.saturating_sub(1).max(1) as i32;
        let max_y = layout.screen_height.saturating_sub(1).max(1) as i32;
        self.x = self.x.clamp(0, max_x);
        self.y = self.y.clamp(0, max_y);
        self.layout = layout;
    }

    /// Entra em modo remoto posicionando o cursor virtual na borda oposta à que saiu.
    pub fn enter_remote(&mut self, exit_edge: Option<ScreenEdge>) {
        let max_x = self.layout.screen_width.saturating_sub(1).max(1) as i32;
        let max_y = self.layout.screen_height.saturating_sub(1).max(1) as i32;
        self.push_edge = None;
        self.push_accum = 0;

        match exit_edge {
            Some(ScreenEdge::Right) => {
                self.x = 0;
                self.active_return_edge = Some(ScreenEdge::Left);
            }
            Some(ScreenEdge::Left) => {
                self.x = max_x;
                self.active_return_edge = Some(ScreenEdge::Right);
            }
            Some(ScreenEdge::Bottom) => {
                self.y = 0;
                self.active_return_edge = Some(ScreenEdge::Top);
            }
            Some(ScreenEdge::Top) => {
                self.y = max_y;
                self.active_return_edge = Some(ScreenEdge::Bottom);
            }
            None => {
                self.x = max_x / 2;
                self.y = max_y / 2;
                self.active_return_edge = None;
            }
        }
    }

    /// Retorna ao modo local posicionando o cursor virtual ligeiramente afastado da borda.
    pub fn enter_local(&mut self, return_from_edge: Option<ScreenEdge>) {
        let max_x = self.layout.screen_width.saturating_sub(1).max(1) as i32;
        let max_y = self.layout.screen_height.saturating_sub(1).max(1) as i32;
        self.active_return_edge = None;
        self.push_edge = None;
        self.push_accum = 0;

        match return_from_edge {
            Some(ScreenEdge::Left) => self.x = (max_x - 24).max(0),
            Some(ScreenEdge::Right) => self.x = 24.min(max_x),
            Some(ScreenEdge::Top) => self.y = (max_y - 24).max(0),
            Some(ScreenEdge::Bottom) => self.y = 24.min(max_y),
            None => {
                self.x = max_x / 2;
                self.y = max_y / 2;
            }
        }
    }

    /// Processa um delta relativo (`REL_X` ou `REL_Y`) e verifica se o usuário atravessou uma borda.
    pub fn apply_delta(&mut self, dx: i32, dy: i32, is_remote: bool) -> Option<EdgeAction> {
        if !self.layout.edge_switching_enabled || self.layout.role == DeviceRole::ClientOnly {
            return None;
        }

        let max_x = self.layout.screen_width.saturating_sub(1).max(1) as i32;
        let max_y = self.layout.screen_height.saturating_sub(1).max(1) as i32;
        let threshold = self.layout.edge_resistance_px.max(5) as i32;

        let next_x = self.x + dx;
        let next_y = self.y + dy;

        let mut hit: Option<(ScreenEdge, i32)> = None;
        if next_x < 0 {
            hit = Some((ScreenEdge::Left, -next_x));
        } else if next_x > max_x {
            hit = Some((ScreenEdge::Right, next_x - max_x));
        } else if next_y < 0 {
            hit = Some((ScreenEdge::Top, -next_y));
        } else if next_y > max_y {
            hit = Some((ScreenEdge::Bottom, next_y - max_y));
        }

        self.x = next_x.clamp(0, max_x);
        self.y = next_y.clamp(0, max_y);

        let Some((edge, overshoot)) = hit else {
            // Afastou da borda -> zera acumulador de resistência.
            self.push_edge = None;
            self.push_accum = 0;
            return None;
        };

        if self.push_edge == Some(edge) {
            self.push_accum += overshoot;
        } else {
            self.push_edge = Some(edge);
            self.push_accum = overshoot;
        }

        if self.push_accum < threshold {
            return None;
        }

        if !is_remote {
            if self.layout.peer_at(edge).is_some() {
                self.push_edge = None;
                self.push_accum = 0;
                return Some(EdgeAction::SwitchToEdge(edge));
            }
        } else if self.active_return_edge == Some(edge) {
            self.push_edge = None;
            self.push_accum = 0;
            return Some(EdgeAction::ReturnToLocal);
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_on_right_edge_and_returns_on_left_edge() {
        let mut layout = ScreenLayout {
            role: DeviceRole::HostAndClient,
            edge_switching_enabled: true,
            screen_width: 1000,
            screen_height: 800,
            edge_resistance_px: 30,
            ..Default::default()
        };
        layout.set_peer_at(ScreenEdge::Right, Some("peer-b".to_string()));

        let mut tracker = EdgeTracker::new(layout);

        // Move até a borda direita sem ultrapassar resistência
        assert_eq!(tracker.apply_delta(500, 0, false), None);
        assert_eq!(tracker.apply_delta(15, 0, false), None);

        // Empurra além da resistência -> troca para a direita!
        assert_eq!(
            tracker.apply_delta(25, 0, false),
            Some(EdgeAction::SwitchToEdge(ScreenEdge::Right))
        );

        // Agora em modo remoto: posiciona na borda esquerda do remoto
        tracker.enter_remote(Some(ScreenEdge::Right));
        // Move para dentro do PC remoto
        assert_eq!(tracker.apply_delta(200, 0, true), None);
        // Volta até a borda esquerda e empurra além da resistência -> retorna local!
        assert_eq!(tracker.apply_delta(-200, 0, true), None);
        assert_eq!(
            tracker.apply_delta(-35, 0, true),
            Some(EdgeAction::ReturnToLocal)
        );
    }

    #[test]
    fn client_only_never_triggers_edge_switch() {
        let mut layout = ScreenLayout {
            role: DeviceRole::ClientOnly,
            edge_switching_enabled: true,
            screen_width: 1000,
            screen_height: 800,
            edge_resistance_px: 10,
            ..Default::default()
        };
        layout.set_peer_at(ScreenEdge::Right, Some("peer-b".to_string()));
        let mut tracker = EdgeTracker::new(layout);
        assert_eq!(tracker.apply_delta(2000, 0, false), None);
    }
}
