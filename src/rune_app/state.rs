use rune::{KeyEvent, Tx, Waker};

use crate::rune_app::{
    device_controls::DeviceControlsState, plots::PlotsState, preview::PreviewState,
    recording_context::RecordingContextState, replay::ReplayState, settings::SettingsState,
    shell::ShellState, windows::WindowsState,
};

#[derive(Default)]
pub struct BaseState {
    pub revision: u64,
}

impl BaseState {
    pub fn setup(&mut self, _waker: Waker) {}

    pub fn poll(&mut self, _clock: f64, _tx: &mut Tx) -> bool {
        false
    }

    pub fn on_key(&mut self, _event: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }
}

#[derive(Default)]
pub struct AppState {
    pub base: BaseState,
    pub windows: WindowsState,
    pub settings: SettingsState,
    pub device_controls: DeviceControlsState,
    pub recording_context: RecordingContextState,
    pub preview: PreviewState,
    pub plots: PlotsState,
    pub replay: ReplayState,
    pub shell: ShellState,
}

impl AppState {
    pub fn setup(&mut self, waker: Waker) {
        self.base.setup(waker);
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.base.poll(clock, tx)
    }

    pub fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        self.base.on_key(event, tx)
    }
}
