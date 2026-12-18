use crate::{CaptureWindow, native_termination::appkit_contract};
use gpui::{AsyncApp, WeakEntity};
use std::cell::RefCell;

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbEvent {
    Attached = appkit_contract::USB_EVENT_ATTACHED,
    Detached = appkit_contract::USB_EVENT_DETACHED,
}

impl UsbEvent {
    fn from_code(code: i32) -> Option<Self> {
        match code {
            appkit_contract::USB_EVENT_ATTACHED => Some(Self::Attached),
            appkit_contract::USB_EVENT_DETACHED => Some(Self::Detached),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsbWatcherInstall {
    Installed,
    AlreadyInstalled,
    NotMainThread,
    NotificationPortFailure,
    NotificationFailure,
    Unknown(i32),
}

impl UsbWatcherInstall {
    fn from_code(code: i32) -> Self {
        match code {
            appkit_contract::USB_INSTALL_INSTALLED => Self::Installed,
            appkit_contract::USB_INSTALL_ALREADY_INSTALLED => Self::AlreadyInstalled,
            appkit_contract::USB_INSTALL_NOT_MAIN_THREAD => Self::NotMainThread,
            appkit_contract::USB_INSTALL_NOTIFICATION_PORT_FAILURE => Self::NotificationPortFailure,
            appkit_contract::USB_INSTALL_NOTIFICATION_FAILURE => Self::NotificationFailure,
            other => Self::Unknown(other),
        }
    }

    fn into_result(self) -> Result<(), UsbWatcherError> {
        match self {
            Self::Installed => Ok(()),
            Self::AlreadyInstalled => Err(UsbWatcherError::AlreadyInstalled),
            Self::NotMainThread => Err(UsbWatcherError::RequiresMainThread),
            Self::NotificationPortFailure => Err(UsbWatcherError::NotificationPort),
            Self::NotificationFailure => Err(UsbWatcherError::NotificationFailure),
            Self::Unknown(status) => Err(UsbWatcherError::InstallStatus(status)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbWatcherError {
    AlreadyInstalled,
    RequiresMainThread,
    NotificationPort,
    NotificationFailure,
    InstallStatus(i32),
    StateUnavailable,
}

impl std::fmt::Display for UsbWatcherError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyInstalled => {
                formatter.write_str("native USB watcher is already installed")
            }
            Self::RequiresMainThread => {
                formatter.write_str("native USB watcher requires the main thread")
            }
            Self::NotificationPort => formatter
                .write_str("native USB watcher could not create an IOKit notification port"),
            Self::NotificationFailure => {
                formatter.write_str("native USB watcher could not install IOKit USB notifications")
            }
            Self::InstallStatus(status) => {
                write!(
                    formatter,
                    "native USB watcher could not install: status {status}"
                )
            }
            Self::StateUnavailable => {
                formatter.write_str("native USB watcher hook state is unavailable")
            }
        }
    }
}

impl std::error::Error for UsbWatcherError {}

unsafe extern "C" {
    fn prophesee_appkit_install_usb_watcher(callback: extern "C" fn(i32)) -> i32;
    fn prophesee_appkit_remove_usb_watcher() -> i32;
}

struct Hook {
    app: AsyncApp,
    capture: WeakEntity<CaptureWindow>,
}

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(super) fn install(
    app: AsyncApp,
    capture: WeakEntity<CaptureWindow>,
) -> Result<(), UsbWatcherError> {
    if unsafe { libc::pthread_main_np() } != 1 {
        return Err(UsbWatcherError::RequiresMainThread);
    }
    HOOK.with(|slot| -> Result<(), UsbWatcherError> {
        let mut slot = match slot.try_borrow_mut() {
            Ok(slot) => slot,
            Err(_) => return Err(UsbWatcherError::StateUnavailable),
        };
        if slot.is_some() {
            return Err(UsbWatcherError::AlreadyInstalled);
        }
        *slot = Some(Hook { app, capture });
        Ok(())
    })?;
    let status = unsafe { prophesee_appkit_install_usb_watcher(usb_event) };
    let outcome = UsbWatcherInstall::from_code(status).into_result();
    if outcome.is_ok() {
        return Ok(());
    }
    HOOK.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            slot.take();
        }
    });
    outcome
}

pub(super) fn remove() {
    let status = unsafe { prophesee_appkit_remove_usb_watcher() };
    if status != 0 && status != 1 {
        eprintln!("native USB watcher could not be removed: status {status}");
    }
    HOOK.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            slot.take();
        }
    });
}

extern "C" fn usb_event(code: i32) {
    let Some(event) = UsbEvent::from_code(code) else {
        return;
    };
    if unsafe { libc::pthread_main_np() } != 1 {
        return;
    }
    let hook = HOOK.with(|slot| {
        let Ok(slot) = slot.try_borrow() else {
            return None;
        };
        slot.as_ref()
            .map(|hook| (hook.app.clone(), hook.capture.clone()))
    });
    let Some((app, capture)) = hook else {
        return;
    };
    let Some(capture) = capture.upgrade() else {
        remove();
        return;
    };
    app.update(|cx| {
        capture.update(cx, |view, cx| view.handle_usb_event(event, cx));
    });
}

#[cfg(test)]
mod tests {
    use super::{UsbEvent, UsbWatcherInstall, appkit_contract};

    #[test]
    fn bridge_codes_map_to_typed_usb_events_and_install_states() {
        assert_eq!(
            UsbEvent::from_code(appkit_contract::USB_EVENT_ATTACHED),
            Some(UsbEvent::Attached)
        );
        assert_eq!(
            UsbEvent::from_code(appkit_contract::USB_EVENT_DETACHED),
            Some(UsbEvent::Detached)
        );
        assert_eq!(
            UsbEvent::Attached as i32,
            appkit_contract::USB_EVENT_ATTACHED
        );
        assert_eq!(
            UsbEvent::Detached as i32,
            appkit_contract::USB_EVENT_DETACHED
        );
        assert_eq!(UsbEvent::from_code(0), None);
        assert_eq!(UsbEvent::from_code(3), None);

        for (code, expected) in [
            (
                appkit_contract::USB_INSTALL_INSTALLED,
                UsbWatcherInstall::Installed,
            ),
            (
                appkit_contract::USB_INSTALL_ALREADY_INSTALLED,
                UsbWatcherInstall::AlreadyInstalled,
            ),
            (
                appkit_contract::USB_INSTALL_NOT_MAIN_THREAD,
                UsbWatcherInstall::NotMainThread,
            ),
            (
                appkit_contract::USB_INSTALL_NOTIFICATION_PORT_FAILURE,
                UsbWatcherInstall::NotificationPortFailure,
            ),
            (
                appkit_contract::USB_INSTALL_NOTIFICATION_FAILURE,
                UsbWatcherInstall::NotificationFailure,
            ),
        ] {
            assert_eq!(UsbWatcherInstall::from_code(code), expected);
        }
        assert_eq!(
            UsbWatcherInstall::from_code(9),
            UsbWatcherInstall::Unknown(9)
        );
        UsbWatcherInstall::Installed
            .into_result()
            .expect("installed watcher succeeds");
        for (status, message) in [
            (
                UsbWatcherInstall::AlreadyInstalled,
                "native USB watcher is already installed",
            ),
            (
                UsbWatcherInstall::NotMainThread,
                "native USB watcher requires the main thread",
            ),
            (
                UsbWatcherInstall::NotificationPortFailure,
                "native USB watcher could not create an IOKit notification port",
            ),
            (
                UsbWatcherInstall::NotificationFailure,
                "native USB watcher could not install IOKit USB notifications",
            ),
            (
                UsbWatcherInstall::Unknown(9),
                "native USB watcher could not install: status 9",
            ),
        ] {
            let error = status.into_result().expect_err("watcher install must fail");
            assert_eq!(error.to_string(), message);
        }
    }
}
