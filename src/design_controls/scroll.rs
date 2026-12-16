use gpui::ScrollEvent;
use gpui::prelude::*;

pub(crate) fn contain_scroll_propagation<E>(element: E) -> E
where
    E: InteractiveElement,
{
    element.on_scroll(|_: &ScrollEvent, _, cx| cx.stop_propagation())
}

pub(crate) fn nested_y_scroll<E>(element: E) -> E
where
    E: Styled + StatefulInteractiveElement,
{
    contain_scroll_propagation(element.overflow_y_scroll())
}
