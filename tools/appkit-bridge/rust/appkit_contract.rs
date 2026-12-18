pub(crate) const TERMINATION_CANCEL: i32 = 0;
pub(crate) const TERMINATION_APPROVE: i32 = 1;
pub(crate) const TERMINATION_DEFER: i32 = 2;

pub(crate) const INSTALL_INSTALLED: i32 = 0;
pub(crate) const INSTALL_ALREADY_INSTALLED: i32 = 1;
pub(crate) const INSTALL_NOT_MAIN_THREAD: i32 = 2;
pub(crate) const INSTALL_MISSING_DELEGATE: i32 = 3;
pub(crate) const INSTALL_DELEGATE_CONFLICT: i32 = 5;

pub(crate) const REPLY_REPLIED: i32 = 0;
pub(crate) const WAKE_SCHEDULED: i32 = 0;

pub(crate) const USB_INSTALL_INSTALLED: i32 = 0;
pub(crate) const USB_INSTALL_ALREADY_INSTALLED: i32 = 1;
pub(crate) const USB_INSTALL_NOT_MAIN_THREAD: i32 = 2;
pub(crate) const USB_INSTALL_NOTIFICATION_PORT_FAILURE: i32 = 3;
pub(crate) const USB_INSTALL_NOTIFICATION_FAILURE: i32 = 4;

pub(crate) const USB_EVENT_ATTACHED: i32 = 1;
pub(crate) const USB_EVENT_DETACHED: i32 = 2;

pub(crate) const DISPLAY_OK: i32 = 0;

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tools/appkit-bridge/Sources/PropheseeAppKitContract/include/PropheseeAppKitContract.h"
    ));

    fn header_value(name: &str) -> Option<i32> {
        for line in HEADER.lines() {
            let mut tokens = line.split_whitespace();
            while let Some(token) = tokens.next() {
                if token != name {
                    continue;
                }
                if tokens.next() != Some("=") {
                    continue;
                }
                let value = tokens.next()?.strip_suffix(';')?;
                if let Ok(parsed) = value.parse::<i32>() {
                    return Some(parsed);
                }
            }
        }
        None
    }

    #[test]
    fn header_constants_match_appkit_contract() {
        let cases = [
            ("PROPHESEE_APPKIT_TERMINATION_CANCEL", TERMINATION_CANCEL),
            ("PROPHESEE_APPKIT_TERMINATION_APPROVE", TERMINATION_APPROVE),
            ("PROPHESEE_APPKIT_TERMINATION_DEFER", TERMINATION_DEFER),
            ("PROPHESEE_APPKIT_INSTALL_INSTALLED", INSTALL_INSTALLED),
            (
                "PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED",
                INSTALL_ALREADY_INSTALLED,
            ),
            (
                "PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD",
                INSTALL_NOT_MAIN_THREAD,
            ),
            (
                "PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE",
                INSTALL_MISSING_DELEGATE,
            ),
            (
                "PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT",
                INSTALL_DELEGATE_CONFLICT,
            ),
            ("PROPHESEE_APPKIT_REPLY_REPLIED", REPLY_REPLIED),
            ("PROPHESEE_APPKIT_WAKE_SCHEDULED", WAKE_SCHEDULED),
            (
                "PROPHESEE_APPKIT_USB_INSTALL_INSTALLED",
                USB_INSTALL_INSTALLED,
            ),
            (
                "PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED",
                USB_INSTALL_ALREADY_INSTALLED,
            ),
            (
                "PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD",
                USB_INSTALL_NOT_MAIN_THREAD,
            ),
            (
                "PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE",
                USB_INSTALL_NOTIFICATION_PORT_FAILURE,
            ),
            (
                "PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE",
                USB_INSTALL_NOTIFICATION_FAILURE,
            ),
            ("PROPHESEE_APPKIT_USB_EVENT_ATTACHED", USB_EVENT_ATTACHED),
            ("PROPHESEE_APPKIT_USB_EVENT_DETACHED", USB_EVENT_DETACHED),
            ("PROPHESEE_APPKIT_DISPLAY_OK", DISPLAY_OK),
        ];
        for (name, expected) in cases {
            assert_eq!(header_value(name), Some(expected), "{name}");
        }
    }
}
