use gpui::{App, Entity, Render, Task, Window, WindowHandle, WindowOptions};

pub fn open_window_task<V: Render + 'static>(
    cx: &mut App,
    options: WindowOptions,
    build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Task<gpui::Result<WindowHandle<V>>> {
    cx.open_window(options, build_root_view)
}

pub fn open_window_now<V: Render + 'static>(
    cx: &mut App,
    options: WindowOptions,
    build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> gpui::Result<WindowHandle<V>> {
    let task = open_window_task(cx, options, build_root_view);
    cx.foreground_executor().block_on(task)
}
