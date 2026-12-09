use gpui::{App, Entity, Render, Task, Window, WindowHandle, WindowOptions};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_WINDOW_OPEN_TICKET: AtomicU64 = AtomicU64::new(1);

pub fn open_window_task<V: Render + 'static>(
    cx: &mut App,
    options: WindowOptions,
    build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Task<gpui::Result<WindowHandle<V>>> {
    cx.open_window(options, build_root_view)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowOpenTicket(u64);

pub enum WindowSlot<V: 'static> {
    Closed,
    Opening(WindowOpenTicket),
    Open(WindowHandle<V>),
}

impl<V: 'static> Default for WindowSlot<V> {
    fn default() -> Self {
        Self::Closed
    }
}

impl<V: 'static> WindowSlot<V> {
    pub fn active_handle(&self) -> Option<WindowHandle<V>> {
        match self {
            Self::Open(handle) => Some(*handle),
            Self::Closed | Self::Opening(_) => None,
        }
    }

    pub fn is_ticket_active(&self, ticket: WindowOpenTicket) -> bool {
        matches!(self, Self::Opening(current) if *current == ticket)
    }

    pub fn begin_opening(&mut self) -> Option<WindowOpenTicket> {
        match self {
            Self::Closed => {
                let ticket =
                    WindowOpenTicket(NEXT_WINDOW_OPEN_TICKET.fetch_add(1, Ordering::Relaxed));
                *self = Self::Opening(ticket);
                Some(ticket)
            }
            Self::Opening(_) | Self::Open(_) => None,
        }
    }

    pub fn finish_opening(&mut self, ticket: WindowOpenTicket, handle: WindowHandle<V>) -> bool {
        match self {
            Self::Opening(current) if *current == ticket => {
                *self = Self::Open(handle);
                true
            }
            Self::Closed | Self::Opening(_) | Self::Open(_) => false,
        }
    }

    pub fn fail_opening(&mut self, ticket: WindowOpenTicket) -> bool {
        match self {
            Self::Opening(current) if *current == ticket => {
                *self = Self::Closed;
                true
            }
            Self::Closed | Self::Opening(_) | Self::Open(_) => false,
        }
    }

    pub fn replace_open(&mut self, handle: WindowHandle<V>) -> Option<WindowHandle<V>> {
        match std::mem::replace(self, Self::Open(handle)) {
            Self::Open(previous) => Some(previous),
            Self::Closed | Self::Opening(_) => None,
        }
    }

    pub fn close(&mut self) -> Option<WindowHandle<V>> {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(handle) => Some(handle),
            Self::Closed | Self::Opening(_) => None,
        }
    }
}

impl<V: Render + 'static> WindowSlot<V> {
    pub fn live_handle(&mut self, cx: &App) -> Option<WindowHandle<V>> {
        match self {
            Self::Open(handle) if handle.read(cx).is_ok() => Some(*handle),
            Self::Open(_) => {
                *self = Self::Closed;
                None
            }
            Self::Closed | Self::Opening(_) => None,
        }
    }

    pub fn is_open(&self, cx: &App) -> bool {
        self.active_handle()
            .is_some_and(|handle| handle.read(cx).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::{WindowSlot, open_window_task};
    use gpui::{
        AppContext, Context, IntoElement, Render, TestAppContext, Window, WindowOptions, div,
    };
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct DummyView;

    impl Render for DummyView {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<'_, Self>,
        ) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    async fn window_slot_enforces_explicit_lifecycle_transitions(cx: &mut TestAppContext) {
        let mut slot = WindowSlot::<DummyView>::default();
        assert!(slot.active_handle().is_none());

        let opened = cx
            .update(|app| {
                open_window_task(app, WindowOptions::default(), |_, app| {
                    app.new(|_| DummyView)
                })
            })
            .await
            .expect("open dummy window");

        let first = slot.begin_opening().expect("first opening ticket");
        assert!(slot.is_ticket_active(first));
        assert!(slot.begin_opening().is_none());
        assert!(slot.fail_opening(first));
        assert!(!slot.is_ticket_active(first));
        assert!(!slot.fail_opening(first));
        assert!(!slot.finish_opening(first, opened));

        let second = slot.begin_opening().expect("second opening ticket");
        assert_ne!(first, second);
        assert!(!slot.is_ticket_active(first));
        assert!(!slot.fail_opening(first));
        assert!(!slot.finish_opening(first, opened));
        assert!(slot.finish_opening(second, opened));
        assert!(!slot.is_ticket_active(second));
        assert_eq!(slot.active_handle(), Some(opened));
        assert!(slot.begin_opening().is_none());
        assert!(!slot.fail_opening(second));
        assert!(!slot.finish_opening(second, opened));
        assert!(cx.update(|app| slot.is_open(app)));
        assert_eq!(cx.update(|app| slot.live_handle(app)), Some(opened));

        let replacement = cx
            .update(|app| {
                open_window_task(app, WindowOptions::default(), |_, app| {
                    app.new(|_| DummyView)
                })
            })
            .await
            .expect("open replacement dummy window");
        assert_eq!(slot.replace_open(replacement), Some(opened));
        assert_eq!(slot.active_handle(), Some(replacement));

        opened
            .update(cx, |_, window, _| window.remove_window())
            .expect("remove first dummy window");
        replacement
            .update(cx, |_, window, _| window.remove_window())
            .expect("remove replacement dummy window");
        assert!(!cx.update(|app| slot.is_open(app)));
        assert_eq!(cx.update(|app| slot.live_handle(app)), None);
        assert!(slot.active_handle().is_none());
    }

    #[gpui::test]
    async fn closing_an_opening_slot_prevents_stale_ticket_from_opening(cx: &mut TestAppContext) {
        let built = Rc::new(Cell::new(false));
        let built_flag = built.clone();
        let slot = Rc::new(RefCell::new(WindowSlot::<DummyView>::default()));
        let ticket = slot.borrow_mut().begin_opening().expect("opening ticket");
        let task_slot = slot.clone();
        cx.update(|app| {
            app.spawn(async move |cx| {
                let open_task = cx.update(|app| {
                    task_slot.borrow().is_ticket_active(ticket).then(|| {
                        open_window_task(app, WindowOptions::default(), move |_, app| {
                            built_flag.set(true);
                            app.new(|_| DummyView)
                        })
                    })
                });
                let Some(open_task) = open_task else {
                    return;
                };
                if let Ok(handle) = open_task.await
                    && !task_slot.borrow_mut().finish_opening(ticket, handle)
                {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            })
            .detach();
        });
        assert!(slot.borrow_mut().close().is_none());
        cx.run_until_parked();
        assert!(!built.get());
        assert!(slot.borrow().active_handle().is_none());
    }

    #[gpui::test]
    async fn closing_after_window_task_starts_removes_stale_window(cx: &mut TestAppContext) {
        let slot = Rc::new(RefCell::new(WindowSlot::<DummyView>::default()));
        let ticket = slot.borrow_mut().begin_opening().expect("opening ticket");
        let open_task = cx.update(|app| {
            open_window_task(app, WindowOptions::default(), |_, app| {
                app.new(|_| DummyView)
            })
        });
        assert!(slot.borrow_mut().close().is_none());
        let handle = open_task.await.expect("open dummy window");
        assert!(!slot.borrow_mut().finish_opening(ticket, handle));
        handle
            .update(cx, |_, window, _| window.remove_window())
            .expect("remove stale window");
        assert!(cx.update(|app| handle.read(app).is_err()));
    }
}
