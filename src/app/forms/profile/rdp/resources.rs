use super::*;
use rustterm::i18n::messages as i18n_key;

impl ProfileForm {
    pub(super) fn rdp_resources(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(12.))
            .child(self.rdp_choices(
                "rdp-clipboard",
                i18n_key::CONNECTIONS_CLIPBOARD,
                self.rdp.clipboard_mode(),
                [
                    (ClipboardMode::Off, i18n_key::COMMON_OFF),
                    (ClipboardMode::Text, i18n_key::RDP_TEXT_ONLY),
                    (ClipboardMode::Files, i18n_key::RDP_TEXT_AND_FILES),
                ],
                |this, mode, _, _| {
                    this.rdp.settings.clipboard = mode != ClipboardMode::Off;
                    this.rdp.settings.clipboard_files = mode == ClipboardMode::Files;
                },
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-audio-output",
                i18n_key::RDP_PLAY_REMOTE_AUDIO_ON_THIS_COMPUTER,
                self.rdp.settings.audio_output,
                |settings| settings.audio_output = !settings.audio_output,
                cx,
            ))
            .when(self.rdp.settings.audio_output, |body| {
                body.child(self.rdp_toggle(
                    "rdp-background-audio",
                    i18n_key::RDP_MUTE_BACKGROUND_AUDIO,
                    self.rdp.settings.mute_audio_in_background,
                    |settings| {
                        settings.mute_audio_in_background = !settings.mute_audio_in_background
                    },
                    cx,
                ))
            })
            .child(self.rdp_toggle(
                "rdp-audio-input",
                i18n_key::RDP_ALLOW_REMOTE_APPLICATIONS_TO_USE_THE_LOCAL_MICROPHONE,
                self.rdp.settings.audio_input,
                |settings| settings.audio_input = !settings.audio_input,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-time-zone",
                i18n_key::RDP_REDIRECT_TIME_ZONE,
                self.rdp.settings.redirect_time_zone,
                |settings| settings.redirect_time_zone = !settings.redirect_time_zone,
                cx,
            ))
            .child(
                ui::toggle_row(
                    "rdp-camera",
                    tr(i18n_key::RDP_CAMERA),
                    Option::<&str>::None,
                    self.rdp.settings.camera,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.native_pending || this.prompts.is_blocked() {
                        return;
                    }
                    this.rdp.settings.camera = !this.rdp.settings.camera;
                    if this.rdp.settings.camera {
                        this.refresh_cameras(cx);
                    } else {
                        this.rdp_view.camera_scan = None;
                        this.rdp_view.cameras.clear();
                    }
                    cx.notify();
                })),
            )
            .when(self.rdp.settings.camera, |body| {
                body.child(self.camera_picker(cx))
            })
            .child(self.rdp_toggle(
                "rdp-printer",
                i18n_key::RDP_PRINTER,
                self.rdp.settings.printer,
                |s| s.printer = !s.printer,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-smart-card",
                i18n_key::RDP_SMART_CARD,
                self.rdp.settings.smart_card,
                |s| s.smart_card = !s.smart_card,
                cx,
            ))
            .when(cfg!(windows), |body| {
                body.child(self.rdp_toggle(
                    "rdp-webauthn",
                    i18n_key::RDP_WEBAUTHN,
                    self.rdp.settings.webauthn,
                    |s| s.webauthn = !s.webauthn,
                    cx,
                ))
            })
            .child(self.fields.selected_rows(DEVICE_FIELDS))
            .child(hint(i18n_key::RDP_DEVICES_HELP))
            .child(self.shared_folders_body(cx))
            .into_any_element()
    }

    pub(super) fn refresh_cameras(&mut self, cx: &mut Context<Self>) {
        if self.rdp_view.camera_scan.is_some() || self.native_pending || self.prompts.is_blocked() {
            return;
        }
        let worker = cx
            .background_executor()
            .spawn(async { rustterm::rdp::cameras() });
        self.rdp_view.camera_scan = Some(cx.spawn(async move |this, cx| {
            let devices = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.rdp_view.cameras = devices;
                this.rdp_view.camera_scan = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn camera_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.rdp.settings.camera_device.as_deref();
        let devices = &self.rdp_view.cameras;
        let choices = std::iter::once((None, tr(i18n_key::RDP_CAMERA_DEFAULT).to_owned())).chain(
            devices
                .iter()
                .map(|(id, name)| (Some(id.clone()), name.clone())),
        );
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(choices.enumerate().map(|(index, (id, name))| {
                let active = selected == id.as_deref();
                ui::text_button_control(
                    ("rdp-camera-option", index),
                    name.clone(),
                    ButtonStyle::Neutral,
                    true,
                )
                .tooltip(ui::hint(name))
                .debug_selector(move || format!("rdp-camera-{index}"))
                .max_w_full()
                .truncate()
                .when(active, |button| {
                    button
                        .border_color(rgb(ui::colors().accent))
                        .text_color(rgb(ui::colors().accent))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.native_pending || this.prompts.is_blocked() {
                        return;
                    }
                    this.rdp.settings.camera_device.clone_from(&id);
                    cx.notify();
                }))
            }))
            .child(
                ui::icon_button(
                    "rdp-camera-refresh",
                    Icon::Refresh,
                    i18n_key::COMMON_REFRESH,
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_cameras(cx))),
            );
        let mut body = column().gap_1().child(buttons);
        if self.rdp_view.camera_scan.is_some() {
            body = body.child(hint(i18n_key::COMMON_LOADING));
        } else if selected.is_some_and(|id| !devices.iter().any(|(current, _)| current == id)) {
            body = body.child(
                hint(i18n_key::RDP_CAMERA_MISSING).debug_selector(|| "rdp-camera-missing".into()),
            );
        } else if devices.is_empty() {
            body = body.child(hint(i18n_key::RDP_CAMERA_EMPTY));
        }
        row(i18n_key::RDP_CAMERA_SOURCE, body).into_any_element()
    }

    fn choose_shared_directory(&mut self, cx: &mut Context<Self>) {
        if self.native_pending || self.rdp.settings.shared_folders.len() >= rustrdp::MAX_DRIVES {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        self.native_pending = true;
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr(i18n_key::RDP_CHOOSE_A_DIRECTORY_TO_SHARE_WITH_WINDOWS).into()),
        });
        cx.spawn(async move |this, cx| {
            let response = response.await;
            let _ = this.update(cx, |this, cx| {
                let valid = permit.is_valid();
                drop(permit);
                this.native_pending = false;
                if !valid {
                    cx.notify();
                    return;
                }
                this.picker_error = None;
                match response {
                    Ok(Ok(Some(paths))) => {
                        for path in paths.into_iter().take(1) {
                            if this
                                .rdp
                                .settings
                                .shared_folders
                                .iter()
                                .any(|folder| folder.path == path)
                            {
                                continue;
                            }
                            let name =
                                RdpSharedFolder::next_name(this.rdp.settings.shared_folders.iter());
                            if let Some(name) = name {
                                this.rdp.settings.shared_folders.push(RdpSharedFolder {
                                    name,
                                    path,
                                    read_only: true,
                                });
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        this.picker_error =
                            Some(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn shared_folders_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = column().child(hint(
            i18n_key::RDP_SHARED_DIRECTORIES_APPEAR_UNDER_THIS_PC_IN_WINDOWS,
        ));
        for (index, folder) in self.rdp.settings.shared_folders.iter().enumerate() {
            let label = format!("{}: {}", folder.name, folder.path.display());
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id(("share-path", index))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .tooltip(ui::hint(label.clone()))
                            .child(label),
                    )
                    .child(
                        ui::text_button(
                            ("rdp-share-mode", index),
                            if folder.read_only {
                                i18n_key::COMMON_READ_ONLY
                            } else {
                                i18n_key::RDP_READ_AND_WRITE
                            },
                            ButtonStyle::Neutral,
                        )
                        .tab_index(0)
                        .flex_shrink_0()
                        .border_1()
                        .border_color(rgb(ui::colors().border))
                        .focus(|style| style.border_color(rgb(ui::colors().accent)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.native_pending || this.prompts.is_blocked() {
                                return;
                            }
                            if let Some(folder) = this.rdp.settings.shared_folders.get_mut(index) {
                                folder.read_only = !folder.read_only;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        ui::icon_button(
                            ("rdp-share-remove", index),
                            Icon::Close,
                            i18n_key::RDP_REMOVE_SHARED_DIRECTORY,
                        )
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.native_pending || this.prompts.is_blocked() {
                                return;
                            }
                            if index < this.rdp.settings.shared_folders.len() {
                                this.rdp.settings.shared_folders.remove(index);
                                cx.notify();
                            }
                        })),
                    ),
            );
        }
        body.child(
            div().flex().child(
                ui::text_button_with_reason(
                    "rdp-add-share",
                    i18n_key::RDP_SHARE_LOCAL_DIRECTORY,
                    ButtonStyle::Neutral,
                    if self.native_pending {
                        Some(i18n_key::COMMON_FINISH_THE_CURRENT_DIALOG_FIRST)
                    } else {
                        (self.rdp.settings.shared_folders.len() >= rustrdp::MAX_DRIVES)
                            .then_some(i18n_key::RDP_SHARE_LIMIT)
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.choose_shared_directory(cx))),
            ),
        )
        .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn camera_choice_stays_bound_to_the_selected_device_after_refresh(app: &mut gpui::TestAppContext) {
    use crate::app::forms::ProfileKind;
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            camera: true,
            username: "user".into(),
            ..Default::default()
        },
    );
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            Some(profile.clone()),
            ProfileKind::Rdp,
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
            form.rdp_view.page = navigation::RdpPage::Resources;
            form.rdp_view.cameras = vec![("ab".repeat(32), "USB camera".into())];
            cx.notify();
        });
    });
    cx.run_until_parked();
    let camera = cx.debug_bounds("rdp-camera-1").unwrap().center();
    cx.simulate_click(camera, Default::default());
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            form.rdp_view.cameras = vec![("cd".repeat(32), "Another camera".into())];
            let saved = form.rdp_config(std::slice::from_ref(&profile), cx).unwrap();
            assert_eq!(saved.camera_device, Some("ab".repeat(32)));
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-camera-missing").is_some());
    let default = cx.debug_bounds("rdp-camera-0").unwrap().center();
    cx.simulate_click(default, Default::default());
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            let saved = form.rdp_config(&[profile], cx).unwrap();
            assert!(saved.camera && saved.camera_device.is_none());
        });
    });
}
