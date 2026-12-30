mod render;
use crate::app::resource_monitor::{ResourceMonitor, ResourceState, memory_percent};
use gpui::{App, Context, Entity, FocusHandle, Focusable, Subscription, Window};
pub(crate) use render::{bytes, percent, rate};

pub struct ResourceView {
    monitor: Entity<ResourceMonitor>,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    _subscription: Subscription,
}
impl Focusable for ResourceView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl ResourceView {
    pub fn new(monitor: Entity<ResourceMonitor>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&monitor, |_, _, cx| cx.notify());
        Self {
            monitor,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            _subscription: subscription,
        }
    }
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
    fn retry(&mut self, cx: &mut Context<Self>) {
        self.monitor.update(cx, |monitor, cx| monitor.retry(cx));
    }
    fn select_network(&mut self, name: String, cx: &mut Context<Self>) {
        self.monitor
            .update(cx, |monitor, cx| monitor.select_network(name, cx));
    }
}
