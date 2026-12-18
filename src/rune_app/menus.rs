use crate::rune_app::state::AppState;
use rune::{MenuItem, Tx};

pub fn menu_items() -> Vec<MenuItem<AppState>> {
    vec![
        MenuItem::new(
            "About Prophesee Capture",
            |_state: &mut AppState, _tx: &mut Tx| {},
        ),
        MenuItem::new(
            "Quit Prophesee Capture",
            |_state: &mut AppState, tx: &mut Tx| {
                tx.request_quit();
            },
        ),
    ]
}
