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

    fn into_result(self) -> Result<(), String> {
        match self {
            Self::Installed => Ok(()),
            Self::AlreadyInstalled => Err("native USB watcher is already installed".into()),
            Self::NotMainThread => Err("native USB watcher requires the main thread".into()),
            Self::NotificationPortFailure => {
                Err("native USB watcher could not create an IOKit notification port".into())
            }
            Self::NotificationFailure => {
                Err("native USB watcher could not install IOKit USB notifications".into())
            }
            Self::Unknown(status) => Err(format!(
                "native USB watcher could not install: status {status}"
            )),
        }
    }
}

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

pub(super) fn install(app: AsyncApp, capture: WeakEntity<CaptureWindow>) -> Result<(), String> {
    if unsafe { libc::pthread_main_np() } != 1 {
        return Err("native USB watcher requires the main thread".into());
    }
    HOOK.with(|slot| -> Result<(), String> {
        if slot.borrow().is_some() {
            return Err("native USB watcher is already installed".into());
        }
        *slot.borrow_mut() = Some(Hook { app, capture });
        Ok(())
    })?;
    let status = unsafe { prophesee_appkit_install_usb_watcher(usb_event) };
    let outcome = UsbWatcherInstall::from_code(status).into_result();
    if outcome.is_ok() {
        return Ok(());
    }
    HOOK.with(|slot| {
        slot.borrow_mut().take();
    });
    outcome
}

pub(super) fn remove() {
    let _ = unsafe { prophesee_appkit_remove_usb_watcher() };
    HOOK.with(|slot| {
        slot.borrow_mut().take();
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
        slot.borrow()
            .as_ref()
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
    fn bridge_event_codes_match_attach_and_detach() {
        assert_eq!(
            UsbEvent::from_code(appkit_contract::USB_EVENT_ATTACHED),
            Some(UsbEvent::Attached)
        );
        assert_eq!(
            UsbEvent::from_code(appkit_contract::USB_EVENT_DETACHED),
            Some(UsbEvent::Detached)
        );
        assert_eq!(UsbEvent::from_code(0), None);
        assert_eq!(UsbEvent::from_code(3), None);
    }

    #[test]
    fn event_codes_match_the_swift_bridge_contract() {
        assert_eq!(appkit_contract::USB_EVENT_ATTACHED, 1);
        assert_eq!(appkit_contract::USB_EVENT_DETACHED, 2);
        assert_eq!(
            UsbEvent::Attached as i32,
            appkit_contract::USB_EVENT_ATTACHED
        );
        assert_eq!(
            UsbEvent::Detached as i32,
            appkit_contract::USB_EVENT_DETACHED
        );
    }

    #[test]
    fn install_status_codes_match_the_swift_bridge_contract() {
        assert_eq!(appkit_contract::USB_INSTALL_INSTALLED, 0);
        assert_eq!(appkit_contract::USB_INSTALL_ALREADY_INSTALLED, 1);
        assert_eq!(appkit_contract::USB_INSTALL_NOT_MAIN_THREAD, 2);
        assert_eq!(appkit_contract::USB_INSTALL_NOTIFICATION_PORT_FAILURE, 3);
        assert_eq!(appkit_contract::USB_INSTALL_NOTIFICATION_FAILURE, 4);
        assert_eq!(
            UsbWatcherInstall::from_code(0),
            UsbWatcherInstall::Installed
        );
        assert!(UsbWatcherInstall::from_code(0).into_result().is_ok());
        assert_eq!(
            UsbWatcherInstall::from_code(4),
            UsbWatcherInstall::NotificationFailure
        );
        assert_eq!(
            UsbWatcherInstall::from_code(9),
            UsbWatcherInstall::Unknown(9)
        );
        assert!(UsbWatcherInstall::from_code(9).into_result().is_err());
    }
}
