use super::*;
use rustterm::i18n::messages as i18n_key;

#[derive(Default)]
pub(super) struct DeviceList {
    items: Vec<(String, String)>,
    scan: Option<gpui::Task<()>>,
}

struct DevicePicker {
    id: &'static str,
    label: &'static str,
    source: &'static str,
    fallback: &'static str,
    missing: &'static str,
    empty: &'static str,
    allow_empty: bool,
    enumerate: fn() -> Vec<(String, String)>,
    read: fn(&RdpConfig) -> (bool, &[String]),
    edit: fn(&mut RdpConfig) -> (&mut bool, &mut Vec<String>),
}

const DEVICE_PICKERS: &[DevicePicker] = &[
    DevicePicker {
        id: "rdp-camera",
        label: i18n_key::RDP_CAMERA,
        source: i18n_key::RDP_CAMERA_SOURCE,
        fallback: i18n_key::RDP_CAMERA_DEFAULT,
        missing: i18n_key::RDP_CAMERA_MISSING,
        empty: i18n_key::RDP_CAMERA_EMPTY,
        allow_empty: false,
        enumerate: rustterm::rdp::cameras,
        read: |s| (s.camera, &s.camera_devices),
        edit: |s| (&mut s.camera, &mut s.camera_devices),
    },
    #[cfg(feature = "rdp-enterprise")]
    DevicePicker {
        id: "rdp-printer",
        label: i18n_key::RDP_PRINTER,
        source: i18n_key::RDP_PRINTER_SOURCE,
        fallback: i18n_key::RDP_PRINTER_DEFAULT,
        missing: i18n_key::RDP_PRINTER_MISSING,
        empty: i18n_key::RDP_PRINTER_EMPTY,
        allow_empty: false,
        enumerate: || {
            rustterm::rdp::printers()
                .into_iter()
                .map(|name| (name.clone(), name))
                .collect()
        },
        read: |s| (s.printer, &s.printer_queues),
        edit: |s| (&mut s.printer, &mut s.printer_queues),
    },
    #[cfg(feature = "rdp-enterprise")]
    DevicePicker {
        id: "rdp-portable",
        label: i18n_key::RDP_PORTABLE,
        source: i18n_key::RDP_PORTABLE_SOURCE,
        fallback: i18n_key::RDP_PORTABLE_CLEAR,
        missing: i18n_key::RDP_PORTABLE_MISSING,
        empty: i18n_key::RDP_PORTABLE_EMPTY,
        allow_empty: true,
        enumerate: rustterm::rdp::portable_devices,
        read: |s| (s.portable, &s.portable_devices),
        edit: |s| (&mut s.portable, &mut s.portable_devices),
    },
];

impl ProfileForm {
    pub(super) fn rdp_resources(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = column()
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
            .child(self.rdp_choices(
                "rdp-audio-output",
                i18n_key::RDP_AUDIO_PLAYBACK,
                self.rdp.settings.audio_output,
                [
                    (rustrdp::AudioOutput::Client, i18n_key::RDP_LOCAL_COMPUTER),
                    (rustrdp::AudioOutput::Server, i18n_key::RDP_REMOTE_COMPUTER),
                    (rustrdp::AudioOutput::Off, i18n_key::COMMON_OFF),
                ],
                |this, mode, _, _| this.rdp.settings.audio_output = mode,
                cx,
            ))
            .when(self.rdp.settings.audio_output.local(), |body| {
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
            .children(
                DEVICE_PICKERS
                    .iter()
                    .map(|picker| self.share_devices(picker, cx)),
            );
        #[cfg(feature = "rdp-enterprise")]
        let body = body
            .when(!self.rdp.card_logon(), |body| {
                body.child(self.rdp_toggle(
                    "rdp-smart-card",
                    i18n_key::RDP_SMART_CARD,
                    self.rdp.settings.smart_card,
                    |s| s.smart_card = !s.smart_card,
                    cx,
                ))
            })
            .child(self.rdp_toggle(
                "rdp-location",
                i18n_key::RDP_LOCATION,
                self.rdp.settings.location,
                |s| s.location = !s.location,
                cx,
            ))
            .child(self.rdp_toggle(
                "rdp-webauthn",
                i18n_key::RDP_WEBAUTHN,
                self.rdp.settings.webauthn,
                |s| s.webauthn = !s.webauthn,
                cx,
            ))
            .child(self.fields.selected_rows(DEVICE_FIELDS))
            .child(hint(i18n_key::RDP_DEVICES_HELP));
        body.child(self.shared_folders_body(cx)).into_any_element()
    }

    pub(super) fn refresh_selected_devices(&mut self, cx: &mut Context<Self>) {
        for picker in DEVICE_PICKERS {
            if (picker.read)(&self.rdp.settings).0 {
                self.refresh_devices(picker, cx);
            }
        }
    }

    fn refresh_devices(&mut self, picker: &'static DevicePicker, cx: &mut Context<Self>) {
        if self.native_pending || self.prompts.is_blocked() {
            return;
        }
        let list = self.rdp_view.devices.entry(picker.id).or_default();
        if list.scan.is_some() {
            return;
        }
        let worker = cx
            .background_executor()
            .spawn(async move { (picker.enumerate)() });
        list.scan = Some(cx.spawn(async move |this, cx| {
            let devices = worker.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(list) = this.rdp_view.devices.get_mut(picker.id) {
                    list.items = devices;
                    list.scan = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn share_devices(&self, picker: &'static DevicePicker, cx: &mut Context<Self>) -> AnyElement {
        let (enabled, selected) = (picker.read)(&self.rdp.settings);
        column()
            .gap_1()
            .child(
                ui::toggle_row(picker.id, tr(picker.label), Option::<&str>::None, enabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.native_pending || this.prompts.is_blocked() {
                            return;
                        }
                        let (flag, _) = (picker.edit)(&mut this.rdp.settings);
                        *flag = !*flag;
                        if *flag {
                            this.refresh_devices(picker, cx);
                        } else {
                            this.rdp_view.devices.remove(picker.id);
                        }
                        cx.notify();
                    })),
            )
            .when(enabled, |body| {
                body.child(self.device_picker(picker, selected, cx))
            })
            .into_any_element()
    }

    fn device_picker(
        &self,
        picker: &'static DevicePicker,
        selected: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = picker.id;
        let list = self.rdp_view.devices.get(id);
        let devices = list.map_or(&[][..], |list| list.items.as_slice());
        let choices = std::iter::once((None, tr(picker.fallback).to_owned())).chain(
            devices
                .iter()
                .map(|(key, name)| (Some(key.clone()), name.clone())),
        );
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(choices.enumerate().map(|(index, (key, name))| {
                let active = key
                    .as_ref()
                    .map_or(selected.is_empty(), |k| selected.contains(k));
                let enabled = active || key.is_none() || selected.len() < 16;
                ui::text_button_control((id, index), name.clone(), ButtonStyle::Neutral, enabled)
                    .tooltip(ui::hint(name))
                    .debug_selector(move || format!("{id}-{index}"))
                    .max_w_full()
                    .truncate()
                    .when(active, |button| {
                        button
                            .border_color(rgb(ui::colors().accent))
                            .text_color(rgb(ui::colors().accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !enabled || this.native_pending || this.prompts.is_blocked() {
                            return;
                        }
                        let (_, selected) = (picker.edit)(&mut this.rdp.settings);
                        match &key {
                            None => selected.clear(),
                            Some(k) if selected.contains(k) => {
                                if selected.len() > 1 || picker.allow_empty {
                                    selected.retain(|v| v != k);
                                }
                            }
                            Some(k) => selected.push(k.clone()),
                        }
                        cx.notify();
                    }))
            }))
            .child(
                ui::icon_button((id, usize::MAX), Icon::Refresh, i18n_key::COMMON_REFRESH)
                    .on_click(cx.listener(move |this, _, _, cx| this.refresh_devices(picker, cx))),
            );
        let mut body = column().gap_1().child(buttons);
        if list.is_some_and(|list| list.scan.is_some()) {
            body = body.child(hint(i18n_key::COMMON_LOADING));
        } else if selected
            .iter()
            .any(|k| !devices.iter().any(|(key, _)| key == k))
        {
            body = body.child(hint(picker.missing).debug_selector(move || format!("{id}-missing")));
        } else if devices.is_empty() {
            body = body.child(hint(picker.empty));
        }
        row(picker.source, body).into_any_element()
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
                        .debug_selector(move || format!("rdp-share-remove-{index}"))
                        .tab_index(0)
                        .on_click(ui::first_click(
                            cx,
                            move |this, _, cx| {
                                if this.native_pending || this.prompts.is_blocked() {
                                    return;
                                }
                                if index < this.rdp.settings.shared_folders.len() {
                                    this.rdp.settings.shared_folders.remove(index);
                                    cx.notify();
                                }
                            },
                        )),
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
        .when_some(self.picker_error, |body, error| {
            body.child(
                ui::feedback(tr(error), true).debug_selector(|| "rdp-share-picker-error".into()),
            )
        })
        .into_any_element()
    }
}

#[cfg(test)]
fn shared_directories(
    app: &mut gpui::TestAppContext,
) -> (gpui::Entity<ProfileForm>, &mut gpui::VisualTestContext) {
    let root = std::env::current_dir().unwrap();
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            shared_folders: ["First", "Second"]
                .map(|name| RdpSharedFolder {
                    name: name.into(),
                    path: root.join(name),
                    read_only: true,
                })
                .into(),
            ..Default::default()
        },
    );
    let (form, cx) = app.add_window_view(|window, cx| {
        window.activate_window();
        let mut form =
            ProfileForm::new(profile.into(), vec![], vec![], None, Default::default(), cx);
        form.rdp_view.page = navigation::RdpPage::Resources;
        form
    });
    cx.simulate_resize(gpui::size(px(960.), px(1080.)));
    cx.run_until_parked();
    (form, cx)
}

#[cfg(test)]
#[gpui::test]
fn directory_picker_failures_are_visible_until_retry(app: &mut gpui::TestAppContext) {
    let (form, cx) = shared_directories(app);
    form.update(cx, |form, cx| {
        form.picker_error = Some(i18n_key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-share-picker-error").is_some());
    form.update(cx, |form, cx| form.choose_shared_directory(cx));
    let selected = std::env::current_dir().unwrap();
    cx.cx
        .simulate_path_prompt_response(|_| Some(vec![selected.clone()]));
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-share-picker-error").is_none());
    form.read_with(cx, |form, _| {
        assert!(
            form.rdp
                .settings
                .shared_folders
                .iter()
                .any(|f| f.path == selected && f.read_only)
        );
    });
}

#[cfg(test)]
#[gpui::test]
fn double_clicking_remove_keeps_the_next_shared_directory(app: &mut gpui::TestAppContext) {
    let (form, cx) = shared_directories(app);
    let position = cx.debug_bounds("rdp-share-remove-0").unwrap().center();
    cx.simulate_click(position, Default::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("rdp-share-remove-0")
            .unwrap()
            .contains(&position)
    );
    crate::app::second_click(cx, position);
    form.read_with(cx, |form, _| {
        let folders = &form.rdp.settings.shared_folders;
        assert_eq!(folders.len(), 1, "one double-click removed two directories");
        assert_eq!(folders[0].name, "Second");
    });
    cx.simulate_click(position, Default::default());
    cx.run_until_parked();
    assert!(form.read_with(cx, |form, _| form.rdp.settings.shared_folders.is_empty()));
}

#[cfg(all(test, target_os = "linux"))]
#[gpui::test]
fn camera_choice_stays_bound_to_the_selected_device_after_refresh(app: &mut gpui::TestAppContext) {
    let profile = Profile::rdp(
        "Desktop",
        RdpConfig {
            camera: true,
            printer: cfg!(feature = "rdp-enterprise"),
            portable: cfg!(feature = "rdp-enterprise"),
            username: "user".into(),
            ..Default::default()
        },
    );
    let (form, cx) = app.add_window_view(|_, cx| {
        ProfileForm::new(
            profile.clone().into(),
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
            form.rdp_view.devices.entry("rdp-camera").or_default().items = vec![
                ("ab".repeat(32), "USB camera".into()),
                ("cd".repeat(32), "Rear".into()),
            ];
            #[cfg(feature = "rdp-enterprise")]
            {
                form.rdp_view
                    .devices
                    .entry("rdp-portable")
                    .or_default()
                    .items = vec![
                    ("aa".repeat(32), "Media player".into()),
                    ("bb".repeat(32), "Camera".into()),
                ];
                form.rdp_view
                    .devices
                    .entry("rdp-printer")
                    .or_default()
                    .items = vec![("A".into(), "A".into()), ("B".into(), "B".into())];
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    let camera = cx.debug_bounds("rdp-camera-1").unwrap().center();
    cx.simulate_click(camera, Default::default());
    #[cfg(not(feature = "rdp-enterprise"))]
    for selector in ["rdp-printer-1", "rdp-portable-1"] {
        assert!(cx.debug_bounds(selector).is_none());
    }
    #[cfg(feature = "rdp-enterprise")]
    let selectors: &[&str] = &[
        "rdp-camera-2",
        "rdp-printer-1",
        "rdp-printer-2",
        "rdp-portable-1",
    ];
    #[cfg(not(feature = "rdp-enterprise"))]
    let selectors: &[&str] = &["rdp-camera-2"];
    for &selector in selectors {
        cx.run_until_parked();
        let center = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(center, Default::default());
    }
    cx.update(|_, cx| {
        form.update(cx, |form, cx| {
            form.rdp_view.devices.entry("rdp-camera").or_default().items =
                vec![("cd".repeat(32), "Another camera".into())];
            let saved = form.rdp_config(std::slice::from_ref(&profile), cx).unwrap();
            assert_eq!(saved.camera_devices, ["ab".repeat(32), "cd".repeat(32)]);
            #[cfg(feature = "rdp-enterprise")]
            {
                assert_eq!(saved.portable_devices, ["aa".repeat(32)]);
                assert_eq!(saved.printer_queues, ["A", "B"]);
            }
            assert_eq!(
                saved.requires_enterprise(),
                cfg!(feature = "rdp-enterprise")
            );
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
            assert!(saved.camera && saved.camera_devices.is_empty());
        });
    });
}
