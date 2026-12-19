use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Número máximo de códigos de tecla/botão rastreados no bitmask (`0..1024`, cobre `KEY_MAX = 767`).
pub const MAX_KEY_CODES: usize = 1024;
const WORDS: usize = MAX_KEY_CODES / 64;

/// Códigos de tecla Linux (`linux/input-event-codes.h`) usados em hotkeys padrão.
pub mod keycodes {
    pub const KEY_ESC: u16 = 1;
    pub const KEY_BACKSPACE: u16 = 14;
    pub const KEY_Q: u16 = 16;
    pub const KEY_W: u16 = 17;
    pub const KEY_E: u16 = 18;
    pub const KEY_R: u16 = 19;
    pub const KEY_T: u16 = 20;
    pub const KEY_S: u16 = 31;
    pub const KEY_K: u16 = 37;
    pub const KEY_LEFTCTRL: u16 = 29;
    pub const KEY_LEFTSHIFT: u16 = 42;
    pub const KEY_RIGHTSHIFT: u16 = 54;
    pub const KEY_LEFTALT: u16 = 56;
    pub const KEY_F1: u16 = 59;
    pub const KEY_F2: u16 = 60;
    pub const KEY_F3: u16 = 61;
    pub const KEY_F4: u16 = 62;
    pub const KEY_F5: u16 = 63;
    pub const KEY_F6: u16 = 64;
    pub const KEY_F7: u16 = 65;
    pub const KEY_F8: u16 = 66;
    pub const KEY_F9: u16 = 67;
    pub const KEY_F10: u16 = 68;
    pub const KEY_SCROLLLOCK: u16 = 70;
    pub const KEY_F11: u16 = 87;
    pub const KEY_F12: u16 = 88;
    pub const KEY_RIGHTCTRL: u16 = 97;
    pub const KEY_RIGHTALT: u16 = 100;
    pub const KEY_PAUSE: u16 = 119;
    pub const KEY_LEFTMETA: u16 = 125;
    pub const KEY_RIGHTMETA: u16 = 126;
}

/// Bitmask compacto de 1024 bits para rastrear todas as teclas e botões de mouse pressionados.
///
/// Essencial para prevenir teclas presas ("stuck keys") durante a alternância de foco KVM,
/// acionamento da hotkey de emergência ou queda inesperada da conexão QUIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyStateMask {
    bits: [u64; WORDS],
}

impl KeyStateMask {
    pub const fn new() -> Self {
        Self { bits: [0; WORDS] }
    }

    /// Atualiza o estado a partir de um valor `evdev` (`0` = solto, `1` = pressionado, `2` = repeat).
    /// Retorna `true` se o estado mudou (transição solto->pressionado ou pressionado->solto).
    pub fn apply_evdev(&mut self, code: u16, value: i32) -> bool {
        match value {
            0 => self.set_released(code),
            1 | 2 => self.set_pressed(code),
            _ => false,
        }
    }

    pub fn set_pressed(&mut self, code: u16) -> bool {
        let idx = code as usize;
        if idx >= MAX_KEY_CODES {
            return false;
        }
        let word = idx / 64;
        let mask = 1u64 << (idx % 64);
        let was_set = (self.bits[word] & mask) != 0;
        self.bits[word] |= mask;
        !was_set
    }

    pub fn set_released(&mut self, code: u16) -> bool {
        let idx = code as usize;
        if idx >= MAX_KEY_CODES {
            return false;
        }
        let word = idx / 64;
        let mask = 1u64 << (idx % 64);
        let was_set = (self.bits[word] & mask) != 0;
        self.bits[word] &= !mask;
        was_set
    }

    pub fn is_pressed(&self, code: u16) -> bool {
        let idx = code as usize;
        if idx >= MAX_KEY_CODES {
            return false;
        }
        (self.bits[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    pub fn any_pressed(&self) -> bool {
        self.bits.iter().any(|&w| w != 0)
    }

    pub fn count_pressed(&self) -> u32 {
        self.bits.iter().map(|w| w.count_ones()).sum()
    }

    /// Retorna todos os códigos atualmente pressionados (em ordem crescente).
    pub fn pressed_codes(&self) -> Vec<u16> {
        let mut out = Vec::new();
        for (word_idx, &word) in self.bits.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                out.push((word_idx * 64 + tz) as u16);
                w &= w - 1;
            }
        }
        out
    }

    /// Limpa o bitmask e retorna todos os códigos que estavam pressionados.
    pub fn drain_pressed(&mut self) -> Vec<u16> {
        let pressed = self.pressed_codes();
        self.clear();
        pressed
    }

    pub fn clear(&mut self) {
        self.bits = [0; WORDS];
    }

    pub fn is_modifier_pressed(&self, modifier: Modifier) -> bool {
        match modifier {
            Modifier::Ctrl => {
                self.is_pressed(keycodes::KEY_LEFTCTRL) || self.is_pressed(keycodes::KEY_RIGHTCTRL)
            }
            Modifier::Alt => {
                self.is_pressed(keycodes::KEY_LEFTALT) || self.is_pressed(keycodes::KEY_RIGHTALT)
            }
            Modifier::Shift => {
                self.is_pressed(keycodes::KEY_LEFTSHIFT)
                    || self.is_pressed(keycodes::KEY_RIGHTSHIFT)
            }
            Modifier::Super => {
                self.is_pressed(keycodes::KEY_LEFTMETA) || self.is_pressed(keycodes::KEY_RIGHTMETA)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Error)]
pub enum HotkeyParseError {
    #[error("empty hotkey specification")]
    Empty,
    #[error("unknown key or modifier token: '{0}'")]
    UnknownToken(String),
    #[error("hotkey must contain exactly one non-modifier trigger key")]
    InvalidTriggerKey,
}

/// Definição de atalho global avaliado diretamente sobre eventos `evdev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub modifiers: Vec<Modifier>,
    pub trigger_key: u16,
    pub display: String,
}

impl HotkeyBinding {
    /// Verifica se o evento atual (`code` com `value == 1`) dispara este atalho dado o `KeyStateMask`.
    pub fn matches_press(&self, mask: &KeyStateMask, code: u16, value: i32) -> bool {
        if value != 1 || code != self.trigger_key {
            return false;
        }
        self.modifiers.iter().all(|&m| mask.is_modifier_pressed(m))
    }

    /// Faz o parse de strings legíveis como `"ScrollLock"`, `"Ctrl+Alt+Shift+S"`, `"Ctrl+Alt+Esc"`.
    pub fn parse(spec: &str) -> Result<Self, HotkeyParseError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(HotkeyParseError::Empty);
        }
        let mut modifiers = Vec::new();
        let mut trigger_key: Option<u16> = None;

        for raw_token in trimmed.split('+') {
            let token = raw_token.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            match token.as_str() {
                "ctrl" | "control" => {
                    if !modifiers.contains(&Modifier::Ctrl) {
                        modifiers.push(Modifier::Ctrl);
                    }
                }
                "alt" => {
                    if !modifiers.contains(&Modifier::Alt) {
                        modifiers.push(Modifier::Alt);
                    }
                }
                "shift" => {
                    if !modifiers.contains(&Modifier::Shift) {
                        modifiers.push(Modifier::Shift);
                    }
                }
                "super" | "meta" | "win" => {
                    if !modifiers.contains(&Modifier::Super) {
                        modifiers.push(Modifier::Super);
                    }
                }
                other => {
                    let key = parse_key_token(other)
                        .ok_or_else(|| HotkeyParseError::UnknownToken(raw_token.to_string()))?;
                    if trigger_key.is_some() {
                        return Err(HotkeyParseError::InvalidTriggerKey);
                    }
                    trigger_key = Some(key);
                }
            }
        }

        let trigger_key = trigger_key.ok_or(HotkeyParseError::InvalidTriggerKey)?;
        Ok(Self {
            modifiers,
            trigger_key,
            display: trimmed.to_string(),
        })
    }
}

fn parse_key_token(token: &str) -> Option<u16> {
    use keycodes::*;
    match token {
        "scrolllock" | "scroll_lock" | "scrlk" => Some(KEY_SCROLLLOCK),
        "pause" | "break" => Some(KEY_PAUSE),
        "esc" | "escape" => Some(KEY_ESC),
        "backspace" | "bksp" => Some(KEY_BACKSPACE),
        "f1" => Some(KEY_F1),
        "f2" => Some(KEY_F2),
        "f3" => Some(KEY_F3),
        "f4" => Some(KEY_F4),
        "f5" => Some(KEY_F5),
        "f6" => Some(KEY_F6),
        "f7" => Some(KEY_F7),
        "f8" => Some(KEY_F8),
        "f9" => Some(KEY_F9),
        "f10" => Some(KEY_F10),
        "f11" => Some(KEY_F11),
        "f12" => Some(KEY_F12),
        "s" => Some(KEY_S),
        "k" => Some(KEY_K),
        "q" => Some(KEY_Q),
        "w" => Some(KEY_W),
        "e" => Some(KEY_E),
        "r" => Some(KEY_R),
        "t" => Some(KEY_T),
        _ => {
            if let Some(num) = token.strip_prefix("key_") {
                num.parse::<u16>().ok()
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymask_tracks_and_drains_keys() {
        let mut mask = KeyStateMask::new();
        assert!(!mask.any_pressed());

        assert!(mask.set_pressed(keycodes::KEY_LEFTCTRL));
        assert!(!mask.set_pressed(keycodes::KEY_LEFTCTRL)); // already pressed
        assert!(mask.set_pressed(keycodes::KEY_S));
        assert!(mask.set_pressed(272)); // BTN_LEFT

        assert_eq!(mask.count_pressed(), 3);
        assert_eq!(
            mask.pressed_codes(),
            vec![keycodes::KEY_LEFTCTRL, keycodes::KEY_S, 272]
        );

        let drained = mask.drain_pressed();
        assert_eq!(drained, vec![keycodes::KEY_LEFTCTRL, keycodes::KEY_S, 272]);
        assert!(!mask.any_pressed());
    }

    #[test]
    fn hotkey_matching_works() {
        let hk = HotkeyBinding::parse("Ctrl+Alt+Shift+S").unwrap();
        let mut mask = KeyStateMask::new();
        mask.set_pressed(keycodes::KEY_RIGHTCTRL);
        mask.set_pressed(keycodes::KEY_LEFTALT);
        mask.set_pressed(keycodes::KEY_LEFTSHIFT);

        assert!(hk.matches_press(&mask, keycodes::KEY_S, 1));
        assert!(!hk.matches_press(&mask, keycodes::KEY_S, 0));
        assert!(!hk.matches_press(&mask, keycodes::KEY_K, 1));

        let scroll = HotkeyBinding::parse("ScrollLock").unwrap();
        assert!(scroll.matches_press(&KeyStateMask::new(), keycodes::KEY_SCROLLLOCK, 1));
    }
}
