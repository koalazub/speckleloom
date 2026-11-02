const HEADER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tools/appkit-bridge/Sources/PropheseeAppKitContract/include/PropheseeAppKitContract.h"
));

pub(crate) const TERMINATION_CANCEL: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_TERMINATION_CANCEL");
pub(crate) const TERMINATION_APPROVE: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_TERMINATION_APPROVE");
pub(crate) const TERMINATION_DEFER: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_TERMINATION_DEFER");

pub(crate) const INSTALL_INSTALLED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_INSTALL_INSTALLED");
pub(crate) const INSTALL_ALREADY_INSTALLED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_INSTALL_ALREADY_INSTALLED");
pub(crate) const INSTALL_NOT_MAIN_THREAD: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_INSTALL_NOT_MAIN_THREAD");
pub(crate) const INSTALL_MISSING_DELEGATE: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_INSTALL_MISSING_DELEGATE");
pub(crate) const INSTALL_DELEGATE_CONFLICT: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_INSTALL_DELEGATE_CONFLICT");

pub(crate) const REPLY_REPLIED: i32 = contract_value(HEADER, "PROPHESEE_APPKIT_REPLY_REPLIED");
pub(crate) const WAKE_SCHEDULED: i32 = contract_value(HEADER, "PROPHESEE_APPKIT_WAKE_SCHEDULED");

pub(crate) const USB_INSTALL_INSTALLED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_INSTALL_INSTALLED");
pub(crate) const USB_INSTALL_ALREADY_INSTALLED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_INSTALL_ALREADY_INSTALLED");
pub(crate) const USB_INSTALL_NOT_MAIN_THREAD: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_INSTALL_NOT_MAIN_THREAD");
pub(crate) const USB_INSTALL_NOTIFICATION_PORT_FAILURE: i32 = contract_value(
    HEADER,
    "PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_PORT_FAILURE",
);
pub(crate) const USB_INSTALL_NOTIFICATION_FAILURE: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_INSTALL_NOTIFICATION_FAILURE");

pub(crate) const USB_EVENT_ATTACHED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_EVENT_ATTACHED");
pub(crate) const USB_EVENT_DETACHED: i32 =
    contract_value(HEADER, "PROPHESEE_APPKIT_USB_EVENT_DETACHED");

pub(crate) const DISPLAY_OK: i32 = contract_value(HEADER, "PROPHESEE_APPKIT_DISPLAY_OK");

const fn contract_value(source: &str, name: &str) -> i32 {
    let bytes = source.as_bytes();
    let name = name.as_bytes();
    let mut index = 0;
    while index + name.len() <= bytes.len() {
        if bytes_match(bytes, index, name) {
            let mut cursor = index + name.len();
            while cursor < bytes.len() && is_blank(bytes[cursor]) {
                cursor += 1;
            }
            if cursor < bytes.len() && bytes[cursor] == b'=' {
                cursor += 1;
                while cursor < bytes.len() && is_blank(bytes[cursor]) {
                    cursor += 1;
                }
                let negative = cursor < bytes.len() && bytes[cursor] == b'-';
                if negative {
                    cursor += 1;
                }
                let mut value = 0_i32;
                let mut digits = 0_usize;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    value = value * 10 + (bytes[cursor] - b'0') as i32;
                    cursor += 1;
                    digits += 1;
                }
                assert!(digits > 0, "appkit contract constant has no numeric value");
                return if negative { -value } else { value };
            }
        }
        index += 1;
    }
    panic!("appkit contract constant is missing");
}

const fn bytes_match(bytes: &[u8], start: usize, pattern: &[u8]) -> bool {
    let mut index = 0;
    while index < pattern.len() {
        if bytes[start + index] != pattern[index] {
            return false;
        }
        index += 1;
    }
    true
}

const fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t' || byte == b'\n' || byte == b'\r'
}
