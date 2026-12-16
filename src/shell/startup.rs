use crate::CaptureWindow;
use gpui::WindowHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupWindowState {
    Opening,
    Open(WindowHandle<CaptureWindow>),
    Closed,
    Failed,
    Quitting,
}

impl StartupWindowState {
    pub(crate) fn open_handle(self) -> Option<WindowHandle<CaptureWindow>> {
        match self {
            Self::Open(handle) => Some(handle),
            Self::Opening | Self::Closed | Self::Failed | Self::Quitting => None,
        }
    }

    pub(crate) fn finish_opening(&mut self, handle: WindowHandle<CaptureWindow>) -> bool {
        match self {
            Self::Opening => {
                *self = Self::Open(handle);
                true
            }
            Self::Open(_) | Self::Closed | Self::Failed | Self::Quitting => false,
        }
    }

    pub(crate) fn mark_open_failed(&mut self) -> bool {
        match self {
            Self::Opening => {
                *self = Self::Failed;
                true
            }
            Self::Open(_) | Self::Closed | Self::Failed | Self::Quitting => false,
        }
    }

    pub(crate) fn mark_closed(&mut self, closed_id: gpui::WindowId) -> bool {
        match *self {
            Self::Open(handle) if handle.window_id() == closed_id => {
                *self = Self::Closed;
                true
            }
            Self::Opening | Self::Open(_) | Self::Closed | Self::Failed | Self::Quitting => false,
        }
    }

    pub(crate) fn request_quit(&mut self) -> Option<WindowHandle<CaptureWindow>> {
        match *self {
            Self::Open(handle) => Some(handle),
            Self::Opening | Self::Closed | Self::Failed | Self::Quitting => {
                *self = Self::Quitting;
                None
            }
        }
    }

    pub(crate) fn mark_quitting(&mut self) {
        *self = Self::Quitting;
    }
}
