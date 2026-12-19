pub mod capture;
pub mod edge;
pub mod uinput;

pub const VIRTUAL_DEVICE_NAME: &str = "wayhole-virtual-input";

#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// Hotkey global de alternância de foco pressionada no evdev.
    ToggleFocusHotkey,
    /// Hotkey de emergência pressionada no evdev (solta EVIOCGRAB imediatamente).
    EmergencyReleaseHotkey,
    /// Cursor virtual atravessou uma borda configurada no `ScreenLayout`.
    EdgeSwitchTo(wayhole_core::ScreenEdge),
    /// Cursor virtual em modo remoto retornou pela borda oposta ao host local.
    EdgeReturnLocal,
    /// Lote atômico de eventos capturados enquanto em modo remoto.
    RemoteInputFrame(wayhole_core::InputFrame),
}
