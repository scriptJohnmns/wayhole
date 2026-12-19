use anyhow::{Context, Result};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AttributeSet, EventType, InputEvent, Key, RelativeAxisType};
use tracing::{debug, info};
use wayhole_core::{InputFrame, KeyStateMask};

use super::VIRTUAL_DEVICE_NAME;

/// Dispositivo virtual `/dev/uinput` para injeção direta no kernel (Wayland, X11 e TTY).
///
/// Mantém um `KeyStateMask` de todas as teclas e botões de mouse atualmente pressionados
/// para garantir limpeza instantânea (`release_all_keys`) ao trocar o foco ou desconectar.
pub struct VirtualInputInjector {
    device: VirtualDevice,
    pressed_mask: KeyStateMask,
}

impl VirtualInputInjector {
    pub fn open() -> Result<Self> {
        let mut keys = AttributeSet::<Key>::new();
        // Registra todas as teclas padrão de teclado e botões de mouse (`0..=767`).
        for code in 1..=767u16 {
            keys.insert(Key::new(code));
        }

        let mut rel_axes = AttributeSet::<RelativeAxisType>::new();
        rel_axes.insert(RelativeAxisType::REL_X);
        rel_axes.insert(RelativeAxisType::REL_Y);
        rel_axes.insert(RelativeAxisType::REL_WHEEL);
        rel_axes.insert(RelativeAxisType::REL_HWHEEL);
        rel_axes.insert(RelativeAxisType::REL_WHEEL_HI_RES);
        rel_axes.insert(RelativeAxisType::REL_HWHEEL_HI_RES);

        let device = VirtualDeviceBuilder::new()
            .context("falha ao abrir /dev/uinput (verifique permissões/regra udev)")?
            .name(VIRTUAL_DEVICE_NAME)
            .with_keys(&keys)?
            .with_relative_axes(&rel_axes)?
            .build()
            .context("falha ao criar dispositivo virtual uinput")?;

        info!("dispositivo virtual /dev/uinput criado: '{VIRTUAL_DEVICE_NAME}'");

        Ok(Self {
            device,
            pressed_mask: KeyStateMask::new(),
        })
    }

    /// Injeta um frame completo de eventos `evdev` no kernel via `/dev/uinput`.
    pub fn inject_frame(&mut self, frame: &InputFrame) -> Result<()> {
        if frame.events.is_empty() {
            return Ok(());
        }
        let mut out = Vec::with_capacity(frame.events.len());
        for raw in &frame.events {
            let ev_type = EventType(raw.event_type);
            if ev_type == EventType::KEY {
                self.pressed_mask.apply_evdev(raw.code, raw.value);
            }
            out.push(InputEvent::new(ev_type, raw.code, raw.value));
        }
        self.device.emit(&out)?;
        Ok(())
    }

    /// Libera imediatamente todas as teclas/botões registrados como pressionados no bitmask.
    pub fn release_all_keys(&mut self) -> Result<()> {
        let pressed = self.pressed_mask.drain_pressed();
        if pressed.is_empty() {
            return Ok(());
        }
        debug!(
            "uinput: liberando {} tecla(s)/botão(ões) pressionado(s): {:?}",
            pressed.len(),
            pressed
        );
        let mut events: Vec<InputEvent> = pressed
            .into_iter()
            .map(|code| InputEvent::new(EventType::KEY, code, 0))
            .collect();
        events.push(InputEvent::new(EventType::SYNCHRONIZATION, 0, 0));
        self.device.emit(&events)?;
        Ok(())
    }
}

impl Drop for VirtualInputInjector {
    fn drop(&mut self) {
        let _ = self.release_all_keys();
    }
}
