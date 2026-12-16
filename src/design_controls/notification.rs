use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Div, Role, Stateful, div, rems, rgb};

use super::alert::{AlertState, alert};
use super::button::{ActionButtonSpec, ActionEmphasis, action_button};
use super::scroll::nested_y_scroll;
use crate::ui_design::{
    HAIRLINE_REM, NOTIFICATION_TRAY_MAX_HEIGHT_REM, NOTIFICATION_TRAY_WIDTH_REM, Palette,
    RAIL_CONTROL_GAP_REM, SPACE_SM_REM, VIEWPORT_INSET_REM,
};

pub(crate) struct NotificationTrayEntry<K> {
    pub(crate) key: K,
    pub(crate) alert_id: &'static str,
    pub(crate) dismiss_selector: &'static str,
    pub(crate) dismiss_label: &'static str,
    pub(crate) state: AlertState,
    pub(crate) body: Vec<AnyElement>,
    pub(crate) actions: Vec<AnyElement>,
}

pub(crate) fn notification_tray<K: Copy + 'static, V: 'static>(
    entries: Vec<NotificationTrayEntry<K>>,
    p: Palette,
    dismiss: impl Fn(&mut V, K, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let dismiss = Rc::new(dismiss);
    let items = entries
        .into_iter()
        .map(|entry| {
            let NotificationTrayEntry {
                key,
                alert_id,
                dismiss_selector,
                dismiss_label,
                state,
                body,
                mut actions,
            } = entry;
            let dismiss = Rc::clone(&dismiss);
            let dismiss_button = action_button(
                ActionButtonSpec {
                    id: dismiss_selector,
                    label: dismiss_label,
                    description: "Hide this notification.",
                    emphasis: ActionEmphasis::Secondary,
                },
                p,
                move |this, cx| dismiss(this, key, cx),
                cx,
            );
            actions.push(dismiss_button.into_any_element());
            alert(alert_id, state, p, body, actions).into_any_element()
        })
        .collect::<Vec<_>>();
    let list = nested_y_scroll(
        div()
            .id("notification-tray-list")
            .debug_selector(|| "notification-tray-list".to_owned())
            .w_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(rems(RAIL_CONTROL_GAP_REM))
            .children(items),
    );
    div()
        .id("notification-tray")
        .debug_selector(|| "notification-tray".to_owned())
        .role(Role::Complementary)
        .aria_label("Notifications")
        .occlude()
        .absolute()
        .top(rems(VIEWPORT_INSET_REM))
        .right(rems(VIEWPORT_INSET_REM))
        .w(rems(NOTIFICATION_TRAY_WIDTH_REM))
        .max_w(rems(NOTIFICATION_TRAY_WIDTH_REM))
        .max_h(rems(NOTIFICATION_TRAY_MAX_HEIGHT_REM))
        .flex()
        .flex_col()
        .rounded_lg()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .p(rems(SPACE_SM_REM))
        .child(list)
}
