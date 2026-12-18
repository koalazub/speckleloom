#[path = "../tools/appkit-bridge/rust/usb_contract.rs"]
mod usb_contract;

use std::sync::{Arc, Mutex, MutexGuard};

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbEvent {
    Attached = usb_contract::USB_EVENT_ATTACHED,
    Detached = usb_contract::USB_EVENT_DETACHED,
}

impl UsbEvent {
    fn from_code(code: i32) -> Option<Self> {
        match code {
            usb_contract::USB_EVENT_ATTACHED => Some(Self::Attached),
            usb_contract::USB_EVENT_DETACHED => Some(Self::Detached),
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
            usb_contract::USB_INSTALL_INSTALLED => Self::Installed,
            usb_contract::USB_INSTALL_ALREADY_INSTALLED => Self::AlreadyInstalled,
            usb_contract::USB_INSTALL_NOT_MAIN_THREAD => Self::NotMainThread,
            usb_contract::USB_INSTALL_NOTIFICATION_PORT_FAILURE => Self::NotificationPortFailure,
            usb_contract::USB_INSTALL_NOTIFICATION_FAILURE => Self::NotificationFailure,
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
enum UsbWatcherRemove {
    Removed,
    NoWatcher,
    NotMainThread,
    Unknown(i32),
}

impl UsbWatcherRemove {
    fn from_code(code: i32) -> Self {
        match code {
            usb_contract::USB_REMOVE_REMOVED => Self::Removed,
            usb_contract::USB_REMOVE_NO_WATCHER => Self::NoWatcher,
            usb_contract::USB_REMOVE_NOT_MAIN_THREAD => Self::NotMainThread,
            other => Self::Unknown(other),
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
    RemoveStatus(i32),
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
            Self::RemoveStatus(status) => {
                write!(
                    formatter,
                    "native USB watcher could not be removed: status {status}"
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

type UsbEventCallback = Arc<dyn Fn(UsbEvent) + Send + Sync>;

struct InstalledWatcher {
    callback: UsbEventCallback,
}

struct WatcherState {
    installed: Option<InstalledWatcher>,
}

static WATCHER: Mutex<WatcherState> = Mutex::new(WatcherState { installed: None });

fn lock_watcher() -> Result<MutexGuard<'static, WatcherState>, UsbWatcherError> {
    match WATCHER.lock() {
        Ok(guard) => Ok(guard),
        Err(poisoned) => {
            eprintln!("native USB watcher lock was poisoned; recovering watcher state");
            Ok(poisoned.into_inner())
        }
    }
}

pub fn install(callback: impl Fn(UsbEvent) + Send + Sync + 'static) -> Result<(), UsbWatcherError> {
    if unsafe { libc::pthread_main_np() } != 1 {
        return Err(UsbWatcherError::RequiresMainThread);
    }
    {
        let mut state = lock_watcher()?;
        if state.installed.is_some() {
            return Err(UsbWatcherError::AlreadyInstalled);
        }
        state.installed = Some(InstalledWatcher {
            callback: Arc::new(callback),
        });
    }
    let status = unsafe { prophesee_appkit_install_usb_watcher(usb_event) };
    let outcome = UsbWatcherInstall::from_code(status).into_result();
    if outcome.is_ok() {
        return Ok(());
    }
    match lock_watcher() {
        Ok(mut state) => {
            state.installed = None;
        }
        Err(error) => {
            eprintln!(
                "native USB watcher state could not be cleared after install failure: {error}"
            );
        }
    }
    outcome
}

pub fn remove() -> Result<(), UsbWatcherError> {
    let status = unsafe { prophesee_appkit_remove_usb_watcher() };
    match UsbWatcherRemove::from_code(status) {
        UsbWatcherRemove::Removed | UsbWatcherRemove::NoWatcher => {
            let mut state = lock_watcher()?;
            state.installed = None;
            Ok(())
        }
        UsbWatcherRemove::NotMainThread => Err(UsbWatcherError::RequiresMainThread),
        UsbWatcherRemove::Unknown(status) => Err(UsbWatcherError::RemoveStatus(status)),
    }
}

extern "C" fn usb_event(code: i32) {
    let Some(event) = UsbEvent::from_code(code) else {
        return;
    };
    let callback = match lock_watcher() {
        Ok(state) => state
            .installed
            .as_ref()
            .map(|installed| Arc::clone(&installed.callback)),
        Err(error) => {
            eprintln!("native USB watcher event could not read callback state: {error}");
            return;
        }
    };
    let Some(callback) = callback else {
        return;
    };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(event))).is_err() {
        eprintln!("native USB watcher callback panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::{UsbEvent, UsbWatcherError, UsbWatcherInstall, UsbWatcherRemove, usb_contract};

    #[test]
    fn bridge_codes_map_to_typed_usb_events_and_install_states() {
        assert_eq!(
            UsbEvent::from_code(usb_contract::USB_EVENT_ATTACHED),
            Some(UsbEvent::Attached)
        );
        assert_eq!(
            UsbEvent::from_code(usb_contract::USB_EVENT_DETACHED),
            Some(UsbEvent::Detached)
        );
        assert_eq!(UsbEvent::Attached as i32, usb_contract::USB_EVENT_ATTACHED);
        assert_eq!(UsbEvent::Detached as i32, usb_contract::USB_EVENT_DETACHED);
        assert_eq!(UsbEvent::from_code(0), None);
        assert_eq!(UsbEvent::from_code(3), None);

        for (code, expected) in [
            (
                usb_contract::USB_INSTALL_INSTALLED,
                UsbWatcherInstall::Installed,
            ),
            (
                usb_contract::USB_INSTALL_ALREADY_INSTALLED,
                UsbWatcherInstall::AlreadyInstalled,
            ),
            (
                usb_contract::USB_INSTALL_NOT_MAIN_THREAD,
                UsbWatcherInstall::NotMainThread,
            ),
            (
                usb_contract::USB_INSTALL_NOTIFICATION_PORT_FAILURE,
                UsbWatcherInstall::NotificationPortFailure,
            ),
            (
                usb_contract::USB_INSTALL_NOTIFICATION_FAILURE,
                UsbWatcherInstall::NotificationFailure,
            ),
        ] {
            assert_eq!(UsbWatcherInstall::from_code(code), expected);
        }
        assert_eq!(
            UsbWatcherInstall::from_code(9),
            UsbWatcherInstall::Unknown(9)
        );
        for (code, expected) in [
            (usb_contract::USB_REMOVE_REMOVED, UsbWatcherRemove::Removed),
            (
                usb_contract::USB_REMOVE_NO_WATCHER,
                UsbWatcherRemove::NoWatcher,
            ),
            (
                usb_contract::USB_REMOVE_NOT_MAIN_THREAD,
                UsbWatcherRemove::NotMainThread,
            ),
        ] {
            assert_eq!(UsbWatcherRemove::from_code(code), expected);
        }
        assert_eq!(UsbWatcherRemove::from_code(9), UsbWatcherRemove::Unknown(9));
        assert_eq!(UsbWatcherInstall::Installed.into_result(), Ok(()));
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
            let error = status
                .into_result()
                .expect_err("watcher install must fail for this status");
            assert_eq!(error.to_string(), message);
        }
        assert_eq!(
            UsbWatcherError::RemoveStatus(7).to_string(),
            "native USB watcher could not be removed: status 7"
        );
    }
}
