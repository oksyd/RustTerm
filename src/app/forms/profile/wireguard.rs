//! Only the endpoint is shown in the form. File contents stay out of editable
//! fields, draft snapshots, labels and saved connection metadata.
use super::super::{column, hint, row};
use super::{ProfileForm, vpn::VpnKind};
use crate::app::ui;
use gpui::{AnyElement, Context, PathPromptOptions, div, prelude::*, rgb};
use rustterm::{
    config::{Secret, VpnGateway, WIREGUARD_CONFIG_LIMIT, WireGuardGateway},
    i18n::{Message, messages as key, tr},
};
use std::{fs::File, io::Read, path::Path};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) enum WireGuardDraft {
    #[default]
    Unchanged,
    Imported(WireGuardGateway, Secret),
    Error(Message),
}

impl WireGuardDraft {
    fn read(path: &Path) -> Self {
        match read_configuration(path) {
            Ok((gateway, secret)) => Self::Imported(gateway, secret),
            Err(message) => Self::Error(message),
        }
    }

    pub(super) fn clear_sensitive(&mut self) {
        if matches!(self, Self::Imported(..)) {
            *self = Self::Error(key::CONNECTIONS_WG_CLEARED.into());
        }
    }

    pub(super) fn gateway(&self, saved: Option<&VpnGateway>) -> Result<WireGuardGateway, Message> {
        match self {
            Self::Imported(gateway, _) => Ok(gateway.clone()),
            Self::Error(message) => Err(message.clone()),
            Self::Unchanged => match saved {
                Some(VpnGateway::WireGuard(gateway)) if gateway.credential.is_some() => {
                    Ok(gateway.clone())
                }
                _ => Err(key::CONNECTIONS_WG_IMPORT_REQUIRED.into()),
            },
        }
    }

    pub(super) fn secret(&self) -> Option<Secret> {
        match self {
            Self::Imported(_, secret) => Some(Secret::new(secret.expose().to_owned())),
            _ => None,
        }
    }
}

fn read_configuration(path: &Path) -> Result<(WireGuardGateway, Secret), Message> {
    let failed = || Message::new(key::CONNECTIONS_WG_READ_FAILED);
    if !path.is_file() {
        return Err(failed());
    }
    let mut contents = Zeroizing::new(String::with_capacity(WIREGUARD_CONFIG_LIMIT + 1));
    File::open(path)
        .and_then(|file| {
            file.take(WIREGUARD_CONFIG_LIMIT as u64 + 1)
                .read_to_string(&mut contents)
        })
        .map_err(|_| failed())?;
    let gateway = WireGuardGateway::from_config(&contents).map_err(Message::from_error)?;
    Ok((gateway, Secret::new(std::mem::take(&mut contents))))
}

impl ProfileForm {
    fn import_wireguard(&mut self, cx: &mut Context<Self>) {
        if self.native_pending || self.vpn_kind != Some(VpnKind::WireGuard) {
            return;
        }
        let Some(permit) = self.prompts.acquire() else {
            return;
        };
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr(key::CONNECTIONS_WG_IMPORT).into()),
        });
        self.native_pending = true;
        cx.spawn(async move |this, cx| {
            let result = match response.await {
                Ok(Ok(Some(paths))) if permit.is_valid() => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_executor()
                            .spawn(async move { WireGuardDraft::read(&path) })
                            .await,
                    ),
                    None => None,
                },
                Ok(Ok(_)) => None,
                _ => Some(WireGuardDraft::Error(
                    key::COMMON_COULD_NOT_OPEN_THE_FILE_PICKER_PLEASE_TRY_AGAIN.into(),
                )),
            };
            let _ = this.update(cx, |form, cx| {
                form.native_pending = false;
                if permit.is_valid()
                    && form.vpn_kind == Some(VpnKind::WireGuard)
                    && let Some(result) = result
                {
                    form.test = None;
                    form.pve_certificate = None;
                    form.library
                        .replacing_import(std::mem::replace(&mut form.wireguard, result));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn wireguard_fields(
        &self,
        test: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let saved = self.saved_vpn(self.original.as_slice());
        let gateway = self.wireguard.gateway(saved).ok();
        let import = ui::text_button_with_reason(
            "import-wireguard",
            if gateway.is_some() {
                key::CONNECTIONS_WG_REPLACE
            } else {
                key::CONNECTIONS_WG_IMPORT
            },
            ui::ButtonStyle::Neutral,
            self.native_pending
                .then_some(key::COMMON_FINISH_THE_CURRENT_DIALOG_FIRST),
        )
        .debug_selector(|| "import-wireguard".into())
        .on_click(cx.listener(|this, _, _, cx| this.import_wireguard(cx)));
        let mut body = column().gap_2().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(import)
                .child(test),
        );
        if let WireGuardDraft::Error(error) = &self.wireguard {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::colors().danger))
                    .child(error.render()),
            );
        } else if let Some(gateway) = gateway {
            body = body.child(div().min_w_0().truncate().child(gateway.endpoint));
        } else {
            body = body.child(hint(key::CONNECTIONS_WG_HELP));
        }
        row(key::CONNECTIONS_WG_PROFILE, body).into_any_element()
    }
}
