pub(crate) const DISPLAY_OK: i32 = 0;
pub(crate) const DISPLAY_UNAVAILABLE: i32 = 1;
pub(crate) const DISPLAY_NOT_MAIN_THREAD: i32 = 2;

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
    fn header_display_constants_match_platform_helper_contract() {
        let cases = [
            ("PROPHESEE_APPKIT_DISPLAY_OK", DISPLAY_OK),
            ("PROPHESEE_APPKIT_DISPLAY_UNAVAILABLE", DISPLAY_UNAVAILABLE),
            (
                "PROPHESEE_APPKIT_DISPLAY_NOT_MAIN_THREAD",
                DISPLAY_NOT_MAIN_THREAD,
            ),
        ];
        for (name, expected) in cases {
            assert_eq!(header_value(name), Some(expected), "{name}");
        }
    }
}
