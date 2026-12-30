use super::*;
use gpui::{
    ContentMask, ElementInputHandler, EntityInputHandler, KeyDownEvent, KeyUpEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollEvent, UTF16Selection, WeakEntity, canvas,
};
use rustrdp::remote_app::Rect;
use rustterm::rdp::RdpTile;
use std::sync::Weak;

pub(super) struct ApplicationWindow {
    pub remote: RemoteWindow,
    pub window_state: WindowState,
    shortcuts: crate::app::interaction::ShortcutKeys,
    surface: surface::Surface,
    pub limits: SizeLimits,
    pub(super) follow_layout: bool,
    layout: u32,
    keyboard: keyboard::KeyboardState,
    owner: WeakEntity<RdpView>,
    sender: RdpSender,
    focus: FocusHandle,
    images: Vec<(Weak<RdpTile>, Arc<RenderImage>)>,
    bounds: Option<Bounds<Pixels>>,
    physical_modifiers: Modifiers,
    keys: BTreeSet<u16>,
    wheel: (f32, f32),
    preedit: String,
    selection: Range<usize>,
    clipboard: bool,
    removed: bool,
    local_move: bool,
    expected_size: gpui::Size<Pixels>,
    position_anchor: (Point<Pixels>, (i32, i32)),
    pub desktop_size: (u16, u16),
    hide_local_pointer: bool,
    #[cfg(any(target_os = "linux", windows))]
    cursor: cursor::HostCursor,
    resize_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ApplicationWindow {
    pub fn new(
        remote: RemoteWindow,
        owner: WeakEntity<RdpView>,
        sender: RdpSender,
        window_state: WindowState,
        clipboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        super::super::input::win32_wheel::install(window);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let entity = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            entity
                .update(cx, |this, _| {
                    if this.removed {
                        return true;
                    }
                    this.send(RdpCommand::RemoteApp(RemoteAppCommand::System {
                        window_id: this.remote.id,
                        command: SystemCommand::Close,
                    }));
                    false // Keep the window for any server-side save/confirmation dialog.
                })
                .unwrap_or(true)
        });
        let subscriptions = vec![
            cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                if !window.is_window_active() {
                    this.release();
                }
                this.activate(window.is_window_active(), cx);
                if window.is_window_active() {
                    this.focus.focus(window, cx);
                    this.sync_layout(cx);
                    this.sync_locks(window);
                }
                cx.notify();
            }),
            cx.on_blur(&focus, window, |this: &mut Self, _, _| this.release()),
            cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
                this.resized(window, cx)
            }),
            cx.on_release_in(window, |this: &mut Self, window, _| {
                if !this.removed && (window.is_window_active() || !this.keys.is_empty()) {
                    this.release();
                }
                this.clear_images(window);
            }),
        ];
        let position_anchor = (window.bounds().origin, remote.offset);
        let mut this = Self {
            remote,
            owner,
            follow_layout: false,
            layout: keyboard::layout(cx).layout,
            keyboard: Default::default(),
            sender,
            window_state,
            shortcuts: Default::default(),
            clipboard,
            limits: ((1, 1), (32767, 32767)),
            focus,
            surface: Default::default(),
            images: Vec::new(),
            bounds: None,
            physical_modifiers: window.modifiers(),
            keys: BTreeSet::new(),
            wheel: (0., 0.),
            preedit: String::new(),
            selection: 0..0,
            removed: false,
            local_move: false,
            expected_size: window.viewport_size(),
            position_anchor,
            desktop_size: (32767, 32767),
            hide_local_pointer: false,
            #[cfg(any(target_os = "linux", windows))]
            cursor: Default::default(),
            resize_task: None,
            _subscriptions: subscriptions,
        };
        // The prompt gate is shared with the session. Wayland keyboard focus
        // is specific to this surface, so never borrow the parent's observer.
        #[cfg(target_os = "linux")]
        {
            this.window_state.keyboard_source = Default::default();
        }
        if window.is_window_active() && this.remote.extended_style & 0x0800_0000 == 0 {
            this.activate(true, cx);
            this.sync_locks(window);
        }
        this
    }

    fn activate(&self, enabled: bool, cx: &mut Context<Self>) {
        if self.removed {
            return;
        }
        let _ = self.owner.update(cx, |owner, cx| {
            owner.set_application_active(self.remote.id, enabled, cx);
        });
        self.send(RdpCommand::RemoteApp(RemoteAppCommand::Activate {
            window_id: self.remote.id,
            enabled,
        }));
    }

    fn enabled(&self) -> bool {
        !self.removed && !self.window_state.is_locked() && !self.window_state.prompts.is_busy()
    }

    #[cfg(any(target_os = "linux", windows))]
    fn defer_cursor(&self, window: &Window, cx: &mut Context<Self>) {
        if self.cursor.needs_sync(self.hide_local_pointer) {
            cx.defer_in(window, |this, window, _| {
                let bounds = this.bounds.filter(|_| {
                    this.enabled() && this.hide_local_pointer && !this.images.is_empty()
                });
                this.cursor.apply(None, bounds, (1., 1.), window);
            });
        }
    }

    fn send(&self, command: RdpCommand) -> bool {
        if !self.enabled() && !matches!(command, RdpCommand::ReleaseAll) {
            return false;
        }
        match self.sender.try_send(command) {
            Ok(()) => true,
            Err(rustterm::rdp::RdpError::InputBusy) => {
                self.window_state
                    .record_values("rdp-remote-app-input-busy", vec![u64::from(self.remote.id)]);
                false
            }
            Err(_) => {
                self.sender.close();
                false
            }
        }
    }

    fn sync_layout(&mut self, cx: &App) {
        if !self.follow_layout {
            return;
        }
        let layout = keyboard::layout(cx);
        if layout.layout != 0
            && self.layout != layout.layout
            && self.send(RdpCommand::RemoteApp(RemoteAppCommand::InputProfile(
                rustrdp::remote_app::InputProfile::Keyboard {
                    layout: layout.layout,
                    language: layout.language,
                },
            )))
        {
            self.layout = layout.layout;
        }
    }

    pub fn release(&mut self) {
        self.shortcuts.clear();
        self.keyboard.release();
        let _ = self.sender.try_send(RdpCommand::ReleaseAll);
        self.keys.clear();
        self.physical_modifiers = Modifiers::default();
        self.preedit.clear();
        self.selection = 0..0;
    }

    pub fn remove(&mut self, window: &mut Window) {
        self.removed = true;
        self.resize_task = None;
        if window.is_window_active() || !self.keys.is_empty() {
            self.release();
        }
        self.clear_images(window);
        window.remove_window();
    }

    pub fn update_remote(
        &mut self,
        remote: RemoteWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.set_window_title(&remote.title);
        let content = surface::content(&remote);
        let scale = window.scale_factor().max(1.);
        let size = size(
            px((content.right - content.left) as f32 / scale),
            px((content.bottom - content.top) as f32 / scale),
        );
        if self.remote.size != remote.size || self.remote.client_size != remote.client_size {
            self.resize_task = None;
            self.expected_size = size;
            window.resize(size);
        }
        if self.remote.offset != remote.offset {
            self.position_anchor = (window.bounds().origin, remote.offset);
        }
        self.remote = remote;
        cx.notify();
    }

    pub fn local_move_size(
        &mut self,
        start: bool,
        kind: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled() {
            return;
        }
        self.local_move = start;
        if !start {
            self.resize_task = None;
            self.release();
            return;
        }
        #[cfg(windows)]
        {
            self.local_move = if kind == 9 {
                crate::app::window_controls::start_move(window)
            } else {
                crate::app::window_controls::start_resize(window, kind)
            };
        }
        #[cfg(not(windows))]
        use gpui::ResizeEdge;
        #[cfg(not(windows))]
        match kind {
            1 => window.start_window_resize(ResizeEdge::Left),
            2 => window.start_window_resize(ResizeEdge::Right),
            3 => window.start_window_resize(ResizeEdge::Top),
            4 => window.start_window_resize(ResizeEdge::TopLeft),
            5 => window.start_window_resize(ResizeEdge::TopRight),
            6 => window.start_window_resize(ResizeEdge::Bottom),
            7 => window.start_window_resize(ResizeEdge::BottomLeft),
            8 => window.start_window_resize(ResizeEdge::BottomRight),
            9 => window.start_window_move(),
            _ => {
                self.local_move = false;
            } // keyboard operations stay on the server
        }
        // Also finish a drag cancelled before the first configure event.
        self.resized(window, cx);
    }

    fn resized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        let moved = window.bounds().origin != self.position_anchor.0;
        if (size == self.expected_size && !self.local_move && !moved) || !self.enabled() {
            return;
        }
        self.expected_size = size;
        let scale = window.scale_factor();
        let content = surface::content(&self.remote);
        let border = (
            self.remote.size.0 as i32 - (content.right - content.left),
            self.remote.size.1 as i32 - (content.bottom - content.top),
        );
        let width = (f32::from(size.width) * scale).round() as i32 + border.0;
        let height = (f32::from(size.height) * scale).round() as i32 + border.1;
        let min = self.limits.0;
        let max = self.limits.1;
        let width = width.clamp(
            i32::from(min.0).max(1),
            i32::from(max.0).max(i32::from(min.0)).max(1),
        );
        let height = height.clamp(
            i32::from(min.1).max(1),
            i32::from(max.1).max(i32::from(min.1)).max(1),
        );
        let delta = window.bounds().origin - self.position_anchor.0;
        let mut bounds = self.remote.bounds();
        bounds.left = (self.position_anchor.1.0 + (f32::from(delta.x) * scale).round() as i32)
            .clamp(0, (i32::from(self.desktop_size.0) - width).max(0));
        bounds.top = (self.position_anchor.1.1 + (f32::from(delta.y) * scale).round() as i32)
            .clamp(0, (i32::from(self.desktop_size.1) - height).max(0));
        bounds.right = bounds.left.saturating_add(width).min(32767);
        bounds.bottom = bounds.top.saturating_add(height).min(32767);
        let margins = self.remote.resize_margins;
        bounds.left = bounds.left.saturating_sub(margins[0] as i32).max(-32768);
        bounds.top = bounds.top.saturating_sub(margins[1] as i32).max(-32768);
        bounds.right = bounds.right.saturating_add(margins[2] as i32).min(32767);
        bounds.bottom = bounds.bottom.saturating_add(margins[3] as i32).min(32767);
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |this, _| {
                this.send(RdpCommand::RemoteApp(RemoteAppCommand::Move {
                    window_id: this.remote.id,
                    bounds,
                }));
                this.local_move = false;
                this.release();
            });
        }));
    }

    pub fn clear_images(&mut self, window: &mut Window) {
        super::super::render::retire_images(
            window,
            self.images.drain(..).map(|(_, image)| image).collect(),
        );
    }

    pub fn update_frame(
        &mut self,
        frame: &RdpFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), rustterm::rdp::RdpError> {
        self.desktop_size = (frame.width, frame.height);
        let mut repaint = self.hide_local_pointer != frame.hide_local_pointer;
        self.hide_local_pointer = frame.hide_local_pointer;
        if let Some(remote) = frame.remote_windows.iter().find(|w| w.id == self.remote.id) {
            let changed = self.surface.update(remote, frame);
            // Locking retires GPU images while keeping obscured window pixels.
            if changed || self.images.len() != self.surface.tiles.len() {
                self.refresh_images(window)?;
                repaint = true;
            }
        }
        if repaint {
            cx.notify();
        }
        Ok(())
    }

    fn refresh_images(&mut self, window: &mut Window) -> Result<(), rustterm::rdp::RdpError> {
        let mut retired = Vec::new();
        if self.images.len() > self.surface.tiles.len() {
            retired.extend(
                self.images
                    .drain(self.surface.tiles.len()..)
                    .map(|(_, image)| image),
            );
        }
        for (index, tile) in self.surface.tiles.iter().enumerate() {
            let source = Arc::downgrade(tile);
            if self
                .images
                .get(index)
                .is_some_and(|(previous, _)| previous.ptr_eq(&source))
            {
                continue;
            }
            let buffer = match super::super::render::tile_buffer(tile) {
                Ok(buffer) => buffer,
                Err(error) => {
                    self.clear_images(window);
                    super::super::render::retire_images(window, retired);
                    return Err(error);
                }
            };
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            if let Some(previous) = self.images.get_mut(index) {
                retired.push(std::mem::replace(previous, (source, image)).1);
            } else {
                self.images.push((source, image));
            }
        }
        super::super::render::retire_images(window, retired);
        Ok(())
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        self.bounds = Some(bounds);
        if self.window_state.is_locked() {
            return;
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for (tile, (_, image)) in self.surface.tiles.iter().zip(&self.images) {
                let region = Bounds::new(point(tile.x, tile.y), size(tile.width, tile.height));
                let core = super::super::render::tile_bounds(
                    region,
                    bounds,
                    self.surface.size,
                    window.scale_factor(),
                );
                let padded = super::super::render::padded_tile_bounds(core, region.size);
                window.with_content_mask(Some(ContentMask { bounds: core }), |window| {
                    let _ = window.paint_image(
                        padded,
                        padded,
                        Default::default(),
                        image.clone(),
                        0,
                        false,
                    );
                });
            }
        });
    }

    fn position(&self, position: Point<Pixels>) -> Option<(u16, u16)> {
        application_position(self.bounds?, surface::content(&self.remote), position)
    }

    fn keyboard_focused(&self, window: &Window) -> bool {
        self.enabled()
            && !self.local_move
            && window.is_window_active()
            && self.focus.is_focused(window)
    }

    fn sync_locks(&mut self, window: &Window) {
        if self.keyboard_focused(window)
            && self.preedit.is_empty()
            && self.keys.is_empty()
            && let Some(locks) = self.keyboard.snapshot(&self.window_state, window)
            && self.keyboard.needs_sync(locks, false)
            && self.send(RdpCommand::SynchronizeKeyboard(locks))
        {
            self.keyboard.local = Some(locks);
        }
    }

    fn apply_modifiers(
        &mut self,
        previous: Modifiers,
        current: Modifiers,
        forward_presses: bool,
    ) -> bool {
        for (scancode, pressed) in
            super::super::input::modifier_changes(previous, current, &self.keys, forward_presses)
                .into_iter()
                .flatten()
        {
            if !self.send(RdpCommand::Key { scancode, pressed }) {
                return false;
            }
            if pressed {
                self.keys.insert(scancode);
            } else {
                self.keys.remove(&scancode);
            }
        }
        true
    }

    fn modifiers_changed(
        &mut self,
        event: &gpui::ModifiersChangedEvent,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        // Windows reports a modifier snapshot before GPUI activates the
        // window. Remember held keys without forwarding the host's Alt+Tab.
        let previous = std::mem::replace(&mut self.physical_modifiers, event.modifiers);
        if self.keyboard_focused(window) {
            self.apply_modifiers(previous, event.modifiers, self.preedit.is_empty());
            self.sync_locks(window);
        }
    }

    fn sync_modifiers(&mut self, current: Modifiers) -> bool {
        self.apply_modifiers(Modifiers::none(), current, true)
    }

    fn commit_text(&mut self, text: &str) {
        // One IMM message can commit a result and start the next composition.
        // Only losing keyboard ownership tears down the native IME context.
        self.preedit.clear();
        self.selection = 0..0;
        if !text.is_empty() && self.sync_modifiers(Modifiers::none()) {
            self.send(RdpCommand::Unicode(text.to_owned()));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keyboard_focused(window) || !self.preedit.is_empty() {
            return;
        }
        // A paste key still belongs to the shortcut if Ctrl or Shift is released first.
        if self.shortcuts.is_repeat(event, false, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        self.sync_layout(cx);
        self.sync_locks(window);
        let key = &event.keystroke;
        if self.clipboard && super::super::input::starts_remote_copy(event, &self.keys) {
            let _ = self.owner.update(cx, |owner, cx| {
                owner.set_application_active(self.remote.id, true, cx);
                owner.start_remote_copy(cx)
            });
        }
        if super::super::input::platform_composes(event) {
            self.sync_modifiers(Modifiers::none());
            return;
        }
        if let Some(text) = crate::app::text_input::alt_gr_text(key) {
            self.commit_text(text);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if let Some(shortcut) =
            super::super::input::paste_shortcut(&key.key, key.modifiers, self.clipboard)
        {
            if self.shortcuts.consume(event, window, cx) {
                let _ = self.owner.update(cx, |owner, cx| {
                    owner.set_application_active(self.remote.id, true, cx);
                    owner.start_clipboard_action(Some(shortcut), window, cx);
                });
            }
            return;
        }
        if let Some((scancode, modifiers)) =
            super::super::input::key_scancode(key, window.modifiers(), window.capslock().on)
        {
            // Focus loss releases every key. A repeat cannot start a new press.
            if (!event.is_held || self.keys.contains(&scancode))
                && self.sync_modifiers(modifiers)
                && self.send(RdpCommand::Key {
                    scancode,
                    pressed: true,
                })
            {
                self.keys.insert(scancode);
            }
            cx.stop_propagation();
            // Suppress platform text dispatch for scancode input, so Windows'
            // own IME receives letters even when the host layout is English.
            window.prevent_default();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.release(&event.keystroke.key);
        if !self.keyboard_focused(window) {
            return;
        }
        if let Some(scancode) = super::super::input::scancode(&event.keystroke.key)
            && self.keys.remove(&scancode)
        {
            self.send(RdpCommand::Key {
                scancode,
                pressed: false,
            });
        }
        self.apply_modifiers(self.physical_modifiers, event.keystroke.modifiers, false);
        self.sync_locks(window);
        cx.stop_propagation();
    }

    fn mouse(
        &mut self,
        button: MouseButton,
        pressed: bool,
        position: Point<Pixels>,
        modifiers: Modifiers,
    ) {
        if self.local_move || !self.sync_modifiers(modifiers) {
            return;
        }
        let button = match button {
            MouseButton::Left => RdpMouseButton::Left,
            MouseButton::Right => RdpMouseButton::Right,
            MouseButton::Middle => RdpMouseButton::Middle,
            MouseButton::Navigate(gpui::NavigationDirection::Back) => RdpMouseButton::Back,
            MouseButton::Navigate(gpui::NavigationDirection::Forward) => RdpMouseButton::Forward,
        };
        if let Some((x, y)) = self.position(position) {
            self.send(RdpCommand::MouseButton {
                button,
                pressed,
                x,
                y,
            });
        }
    }
}

fn application_position(
    bounds: Bounds<Pixels>,
    rect: Rect,
    position: Point<Pixels>,
) -> Option<(u16, u16)> {
    let dimensions = (
        u16::try_from(rect.right - rect.left).ok()?,
        u16::try_from(rect.bottom - rect.top).ok()?,
    );
    let (x, y) = super::super::render::map_position(position, bounds, bounds, dimensions, true)?;
    Some((
        (rect.left + i32::from(x)).clamp(0, 32767) as u16,
        (rect.top + i32::from(y)).clamp(0, 32767) as u16,
    ))
}

impl Render for ApplicationWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        #[cfg(any(target_os = "linux", windows))]
        self.defer_cursor(window, cx);
        let mut root = div()
            .id("remote-app")
            .size_full()
            .overflow_hidden()
            .relative()
            .bg(rgb(0x202020))
            .cursor(gpui::CursorStyle::Arrow)
            .text_color(rgb(0xffffff))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed));
        if self.window_state.is_locked() {
            return root.child(tr(i18n_key::RDP_REMOTE_APP_SUSPENDED));
        }
        for button in MouseButton::all() {
            root = root
                .on_mouse_down(
                    button,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.mouse(button, true, event.position, event.modifiers);
                    }),
                )
                .on_mouse_up(
                    button,
                    cx.listener(move |this, event: &MouseUpEvent, _, _| {
                        this.mouse(button, false, event.position, event.modifiers)
                    }),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(move |this, event: &MouseUpEvent, _, _| {
                        this.mouse(button, false, event.position, event.modifiers)
                    }),
                );
        }
        root.on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            #[cfg(any(target_os = "linux", windows))]
            this.defer_cursor(window, cx);
            if !this.local_move
                && let Some((x, y)) = this.position(event.position)
            {
                this.send(RdpCommand::Pointer { x, y });
            }
        }))
        .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
            if let Some((x, y)) = this.position(event.position) {
                for (horizontal, delta) in
                    super::super::input::window_wheel_deltas(event, &mut this.wheel, window)
                {
                    if delta != 0 {
                        this.send(RdpCommand::Wheel {
                            horizontal,
                            delta,
                            x,
                            y,
                        });
                    }
                }
            }
            cx.stop_propagation();
        }))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    entity.update(cx, |this, cx| {
                        if this.enabled() {
                            #[cfg(windows)]
                            if this.preedit.is_empty() {
                                let status = this
                                    .owner
                                    .upgrade()
                                    .filter(|_| this.focus.is_focused(window))
                                    .and_then(|owner| owner.read(cx).keyboard.remote_ime);
                                this.keyboard.host_ime.prepare(status, window, cx, |view| {
                                    &mut view.keyboard.host_ime
                                });
                            }
                            window.handle_input(
                                &this.focus,
                                ElementInputHandler::new(bounds, entity.clone()),
                                cx,
                            );
                        }
                        this.paint(bounds, window);
                    });
                },
            )
            .size_full(),
        )
        .when(!self.preedit.is_empty(), |root| {
            root.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .bg(rgb(0x202020))
                    .child(self.preedit.clone()),
            )
        })
    }
}

impl EntityInputHandler for ApplicationWindow {
    fn accepts_text_input(&self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        self.keyboard.host_ime.accepts_text_input(cx)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = super::super::input::utf16_range(&self.preedit, range);
        *adjusted = Some(
            self.preedit[..bytes.start].encode_utf16().count()
                ..self.preedit[..bytes.end].encode_utf16().count(),
        );
        Some(self.preedit[bytes].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.selection.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.preedit.is_empty()).then(|| 0..self.preedit.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit.clear();
        self.selection = 0..0;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keyboard_focused(window)
            && text.len() <= 8192
            && !text.chars().any(char::is_control)
        {
            self.commit_text(text);
            cx.notify();
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.keyboard_focused(window)
            || !self.accepts_text_input(window, cx)
            || text.chars().any(char::is_control)
        {
            return;
        }
        let bytes = range
            .map(|r| super::super::input::utf16_range(&self.preedit, r))
            .unwrap_or(0..self.preedit.len());
        if self.preedit.len() - bytes.len() + text.len() > 8192 {
            return;
        }
        let start = self.preedit[..bytes.start].encode_utf16().count();
        self.preedit.replace_range(bytes, text);
        let length = text.encode_utf16().count();
        self.selection = selected
            .map(|r| {
                start + r.start.min(length)..start + r.end.min(length).max(r.start.min(length))
            })
            .unwrap_or(start + length..start + length);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            point(bounds.origin.x, bounds.bottom() - px(24.)),
            size(px(1.), px(24.)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", windows))]
    fn with_remote_app(
        app: &mut gpui::TestAppContext,
        check: impl FnOnce(gpui::Entity<ApplicationWindow>, &mut gpui::VisualTestContext),
    ) {
        let (desktop, cx, _session) = super::super::super::test_support::connected_desktop(app);
        let (sender, state) = desktop.read_with(cx, |view, _| {
            (view.sender.clone().unwrap(), view.window_state.clone())
        });
        let (remote, cx) = cx.cx.add_window_view(|window, cx| {
            window.activate_window();
            ApplicationWindow::new(
                RemoteWindow {
                    id: 1,
                    size: (640, 480),
                    show_state: 5,
                    ..Default::default()
                },
                desktop.downgrade(),
                sender,
                state,
                true,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        check(remote, cx);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_keeps_typing_on_the_server_after_a_local_preedit(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            remote.update_in(cx, |app, window, cx| {
                assert!(app.focus.is_focused(window));
                assert!(!app.accepts_text_input(window, cx));
                app.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert!(app.preedit.is_empty());
            });
            cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse("n").unwrap(),
                is_held: false,
                prefer_character_input: false,
            });
            remote.read_with(cx, |app, _| assert!(app.keys.contains(&0x31)));
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_stops_repeating_delete_after_switching_windows(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            let sender = remote.read_with(cx, |app, _| app.sender.clone());
            cx.simulate_keystrokes("delete");
            let typing = sender.watch_paste_input();
            crate::app::repeat_key(cx, "delete");
            assert!(typing.is_cancelled(), "ordinary Delete repeat was lost");

            crate::app::switch_windows(cx);
            let pending = sender.watch_paste_input();
            crate::app::repeat_key(cx, "delete");
            assert!(
                !pending.is_cancelled(),
                "held Delete resumed in the remote app"
            );
            cx.simulate_event(KeyUpEvent {
                keystroke: gpui::Keystroke::parse("delete").unwrap(),
            });
            cx.simulate_keystrokes("delete");
            assert!(pending.is_cancelled(), "fresh Delete was lost");
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_paste_survives_releasing_modifiers_first(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            let watch = |cx: &gpui::VisualTestContext| {
                remote.read_with(cx, |app, _| app.sender.watch_paste_input())
            };
            for (shortcut, key) in [
                ("ctrl-v", "v"),
                ("ctrl-shift-v", "v"),
                ("shift-insert", "insert"),
            ] {
                let up = KeyUpEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                };
                let repeat = KeyDownEvent {
                    keystroke: up.keystroke.clone(),
                    is_held: true,
                    prefer_character_input: false,
                };
                cx.simulate_modifiers_change(gpui::Keystroke::parse(shortcut).unwrap().modifiers);
                cx.simulate_keystrokes(shortcut);
                let pending = watch(cx);
                cx.simulate_modifiers_change(Modifiers::none());
                cx.simulate_event(repeat.clone());
                assert!(!pending.is_cancelled(), "{shortcut} repeated as {key}");
                cx.simulate_event(up.clone());

                cx.simulate_keystrokes(key);
                assert!(pending.is_cancelled(), "lost fresh {key}");
                let typing = watch(cx);
                cx.simulate_event(repeat);
                assert!(typing.is_cancelled(), "lost ordinary {key} repeat");
                cx.simulate_event(up);
            }
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_caps_lock_keeps_physical_press_and_release(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            cx.simulate_capslock_change(true);
            let keystroke = gpui::Keystroke {
                key: "a".into(),
                key_char: Some("A".into()),
                modifiers: Modifiers::default(),
            };
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            remote.read_with(cx, |app, _| assert!(app.keys.contains(&0x1e)));
            cx.simulate_capslock_change(false);
            cx.simulate_event(KeyUpEvent { keystroke });
            remote.read_with(cx, |app, _| assert!(app.keys.is_empty()));
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_ignores_alt_tab_modifiers_before_activation(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            remote.update_in(cx, |app, _, _| {
                #[cfg(target_os = "linux")]
                assert!(app.keyboard.observer.is_some());
                app.keyboard.local = Some(rustrdp::KeyboardLocks {
                    caps_lock: true,
                    ..Default::default()
                });
            });
            cx.deactivate_window();
            cx.run_until_parked();
            cx.simulate_modifiers_change(Modifiers::alt());
            remote.read_with(cx, |app, _| {
                assert!(app.keys.is_empty());
                assert!(app.keyboard.local.is_none());
                #[cfg(target_os = "linux")]
                assert!(app.keyboard.observer.is_none());
            });
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            #[cfg(target_os = "linux")]
            remote.read_with(cx, |app, _| assert!(app.keyboard.observer.is_some()));
            cx.simulate_modifiers_change(Modifiers::control());
            remote.read_with(cx, |app, _| assert!(app.keys.contains(&0x1d)));
        });
    }

    #[cfg(windows)]
    #[gpui::test]
    fn remote_app_ime_accepts_the_next_preedit_during_commit(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            remote.update_in(cx, |app, window, cx| {
                let status = rustrdp::KeyboardIme {
                    open: true,
                    conversion_mode: 9,
                };
                app.keyboard
                    .host_ime
                    .prepare(Some(status), window, cx, |app| &mut app.keyboard.host_ime);
                app.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert_eq!(app.preedit, "ni");
                app.replace_text_in_range(None, "你", window, cx);
                app.replace_and_mark_text_in_range(None, "hao", None, window, cx);
                assert_eq!(app.preedit, "hao");
            });
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_altgr_leaves_dead_keys_to_the_platform(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            super::super::super::test_support::check_altgr_dispatch(cx);
            remote.read_with(cx, |app, _| assert!(app.keys.is_empty()));
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn remote_app_altgr_text_does_not_repress_modifiers_on_key_up(app: &mut gpui::TestAppContext) {
        with_remote_app(app, |remote, cx| {
            let modifiers = Modifiers::control() | Modifiers::alt();
            cx.simulate_modifiers_change(modifiers);
            let keystroke = gpui::Keystroke {
                key: "q".into(),
                key_char: Some("@".into()),
                modifiers,
            };
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: true,
            });
            remote.read_with(cx, |app, _| assert!(app.keys.is_empty()));
            cx.simulate_event(KeyUpEvent { keystroke });
            remote.read_with(cx, |app, _| assert!(app.keys.is_empty()));
            cx.simulate_modifiers_change(Modifiers::none());
            cx.simulate_modifiers_change(Modifiers::control());
            remote.read_with(cx, |app, _| assert!(app.keys.contains(&0x1d)));
        });
    }

    #[test]
    fn remote_app_mouse_hits_the_displayed_content_pixel() {
        let rect = Rect {
            left: 120,
            top: 80,
            right: 124,
            bottom: 83,
        };
        for scale in [0.5, 1., 1.5] {
            let bounds = Bounds::new(
                point(px(10.), px(20.)),
                size(px(4. * scale), px(3. * scale)),
            );
            for y in 0..3 {
                for x in 0..4 {
                    let position =
                        bounds.origin + point(px(f32::from(x) * scale), px(f32::from(y) * scale));
                    assert_eq!(
                        application_position(bounds, rect, position),
                        Some((120 + x, 80 + y))
                    );
                }
            }
        }
    }
}
