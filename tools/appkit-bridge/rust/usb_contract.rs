pub(crate) const USB_INSTALL_INSTALLED: i32 = 0;
pub(crate) const USB_INSTALL_ALREADY_INSTALLED: i32 = 1;
pub(crate) const USB_INSTALL_NOT_MAIN_THREAD: i32 = 2;
pub(crate) const USB_INSTALL_NOTIFICATION_PORT_FAILURE: i32 = 3;
pub(crate) const USB_INSTALL_NOTIFICATION_FAILURE: i32 = 4;

pub(crate) const USB_REMOVE_REMOVED: i32 = 0;
pub(crate) const USB_REMOVE_NO_WATCHER: i32 = 1;
pub(crate) const USB_REMOVE_NOT_MAIN_THREAD: i32 = 2;

pub(crate) const USB_EVENT_ATTACHED: i32 = 1;
pub(crate) const USB_EVENT_DETACHED: i32 = 2;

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
    fn header_usb_constants_match_platform_helper_contract() {
        let cases = [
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
            ("PROPHESEE_APPKIT_USB_REMOVE_REMOVED", USB_REMOVE_REMOVED),
            (
                "PROPHESEE_APPKIT_USB_REMOVE_NO_WATCHER",
                USB_REMOVE_NO_WATCHER,
            ),
            (
                "PROPHESEE_APPKIT_USB_REMOVE_NOT_MAIN_THREAD",
                USB_REMOVE_NOT_MAIN_THREAD,
            ),
            ("PROPHESEE_APPKIT_USB_EVENT_ATTACHED", USB_EVENT_ATTACHED),
            ("PROPHESEE_APPKIT_USB_EVENT_DETACHED", USB_EVENT_DETACHED),
        ];
        for (name, expected) in cases {
            assert_eq!(header_value(name), Some(expected), "{name}");
        }
    }
}
