use super::*;
use gpui::MouseButton::{self, Left, Right};
use rustrdp::remote_app::{Notification, NotificationId, NotifyAction, WindowImage};

#[derive(Default)]
pub(in crate::app::rdp_view) struct Shell {
    pub(super) tabs: TabGroups,
    icons: BTreeMap<NotificationId, TrayIcon>,
    pressed: std::collections::HashMap<MouseButton, NotificationId>,
    windows: BTreeMap<(u32, bool), Arc<RenderImage>>,
}

#[derive(Default)]
pub(super) struct TabGroups {
    tabs: Vec<(u32, u32)>,
    active: BTreeMap<u32, u32>,
}

impl TabGroups {
    pub(super) fn is_tab(&self, id: u32) -> bool {
        self.tabs.iter().any(|&(_, tab)| tab == id)
    }
    pub(super) fn remove(&mut self, id: u32) {
        self.tabs.retain(|&(owner, tab)| owner != id && tab != id);
        self.active.retain(|owner, tab| *owner != id && *tab != id);
    }

    pub(super) fn apply(&mut self, message: rustrdp::remote_app::TaskbarTab) {
        use rustrdp::remote_app::TaskbarTab::*;
        match message {
            Register { owner, tab } if owner != tab => {
                self.tabs.retain(|&(_, id)| id != tab);
                self.active.retain(|_, id| *id != tab);
                if self.tabs.len() < 256 {
                    self.tabs.push((owner, tab));
                }
            }
            Unregister(id) => self.remove(id),
            Order { tab, before } => {
                if let Some(at) = self.tabs.iter().position(|&(_, id)| id == tab) {
                    let item = self.tabs.remove(at);
                    let pos = self
                        .tabs
                        .iter()
                        .position(|&(owner, id)| owner == item.0 && Some(id) == before)
                        .unwrap_or(self.tabs.len());
                    self.tabs.insert(pos, item);
                }
            }
            Active { owner, tab } if self.tabs.contains(&(owner, tab)) => {
                self.active.insert(owner, tab);
            }
            // No thumbnail or Aero Peek previews are created by the panel.
            _ => {}
        }
    }

    pub(super) fn order(&self, windows: impl IntoIterator<Item = u32>) -> Vec<(u32, bool)> {
        let mut ids: BTreeSet<_> = windows.into_iter().collect();
        let mut result = Vec::with_capacity(ids.len());
        for owner in ids.clone() {
            if self
                .tabs
                .iter()
                .any(|&(group, id)| id == owner && ids.contains(&group))
                || !ids.remove(&owner)
            {
                continue;
            }
            result.push((owner, false));
            for &(group, id) in &self.tabs {
                if group == owner && ids.remove(&id) {
                    result.push((id, self.active.get(&group) == Some(&id)));
                }
            }
        }
        result.extend(ids.into_iter().map(|id| (id, false)));
        result
    }
}

struct TrayIcon {
    state: Notification,
    image: Option<Arc<RenderImage>>,
    balloon: Option<Task<()>>,
}

fn texture(image: &WindowImage) -> Option<Arc<RenderImage>> {
    let (w, h) = image.size();
    let buffer = image::RgbaImage::from_raw(u32::from(w), u32::from(h), image.pixels().to_vec())?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

impl Shell {
    fn visible(&self, id: NotificationId) -> bool {
        self.icons.get(&id).is_some_and(|icon| !icon.state.hidden)
    }
    fn update(&mut self, state: Notification) -> Vec<Arc<RenderImage>> {
        if state.hidden {
            self.forget_presses(state.id);
        }
        let mut old = self.icons.remove(&state.id);
        let image = if let Some(icon) = old.as_mut().filter(|old| old.state.image == state.image) {
            icon.image.take()
        } else {
            state.image.as_ref().and_then(texture)
        };
        let balloon = old
            .as_mut()
            .filter(|old| !state.hidden && old.state.balloon == state.balloon)
            .and_then(|old| old.balloon.take());
        self.icons.insert(
            state.id,
            TrayIcon {
                state,
                image,
                balloon,
            },
        );
        old.and_then(|i| i.image).into_iter().collect()
    }
    fn forget_presses(&mut self, id: NotificationId) {
        self.pressed.retain(|_, owner| *owner != id);
    }

    pub(super) fn remove(&mut self, id: NotificationId) -> Vec<Arc<RenderImage>> {
        self.forget_presses(id);
        self.icons
            .remove(&id)
            .and_then(|i| i.image)
            .into_iter()
            .collect()
    }
    pub(super) fn replace_window(
        &mut self,
        window: &Window,
        id: u32,
        overlay: bool,
        image: Option<WindowImage>,
    ) {
        let key = (id, overlay);
        if let Some(previous) = self.windows.remove(&key) {
            render::retire_images(window, vec![previous]);
        }
        if let Some(texture) = image.as_ref().and_then(texture) {
            self.windows.insert(key, texture);
        }
    }
    pub(in crate::app::rdp_view) fn clear(&mut self, window: &Window) {
        let shell = std::mem::take(self);
        render::retire_images(
            window,
            shell
                .windows
                .into_values()
                .chain(shell.icons.into_values().filter_map(|i| i.image))
                .collect(),
        );
    }
    pub(super) fn window_image(&self, id: u32) -> Option<AnyElement> {
        let image = self.windows.get(&(id, false))?;
        Some(
            div()
                .relative()
                .size(px(20.))
                .child(gpui::img(image.clone()).size_full())
                .when_some(self.windows.get(&(id, true)), |icon, overlay| {
                    icon.child(
                        gpui::img(overlay.clone())
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size(px(11.)),
                    )
                })
                .into_any_element(),
        )
    }
}

impl RdpView {
    fn notify_action(
        &mut self,
        id: NotificationId,
        action: NotifyAction,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.applications.shell.visible(id) || self.window_state.prompts.is_busy() {
            return false;
        }
        self.send(
            RdpCommand::RemoteApp(RemoteAppCommand::Notify { id, action }),
            cx,
        )
    }

    fn press_notification(
        &mut self,
        id: NotificationId,
        event: &gpui::MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let action = match (event.button, event.click_count) {
            (Left, 2) => NotifyAction::DoubleClick,
            (Left, _) => NotifyAction::LeftDown,
            (Right, 2) => NotifyAction::RightDoubleClick,
            (Right, _) => NotifyAction::RightDown,
            _ => return,
        };
        if self.notify_action(id, action, cx) {
            self.applications.shell.pressed.insert(event.button, id);
        }
    }

    fn release_notification(&mut self, button: MouseButton, cx: &mut Context<Self>) {
        if let Some(id) = self.applications.shell.pressed.remove(&button) {
            let action = if button == Left {
                NotifyAction::LeftUp
            } else {
                NotifyAction::RightUp
            };
            self.notify_action(id, action, cx);
        }
    }

    pub(in crate::app::rdp_view) fn release_notification_buttons(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        for button in [Left, Right] {
            self.release_notification(button, cx);
        }
    }

    pub(super) fn notification(
        &mut self,
        n: Notification,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let id = n.id;
        let show = !n.hidden
            && n.version >= 3
            && n.balloon.is_some()
            && self
                .applications
                .shell
                .icons
                .get(&id)
                .is_none_or(|old| old.state.hidden || old.state.balloon != n.balloon);
        render::retire_images(window, self.applications.shell.update(n));
        if !show || self.window_state.is_locked() {
            return;
        }
        if let Some(icon) = self.applications.shell.icons.get_mut(&id)
            && let Some(balloon) = &icon.state.balloon
        {
            let duration =
                std::time::Duration::from_millis(u64::from(balloon.timeout.clamp(1000, 30000)));
            icon.balloon = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(duration).await;
                let _ = view.update(cx, |this, cx| {
                    this.finish_balloon(id, NotifyAction::BalloonTimeout, cx);
                });
            }));
            self.notify_action(id, NotifyAction::BalloonShow, cx);
        }
    }

    fn finish_balloon(&mut self, id: NotificationId, action: NotifyAction, cx: &mut Context<Self>) {
        if let Some(icon) = self.applications.shell.icons.get_mut(&id)
            && icon.balloon.take().is_some()
        {
            self.notify_action(id, action, cx);
            cx.notify();
        }
    }

    pub(super) fn notification_area(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut icons = self
            .applications
            .shell
            .icons
            .values()
            .filter(|i| !i.state.hidden)
            .peekable();
        icons.peek()?;
        // An icon owns its button until release, even if typing hides hover
        // or the server reorders the icons during the press.
        let owner = cx.weak_entity();
        let releases = gpui::canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture
                        && let Some(view) = owner.upgrade()
                        && view
                            .read(cx)
                            .applications
                            .shell
                            .pressed
                            .contains_key(&event.button)
                    {
                        view.update(cx, |this, cx| this.release_notification(event.button, cx));
                    }
                });
            },
        )
        .absolute();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .mt_3()
                .child(releases)
                .child(tr(i18n_key::RDP_REMOTE_APP_NOTIFICATIONS))
                .children(icons.enumerate().map(|(index, icon)| {
                    let id = icon.state.id;
                    let label = if icon.state.tooltip.is_empty() {
                        tr(i18n_key::RDP_REMOTE_APP_NOTIFICATION).to_owned()
                    } else {
                        icon.state.tooltip.clone()
                    };
                    let button = div()
                        .id(("remote-app-icon", index))
                        .debug_selector(|| format!("remote-app-icon-{index}"))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(ui::colors().surface))
                        .cursor_pointer()
                        .when_some(icon.image.as_ref(), |row, image| {
                            row.child(gpui::img(image.clone()).size(px(20.)).flex_shrink_0())
                        })
                        .child(div().truncate().child(label))
                        .on_any_mouse_down(cx.listener(move |this, event, _, cx| {
                            this.press_notification(id, event, cx);
                        }));
                    div().flex().flex_col().child(button).when_some(
                        icon.state
                            .balloon
                            .as_ref()
                            .filter(|_| icon.balloon.is_some()),
                        |row, b| {
                            row.child(
                                div()
                                    .id(("remote-app-balloon", index))
                                    .px_3()
                                    .py_2()
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .child(b.title.clone())
                                    .child(b.text.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.finish_balloon(id, NotifyAction::BalloonClick, cx)
                                    })),
                            )
                        },
                    )
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn notification_press_keeps_its_owner_across_typing_and_icon_changes(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, _session) = super::super::super::test_support::connected_desktop(app);
        let id = NotificationId { owner: 1, icon: 2 };
        view.update_in(cx, |view, window, cx| {
            view.config.remote_app = Some(rustterm::config::RdpRemoteApp {
                program: "||test".into(),
                ..Default::default()
            });
            view.notification(
                Notification {
                    id,
                    tooltip: "Sync".into(),
                    ..Default::default()
                },
                window,
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        let at = cx.debug_bounds("remote-app-icon-0").unwrap().center();
        for button in [Left, Right] {
            cx.simulate_mouse_down(at, button, Modifiers::default());
            cx.simulate_keystrokes("left");
            view.read_with(cx, |v, _| {
                assert_eq!(v.applications.shell.pressed.get(&button), Some(&id))
            });
            cx.simulate_mouse_up(at, button, Modifiers::default());
            view.read_with(cx, |v, _| assert!(v.applications.shell.pressed.is_empty()));
        }
        cx.simulate_mouse_down(at, Left, Modifiers::default());
        view.update_in(cx, |v, window, cx| {
            assert_eq!(v.applications.shell.pressed.get(&Left), Some(&id));
            v.notification(
                Notification {
                    id,
                    hidden: true,
                    ..Default::default()
                },
                window,
                cx,
            );
            assert!(v.applications.shell.pressed.is_empty());
        });
    }

    #[test]
    fn taskbar_tab_order_is_scoped_to_the_owner_and_removed_with_it() {
        use rustrdp::remote_app::TaskbarTab::*;
        let mut groups = TabGroups::default();
        for (owner, tab) in [(1, 3), (2, 4), (1, 5)] {
            groups.apply(Register { owner, tab });
        }
        groups.apply(Order {
            tab: 5,
            before: Some(3),
        });
        groups.apply(Active { owner: 1, tab: 3 });
        assert_eq!(
            groups.order([1, 2, 3, 4, 5]),
            [(1, false), (5, false), (3, true), (2, false), (4, false)]
        );
        groups.remove(1);
        assert_eq!(
            groups.order([2, 3, 4, 5]),
            [(2, false), (4, false), (3, false), (5, false)]
        );
    }

    #[test]
    fn hiding_an_icon_keeps_it_out_of_the_session_and_prevents_actions() {
        let id = NotificationId { owner: 1, icon: 2 };
        let mut shell = Shell::default();
        let mut icon = Notification {
            id,
            tooltip: "Sync".into(),
            image: Some(WindowImage::new(1, 1, vec![0, 10, 30, 255]).unwrap()),
            ..Default::default()
        };
        assert!(shell.update(icon.clone()).is_empty());
        assert!(shell.visible(id));
        let first = shell.icons[&id].image.clone().unwrap();
        icon.tooltip = "Ready".into();
        assert!(shell.update(icon.clone()).is_empty());
        assert!(Arc::ptr_eq(
            &first,
            shell.icons[&id].image.as_ref().unwrap()
        ));
        icon.hidden = true;
        shell.update(icon);
        assert!(!shell.visible(id));
        assert_eq!(shell.remove(id).len(), 1);
        assert!(!shell.visible(id));
    }
}
