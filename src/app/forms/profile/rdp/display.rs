use super::*;
use rustterm::i18n::messages as i18n_key;

pub(super) const RESOLUTIONS: [(u16, u16); 3] = [(1280, 720), (1920, 1080), (2560, 1440)];
const COMMON_SCALES: [u32; 4] = [100, 125, 150, 200];

// Kept in the editor only, outside validation, connection tests and dirty checks.
#[derive(Default)]
pub(super) struct InactiveDisplay {
    resolution: Option<[String; 2]>,
    quality: Option<CustomQuality>,
    virtual_count: u8,
    local_monitors: Option<Vec<String>>,
}

struct CustomQuality {
    color_depth: u16,
    max_fps: Option<u16>,
    allow_lossy_bitmaps: bool,
    compression: bool,
}

impl ProfileForm {
    fn select_display_mode(
        &mut self,
        mode: DisplayMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(mode, DisplayMode::FollowWindow | DisplayMode::LocalMonitors)
            && self
                .fields
                .selected_inputs(DIMENSIONS)
                .iter()
                .any(|input| input.read(cx).focus_handle().is_focused(window))
        {
            self.rdp_view.tab_focus[navigation::RdpPage::Display as usize].focus(window, cx);
        }
        let saved = &mut self.rdp_view.inactive_display;
        let settings = &mut self.rdp.settings;
        if settings.local_monitors.is_some() {
            saved.local_monitors = settings.local_monitors.take();
        }
        if settings.monitor_count > 1 {
            saved.virtual_count = settings.monitor_count;
        }
        settings.local_monitors = (mode == DisplayMode::LocalMonitors)
            .then(|| saved.local_monitors.take().unwrap_or_default());
        settings.dynamic_resolution = mode == DisplayMode::FollowWindow;
        settings.monitor_count = if mode == DisplayMode::VirtualMonitors {
            saved.virtual_count.max(2)
        } else {
            1
        };
    }

    fn select_resolution(
        &mut self,
        preset: Option<(u16, u16)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = &mut self.rdp_view.inactive_display.resolution;
        let values = if let Some((width, height)) = preset {
            if self.rdp_view.custom_dimensions {
                *saved = Some([
                    self.fields.get(DIMENSIONS[0], cx),
                    self.fields.get(DIMENSIONS[1], cx),
                ]);
            }
            self.rdp_view.tab_focus[navigation::RdpPage::Display as usize].focus(window, cx);
            Some([width.to_string(), height.to_string()])
        } else {
            self.fields
                .field(DIMENSIONS[0])
                .read(cx)
                .focus_handle()
                .focus(window, cx);
            // Validation may already have opened Custom to correct an invalid preset.
            saved.take().filter(|_| !self.rdp_view.custom_dimensions)
        };
        self.rdp_view.custom_dimensions = preset.is_none();
        if let Some(values) = values {
            for (field, value) in DIMENSIONS.iter().zip(values) {
                self.fields
                    .field(field)
                    .update(cx, |input, cx| input.set_value(value, cx));
            }
        }
    }

    fn select_quality(&mut self, quality: RdpQuality, _: &mut Window, _: &mut Context<Self>) {
        let saved = &mut self.rdp_view.inactive_display.quality;
        let settings = &mut self.rdp.settings;
        if quality == RdpQuality::Custom {
            if let Some(custom) = saved.take() {
                settings.color_depth = custom.color_depth;
                settings.max_fps = custom.max_fps;
                settings.allow_lossy_bitmaps = custom.allow_lossy_bitmaps;
                settings.compression = custom.compression;
            }
        } else {
            if self.rdp_view.custom_quality {
                *saved = Some(CustomQuality {
                    color_depth: settings.color_depth,
                    max_fps: settings.max_fps,
                    allow_lossy_bitmaps: settings.allow_lossy_bitmaps,
                    compression: settings.compression,
                });
            }
            settings.apply_quality(quality);
        }
        self.rdp_view.custom_quality = quality == RdpQuality::Custom;
    }

    pub(super) fn rdp_display(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.rdp.display_mode();
        let show_local_monitors = !self.rdp_view.displays.is_empty()
            || mode == DisplayMode::LocalMonitors
            || self.rdp_view.inactive_display.local_monitors.is_some();
        let dimensions = self
            .fields
            .get(i18n_key::RDP_DESKTOP_WIDTH_PIXELS, cx)
            .trim()
            .parse::<u16>()
            .ok()
            .zip(
                self.fields
                    .get(i18n_key::RDP_DESKTOP_HEIGHT_PIXELS, cx)
                    .trim()
                    .parse::<u16>()
                    .ok(),
            );
        let preset = dimensions
            .filter(|size| !self.rdp_view.custom_dimensions && RESOLUTIONS.contains(size));
        let saved_scale = self
            .rdp
            .settings
            .desktop_scale
            .filter(|scale| !COMMON_SCALES.contains(scale));
        column().gap(px(12.))
            .when(self.rdp.settings.remote_app.is_none(), |body| body.child(self.rdp_choices(
                "rdp-display-mode", i18n_key::RDP_DESKTOP_SIZE, mode,
                [
                    (DisplayMode::FollowWindow, i18n_key::RDP_FOLLOW_WINDOW),
                    (DisplayMode::Fixed, i18n_key::RDP_FIXED_RESOLUTION),
                    (DisplayMode::VirtualMonitors, i18n_key::RDP_VIRTUAL_MONITORS),
                ].into_iter().chain(show_local_monitors.then_some((DisplayMode::LocalMonitors, i18n_key::RDP_LOCAL_MONITORS))),
                Self::select_display_mode, cx,
            )))
            .when(mode == DisplayMode::VirtualMonitors, |body| {
                body.child(self.virtual_monitor_count(dimensions, cx))
                .child(hint(i18n_key::RDP_EQUAL_SIZED_VIRTUAL_MONITORS_ARRANGED_HORIZONTALLY_COMBINED_WIDTH_CANNOT))
            })
            .when(mode == DisplayMode::LocalMonitors, |body| body.child(self.local_monitor_choices(cx)))
            .when(matches!(mode, DisplayMode::VirtualMonitors | DisplayMode::Fixed), |body| {
                body.child(self.rdp_choices(
                    "rdp-resolution", if mode == DisplayMode::VirtualMonitors { i18n_key::RDP_RESOLUTION_PER_MONITOR } else { i18n_key::RDP_RESOLUTION }, preset,
                    [(Some(RESOLUTIONS[0]), "1280 × 720"), (Some(RESOLUTIONS[1]), "1920 × 1080"), (Some(RESOLUTIONS[2]), "2560 × 1440"), (None, i18n_key::RDP_CUSTOM)],
                    Self::select_resolution, cx,
                )).when(self.rdp_view.custom_dimensions, |body| body.child(self.fields.selected_rows(DIMENSIONS)))
            })
            .when(mode != DisplayMode::LocalMonitors, |body| body.child(self.rdp_choices(
                "rdp-desktop-scale", i18n_key::RDP_REMOTE_DESKTOP_SCALING, self.rdp.settings.desktop_scale,
                [(None, i18n_key::RDP_AUTOMATIC), (Some(100), i18n_key::RDP_SCALE_100_PERCENT), (Some(125), "125%"), (Some(150), "150%"), (Some(200), "200%")],
                |this, scale, _, _| this.rdp.settings.desktop_scale = scale, cx,
            ))
            .when(self.rdp.settings.desktop_scale.is_none(), |body| body.child(hint(i18n_key::RDP_MATCHES_LOCAL_DISPLAY_SCALING_WHEN_CONNECTING)))
            .when_some(saved_scale, |body, scale| body.child(row(
                i18n_key::RDP_SAVED_SCALING,
                div().text_color(rgb(ui::colors().accent)).child(format!("{scale}%")),
            ))))
            .child(self.rdp_choices(
                "rdp-quality", i18n_key::RDP_DISPLAY_QUALITY, if self.rdp_view.custom_quality { RdpQuality::Custom } else { self.rdp.settings.quality() },
                [(RdpQuality::Clear, i18n_key::RDP_CLARITY), (RdpQuality::Smooth, i18n_key::RDP_SMOOTHNESS), (RdpQuality::Bandwidth, i18n_key::RDP_LOWER_BANDWIDTH), (RdpQuality::Custom, i18n_key::RDP_CUSTOM)],
                Self::select_quality, cx,
            ))
            .when(self.rdp_view.custom_quality, |body| body.child(self.rdp_performance(cx)))
            .when(!self.rdp_view.custom_quality && self.rdp.settings.quality() == RdpQuality::Smooth, |body| body.child(hint(i18n_key::RDP_SMOOTHNESS_DESCRIPTION)))
            .child(self.desktop_effects(cx))
            .into_any_element()
    }

    fn virtual_monitor_count(
        &self,
        dimensions: Option<(u16, u16)>,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let count = self.rdp.settings.monitor_count;
        let step = |id: &'static str, glyph, label: &'static str, next: u8| {
            let enabled = (2..=rustrdp::monitor::MAX_MONITORS).contains(&next)
                && !self.native_pending
                && !self.prompts.is_blocked();
            ui::icon_button_enabled(id, glyph, label, enabled)
                .debug_selector(move || id.to_owned())
                .when(enabled, |button| {
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        this.rdp.settings.monitor_count = next;
                        cx.notify();
                    }))
                })
        };
        let controls = div()
            .flex()
            .items_center()
            .gap_1()
            .child(step(
                "rdp-fewer-displays",
                Icon::ChevronLeft,
                i18n_key::RDP_FEWER_DISPLAYS,
                count.saturating_sub(1),
            ))
            .child(div().w(px(28.)).text_center().child(count.to_string()))
            .child(step(
                "rdp-more-displays",
                Icon::ChevronRight,
                i18n_key::RDP_MORE_DISPLAYS,
                count.saturating_add(1),
            ))
            .when_some(dimensions, |row, (width, height)| {
                let valid = RdpConfig::virtual_size(width, height, count).is_some();
                let color = if valid {
                    ui::colors().muted
                } else {
                    ui::colors().danger
                };
                row.child(div().ml_2().text_color(rgb(color)).child(format!(
                    "{} × {height}",
                    u32::from(width) * u32::from(count)
                )))
            });
        row(i18n_key::RDP_VIRTUAL_MONITOR_COUNT, controls)
    }

    fn local_monitor_choices(&self, cx: &Context<Self>) -> AnyElement {
        let selected = self
            .rdp
            .settings
            .local_monitors
            .as_deref()
            .unwrap_or_default();
        let mut options = div().flex().flex_wrap().gap_1().child(
            ui::choice_button(
                "rdp-all-displays",
                i18n_key::RDP_ALL_DISPLAYS,
                selected.is_empty(),
                true,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.native_pending && !this.prompts.is_blocked() {
                    this.rdp.settings.local_monitors = Some(Vec::new());
                    cx.notify();
                }
            })),
        );
        for (i, display) in self.rdp_view.displays.iter().enumerate() {
            let id = display.id.clone();
            let [l, t, r, b] = display.bounds;
            let active = selected.contains(&id);
            let mut name = format!(
                "{} · {} × {} · {}%",
                display.name,
                r - l,
                b - t,
                display.scale
            );
            if selected.first() == Some(&id) || (selected.is_empty() && display.primary) {
                name.push_str(" · ");
                name.push_str(tr(i18n_key::RDP_PRIMARY_DISPLAY));
            }
            options = options.child(
                ui::text_button_control(("rdp-local-display", i), name, ButtonStyle::Neutral, true)
                    .when(active, |button| {
                        button
                            .border_color(rgb(ui::colors().accent))
                            .text_color(rgb(ui::colors().accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.native_pending || this.prompts.is_blocked() {
                            return;
                        }
                        let ids = this
                            .rdp
                            .settings
                            .local_monitors
                            .get_or_insert_with(Vec::new);
                        if ids.contains(&id) {
                            ids.retain(|item| item != &id);
                        } else {
                            ids.push(id.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        column()
            .child(row(i18n_key::RDP_LOCAL_MONITORS, options))
            .child(hint(i18n_key::RDP_LOCAL_MONITORS_HELP))
            .when(
                cfg!(target_os = "linux") && cx.compositor_name() == "Wayland",
                |body| body.child(hint(i18n_key::RDP_LOCAL_MONITORS_WAYLAND_HELP)),
            )
            .when(
                rustterm::rdp::monitors::PhysicalLayout::resolve(&self.rdp_view.displays, selected)
                    .is_err(),
                |body| body.child(hint(i18n_key::RDP_LOCAL_MONITORS_INVALID)),
            )
            .into_any_element()
    }

    #[cfg(feature = "rdp-enterprise")]
    fn rdp_gateway_options(&self, saved: bool, cx: &mut Context<Self>) -> AnyElement {
        let security = &self.rdp.settings.security;
        column()
            .child(self.rdp_choices(
                "rdp-gateway-mode",
                i18n_key::RDP_GATEWAY_MODE,
                security.gateway_mode,
                [
                    (RdpGatewayMode::Auto, i18n_key::RDP_AUTOMATIC),
                    (RdpGatewayMode::Kerberos, i18n_key::RDP_AUTH_KERBEROS),
                ],
                |this, mode, _, cx| {
                    if this.rdp.settings.security.gateway_mode != mode {
                        this.rdp.settings.security.gateway_mode = mode;
                        this.clear_gateway_password(cx);
                    }
                },
                cx,
            ))
            .when(security.gateway_only_kdc(), |body| {
                body.child(self.fields.selected_rows(&[i18n_key::RDP_KDC]))
                    .child(hint(i18n_key::RDP_KDC_HELP))
            })
            .child(self.fields.selected_rows(&[i18n_key::RDP_GATEWAY_USER]))
            .when(self.rdg_password_enabled(cx), |body| {
                let placeholder = if saved {
                    i18n_key::RDP_GATEWAY_PASSWORD_SAVED
                } else {
                    i18n_key::RDP_GATEWAY_PASSWORD
                };
                self.rdp_view
                    .gateway_password
                    .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
                body.child(row(
                    i18n_key::RDP_GATEWAY_PASSWORD,
                    self.rdp_view.gateway_password.clone(),
                ))
            })
            .child(hint(i18n_key::RDP_GATEWAY_CREDENTIALS_HELP))
            .into_any_element()
    }

    pub(super) fn rdp_advanced(&self, cx: &mut Context<Self>) -> AnyElement {
        let saved = self.saved_rdp_draft(cx);
        #[cfg(feature = "rdp-enterprise")]
        let gateway_password = saved
            .as_ref()
            .and_then(|s| s.gateway_account.as_ref()?.credential)
            .is_some();
        let certificate = saved.and_then(|s| s.certificate_sha256);
        let settings = &self.rdp.settings;
        let body = column()
            .child(self.tunnel_picker(cx))
            .child(self.fields.selected_rows(NETWORK))
            .child(hint(i18n_key::RDP_NETWORK_KEEPALIVE_HELP));
        #[cfg(feature = "rdp-enterprise")]
        let body = body
            .child(self.rdp_toggle(
                "rdp-multiparty",
                i18n_key::RDP_SHARING,
                settings.session.multiparty,
                |s| s.session.multiparty = !s.session.multiparty,
                cx,
            ))
            .child(self.fields.selected_rows(&[i18n_key::RDP_GATEWAY]))
            .when(self.rdg_enabled(cx), |body| {
                body.child(self.rdp_gateway_options(gateway_password, cx))
            })
            .child(self.rdp_disclosure(&navigation::ROUTING, cx));
        body
            .child(self.rdp_toggle(
                "rdp-graphics-qoe",
                i18n_key::RDP_GRAPHICS_QOE,
                settings.session.graphics_qoe,
                |s| s.session.graphics_qoe = !s.session.graphics_qoe,
                cx,
            ))
            .when(!self.rdp.public_mode(), |body| {
                body.child(self.rdp_toggle(
                    "rdp-persistent-bitmap-cache",
                    i18n_key::RDP_PERSISTENT_BITMAP_CACHE,
                    settings.persistent_bitmap_cache,
                    |s| s.persistent_bitmap_cache = !s.persistent_bitmap_cache,
                    cx,
                ))
            })
            .child(self.rdp_toggle(
                "rdp-prevent-idle",
                i18n_key::RDP_PREVENT_IDLE,
                settings.prevent_idle,
                |s| s.prevent_idle = !s.prevent_idle,
                cx,
            ))
            .child(hint(i18n_key::RDP_PREVENT_IDLE_HELP))
            .child(self.rdp_disclosure(&navigation::LICENSING, cx))
            .child(hint(i18n_key::RDP_SERVER_CERTIFICATES_ARE_VERIFIED_AN_UNTRUSTED_CERTIFICATE_REQUIRES_YOUR))
            .when_some(certificate, |body, certificate| {
                let (label, clear) = (i18n_key::RDP_TRUSTED_CERTIFICATE_SHA_256, i18n_key::RDP_CLEAR_CERTIFICATE_TRUST);
                body.child(row(label, div().text_size(px(10.)).child(certificate)))
                    .child(
                        ui::text_button("rdp-clear-certificate", clear, ButtonStyle::Neutral)
                            .tab_index(0)
                            .border_1().border_color(rgb(ui::colors().border))
                            .focus(|style| style.border_color(rgb(ui::colors().accent)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.native_pending || this.prompts.is_blocked() {
                                    return;
                                }
                                this.rdp.clear_certificate = true;
                                cx.notify();
                            })),
                    )
            })
            .when(self.rdp.clear_certificate, |body| {
                body.child(hint(i18n_key::RDP_SAVING_REMOVES_THE_TRUSTED_CERTIFICATE_THE_NEXT_CONNECTION_WILL_VERIFY))
            })
            .into_any_element()
    }

    fn desktop_effects(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = &self.rdp.settings.session;
        let defaults = rustterm::config::RdpSession::default();
        // Each switch and its contribution to the summary share the same field.
        struct Effect {
            id: &'static str,
            label: &'static str,
            enabled: bool,
            changed: bool,
            toggle: fn(&mut RdpConfig),
        }
        macro_rules! effect {
            ($id:literal, $label:ident, $field:ident) => {
                Effect {
                    id: $id,
                    label: i18n_key::$label,
                    enabled: current.$field,
                    changed: current.$field != defaults.$field,
                    toggle: |config| config.session.$field = !config.session.$field,
                }
            };
        }
        let effects = [
            effect!("rdp-wallpaper", RDP_WALLPAPER, wallpaper),
            effect!(
                "rdp-full-window-drag",
                RDP_FULL_WINDOW_DRAG,
                show_window_contents
            ),
            effect!("rdp-menu-animations", RDP_MENU_ANIMATIONS, menu_animations),
            effect!("rdp-window-themes", RDP_WINDOW_THEMES, themes),
            effect!("rdp-font-smoothing", RDP_FONT_SMOOTHING, font_smoothing),
            effect!("rdp-cursor-shadow", RDP_CURSOR_SHADOW, cursor_shadow),
            effect!("rdp-cursor-blink", RDP_CURSOR_BLINK, cursor_settings),
        ];
        let count = effects.iter().filter(|effect| effect.changed).count();
        self.rdp_section(
            "rdp-desktop-effects",
            i18n_key::RDP_DESKTOP_EFFECTS,
            (count > 0)
                .then(|| rustterm::trf!(i18n_key::RDP_EFFECTS_CHANGED, count = count).into()),
            |cx| {
                column().children(effects.into_iter().map(|effect| {
                    self.rdp_toggle(effect.id, effect.label, effect.enabled, effect.toggle, cx)
                }))
            },
            cx,
        )
    }

    fn rdp_performance(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .child(self.rdp_choices(
                "rdp-color-depth",
                i18n_key::RDP_COLOR_DEPTH,
                self.rdp.settings.color_depth,
                [
                    (32, i18n_key::RDP_32_BIT),
                    (24, i18n_key::RDP_24_BIT),
                    (16, i18n_key::RDP_16_BIT),
                    (15, i18n_key::RDP_15_BIT),
                    (8, i18n_key::RDP_8_BIT),
                ],
                |this, depth, _, _| this.rdp.settings.color_depth = depth,
                cx,
            ))
            .child(self.rdp_choices(
                "rdp-local-refresh",
                i18n_key::RDP_LOCAL_REFRESH_LIMIT,
                self.rdp.settings.max_fps,
                [
                    (None, i18n_key::RDP_AUTOMATIC),
                    (Some(60), "60 FPS"),
                    (Some(30), "30 FPS"),
                ],
                |this, fps, _, _| this.rdp.settings.max_fps = fps,
                cx,
            ))
            .child(hint(
                i18n_key::RDP_LIMITS_LOCAL_PRESENTATION_THE_REMOTE_SERVER_CONTROLS_ITS_OWN_UPDATE,
            ))
            .child(self.rdp_toggle(
                "rdp-lossy-bitmaps",
                i18n_key::RDP_ALLOW_LOSSY_BITMAP_COMPRESSION,
                self.rdp.settings.allow_lossy_bitmaps,
                |settings| settings.allow_lossy_bitmaps = !settings.allow_lossy_bitmaps,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-compression",
                i18n_key::RDP_COMPRESS_RDP_TRAFFIC,
                self.rdp.settings.compression,
                |settings| settings.compression = !settings.compression,
                cx,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};

    fn open_display(
        app: &mut TestAppContext,
        settings: RdpConfig,
    ) -> (Entity<ProfileForm>, &mut VisualTestContext) {
        let (form, cx) = app.add_window_view(|window, cx| {
            window.activate_window();
            let mut form = ProfileForm::new(
                Some(Profile::rdp("Desktop", settings)),
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            );
            form.rdp_view.page = navigation::RdpPage::Display;
            form
        });
        cx.simulate_resize(gpui::size(px(940.), px(1200.)));
        cx.run_until_parked();
        (form, cx)
    }

    fn click(cx: &mut VisualTestContext, id: &'static str) {
        let control = cx.debug_bounds(id).expect(id);
        cx.simulate_click(control.center(), Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn identical_custom_and_preset_values_leave_the_original_profile_clean(
        app: &mut TestAppContext,
    ) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                dynamic_resolution: false,
                ..Default::default()
            },
        );
        for id in [
            "rdp-resolution-3",
            "rdp-resolution-0",
            "rdp-resolution-3",
            "rdp-quality-3",
            "rdp-quality-0",
            "rdp-quality-3",
        ] {
            click(cx, id);
            form.read_with(cx, |form, cx| {
                assert!(!form.is_dirty(cx), "{id}");
                assert!(!form.has_desktop_edits(cx), "{id}");
            });
        }
    }

    #[gpui::test]
    fn changing_remote_scaling_keeps_the_custom_width_ready_to_replace(app: &mut TestAppContext) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                dynamic_resolution: false,
                ..Default::default()
            },
        );
        click(cx, "rdp-resolution-3");
        cx.simulate_keystrokes("ctrl-a");
        click(cx, "rdp-desktop-scale-2");
        click(cx, "rdp-quality-1");
        cx.simulate_input("1600");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!(active.desktop_scale, Some(125));
            assert_eq!(active.quality(), RdpQuality::Smooth);
            assert_eq!(active.width, 1600);
        });
    }

    #[gpui::test]
    fn resolution_presets_keep_unfinished_custom_dimensions_out_of_the_active_profile(
        app: &mut TestAppContext,
    ) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                dynamic_resolution: false,
                ..Default::default()
            },
        );
        click(cx, "rdp-resolution-3");
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input("12x");
        form.read_with(cx, |form, cx| assert!(form.rdp_config(&[], cx).is_err()));
        click(cx, "rdp-resolution-1");
        click(cx, "rdp-resolution-0");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!((active.width, active.height), (1280, 720));
            assert!(!form.is_dirty(cx));
        });
        click(cx, "rdp-resolution-3");
        form.read_with(cx, |form, cx| {
            assert_eq!(form.fields.get(DIMENSIONS[0], cx), "12x");
            assert!(form.rdp_config(&[], cx).is_err());
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("1600");
        click(cx, "rdp-resolution-2");
        click(cx, "rdp-resolution-3");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!((active.width, active.height), (1600, 720));
        });
    }

    #[gpui::test]
    fn correcting_a_preset_after_validation_keeps_the_latest_width(app: &mut TestAppContext) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                dynamic_resolution: false,
                monitor_count: 12,
                ..Default::default()
            },
        );
        click(cx, "rdp-resolution-3");
        click(cx, "rdp-resolution-2");
        form.update_in(cx, |form, window, cx| {
            let error = form.rdp_config(&[], cx).unwrap_err();
            assert!(form.reveal_validation_error(&error, window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("1600");
        click(cx, "rdp-resolution-3");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!((active.width, active.height), (1600, 1440));
        });
    }

    #[gpui::test]
    fn monitor_layouts_keep_saved_displays_even_when_disconnected(app: &mut TestAppContext) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                local_monitors: Some(vec!["secondary".into()]),
                dynamic_resolution: false,
                ..Default::default()
            },
        );
        form.read_with(cx, |form, _| assert!(form.rdp_view.displays.is_empty()));
        click(cx, "rdp-display-mode-2");
        click(cx, "rdp-more-displays");
        click(cx, "rdp-display-mode-0");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert!(active.dynamic_resolution);
            assert_eq!(active.monitor_count, 1);
            assert!(active.local_monitors.is_none());
        });
        click(cx, "rdp-display-mode-2");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!(active.monitor_count, 3);
            assert!(active.local_monitors.is_none());
        });
        click(cx, "rdp-display-mode-3");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_draft(&[], cx).unwrap();
            assert_eq!(active.monitor_count, 1);
            assert_eq!(active.local_monitors.unwrap(), ["secondary"]);
            assert!(!form.is_dirty(cx));
        });
    }

    #[gpui::test]
    fn quality_presets_restore_custom_controls_without_reverting_other_edits(
        app: &mut TestAppContext,
    ) {
        let (form, cx) = open_display(
            app,
            RdpConfig {
                username: "user".into(),
                color_depth: 24,
                max_fps: Some(60),
                compression: false,
                ..Default::default()
            },
        );
        click(cx, "rdp-quality-2");
        click(cx, "rdp-quality-1");
        form.read_with(cx, |form, cx| {
            assert_eq!(
                form.rdp_config(&[], cx).unwrap().quality(),
                RdpQuality::Smooth
            );
        });
        click(cx, "rdp-quality-3");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!((active.color_depth, active.max_fps), (24, Some(60)));
            assert!(!active.compression && !active.allow_lossy_bitmaps);
            assert!(!form.is_dirty(cx));
        });
        click(cx, "rdp-color-depth-2");
        click(cx, "rdp-quality-0");
        click(cx, "rdp-desktop-scale-2");
        click(cx, "rdp-quality-3");
        form.read_with(cx, |form, cx| {
            let active = form.rdp_config(&[], cx).unwrap();
            assert_eq!((active.color_depth, active.desktop_scale), (16, Some(125)));
        });
    }
}

#[cfg(test)]
#[gpui::test]
fn desktop_effects_can_be_edited_under_a_preset_and_survive_reopening(
    app: &mut gpui::TestAppContext,
) {
    let mut config = RdpConfig {
        username: "user".into(),
        ..Default::default()
    };
    config.apply_quality(RdpQuality::Clear);
    let original = config.session.clone();
    let open = |config| {
        let profile = Profile::rdp("Desktop", config);
        move |_: &mut Window, cx: &mut Context<ProfileForm>| {
            let mut form = ProfileForm::new(
                Some(profile.clone()),
                crate::app::forms::ProfileKind::Rdp,
                vec![],
                vec![],
                None,
                Default::default(),
                cx,
            );
            form.rdp_view.page = navigation::RdpPage::Display;
            form
        }
    };
    let (form, cx) = app.add_window_view(open(config));
    cx.simulate_resize(gpui::size(px(940.), px(1200.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-font-smoothing").is_none());
    assert!(cx.debug_bounds("rdp-desktop-effects-summary").is_none());
    for id in [
        "rdp-desktop-effects",
        "rdp-full-window-drag",
        "rdp-font-smoothing",
        "rdp-quality-3",
        "rdp-quality-1",
    ] {
        let target = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
    }
    let config = form.read_with(cx, |form, cx| form.rdp_config(&[], cx).unwrap());
    assert_eq!(config.quality(), RdpQuality::Smooth);
    assert_ne!(config.session.font_smoothing, original.font_smoothing);
    assert_ne!(
        config.session.show_window_contents,
        original.show_window_contents
    );
    let (restored, cx) = app.add_window_view(open(config.clone()));
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-desktop-effects-summary").is_some());
    assert!(cx.debug_bounds("rdp-compression").is_none());
    let toggle = cx.debug_bounds("rdp-desktop-effects").unwrap();
    cx.simulate_click(toggle.center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-font-smoothing").is_some());
    let saved = restored.read_with(cx, |form, cx| form.rdp_config(&[], cx).unwrap());
    assert_eq!(saved.session, config.session);
}

#[cfg(test)]
#[gpui::test]
fn virtual_monitor_controls_reach_the_protocol_limit_and_keep_the_layout_valid(
    app: &mut gpui::TestAppContext,
) {
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            username: "user".into(),
            monitor_count: 15,
            width: 1920,
            height: 1080,
            dynamic_resolution: false,
            ..Default::default()
        },
    );
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(profile.clone()),
            crate::app::forms::ProfileKind::Rdp,
            vec![],
            vec![],
            None,
            Default::default(),
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        form.update(cx, |form, cx| {
            form.rdp_view.page = navigation::RdpPage::Display;
            cx.notify();
        });
    });
    for (id, expected) in [
        ("rdp-more-displays", 16),
        ("rdp-more-displays", 16),
        ("rdp-fewer-displays", 15),
    ] {
        cx.run_until_parked();
        let point = cx.debug_bounds(id).expect("monitor count control").center();
        cx.simulate_click(point, Default::default());
        cx.update(|_, cx| {
            let config = form
                .read(cx)
                .rdp_config(std::slice::from_ref(&profile), cx)
                .unwrap();
            assert_eq!(config.monitor_count, expected);
            assert_eq!(config.width, 1920);
        });
    }
}
