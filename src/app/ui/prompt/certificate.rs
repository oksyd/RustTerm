use super::{CopyField, TrustChoice, prompt_with_fields};
use gpui::{App, PromptButton, PromptLevel, Window};
use rustterm::i18n::{messages as key, tr};

#[derive(Clone, Copy)]
pub(crate) enum CertificateService {
    Rdp,
    Pve,
}

#[derive(Clone, Copy)]
pub(crate) enum CertificateUse {
    Connection,
    ProfileTest,
}

fn fingerprint_text(hex: &str) -> String {
    let mut text = String::with_capacity(95);
    for (index, digit) in hex.char_indices() {
        if index > 0 && index.is_multiple_of(2) {
            text.push(':');
        }
        text.push(digit.to_ascii_uppercase());
    }
    text
}

impl CertificateService {
    pub(crate) fn confirm(
        self,
        endpoint: &str,
        previous: Option<&str>,
        fingerprint: &str,
        usage: CertificateUse,
        window: &mut Window,
        cx: &mut App,
    ) -> impl Future<Output = TrustChoice> + use<> {
        let changed = previous.is_some();
        let (title, detail) = match (self, changed) {
            (Self::Rdp, false) => (
                key::RDP_VERIFY_RDP_SERVER_CERTIFICATE,
                key::RDP_CERTIFICATE_VERIFY_FIRST,
            ),
            (Self::Rdp, true) => (
                key::RDP_CERTIFICATE_CHANGED,
                key::RDP_CERTIFICATE_VERIFY_CHANGE,
            ),
            (Self::Pve, false) => (
                key::PVE_CERTIFICATE_VERIFY,
                key::PVE_CERTIFICATE_VERIFY_FIRST,
            ),
            (Self::Pve, true) => (
                key::PVE_CERTIFICATE_CHANGED,
                key::PVE_CERTIFICATE_VERIFY_CHANGE,
            ),
        };
        let mut fields = Vec::new();
        if let Some(saved) = previous {
            fields.push(CopyField {
                label: tr(key::COMMON_CERTIFICATE_SAVED_SHA256).into(),
                value: fingerprint_text(saved),
            });
        }
        fields.push(CopyField {
            label: tr(key::COMMON_CERTIFICATE_PRESENTED_SHA256).into(),
            value: fingerprint_text(fingerprint),
        });
        let save = match (self, usage) {
            (Self::Rdp, CertificateUse::ProfileTest) => None,
            (Self::Pve, CertificateUse::ProfileTest) => {
                Some(key::PVE_CERTIFICATE_REMEMBER_IN_DRAFT)
            }
            (_, CertificateUse::Connection) if changed => Some(key::COMMON_CERTIFICATE_REPLACE),
            (_, CertificateUse::Connection) => Some(key::TERMINAL_TRUST_AND_SAVE),
        };
        let mut actions = vec![
            PromptButton::cancel(tr(key::COMMON_CANCEL)),
            PromptButton::new(tr(key::RDP_TRUST_ONCE)),
        ];
        if let Some(label) = save {
            actions.push(PromptButton::new(tr(label)));
        }
        let answer = prompt_with_fields(
            if changed {
                PromptLevel::Critical
            } else {
                PromptLevel::Warning
            },
            tr(title),
            &rustterm::trf!(detail, endpoint = endpoint),
            fields,
            &actions,
            window,
            cx,
        );
        async move {
            match answer.await {
                Some(1) => TrustChoice::Once,
                Some(2) if save.is_some() => TrustChoice::Save,
                _ => TrustChoice::Reject,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[gpui::test]
    fn rdp_tests_identify_the_endpoint_and_never_offer_permanent_trust(
        app: &mut gpui::TestAppContext,
    ) {
        let cx = app.add_empty_window();
        let ask = |window: &mut Window, cx: &mut App| {
            CertificateService::Rdp.confirm(
                "[2001:db8::1]:3390",
                Some("abcd"),
                "1234",
                CertificateUse::ProfileTest,
                window,
                cx,
            )
        };
        let cancelled = cx.update(ask);
        cx.run_until_parked();
        let detail = cx.update(|window, cx| super::super::open_detail(window, cx).unwrap());
        assert!(detail.contains("[2001:db8::1]:3390"), "{detail}");
        cx.simulate_keystrokes("enter");
        assert_eq!(cancelled.now_or_never(), Some(TrustChoice::Reject));
        let response = cx.update(ask);
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-c");
        assert!(cx.read_from_clipboard().is_none());
        cx.simulate_keystrokes("home ctrl-c");
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("AB:CD")
        );
        cx.simulate_keystrokes("right ctrl-insert");
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("12:34")
        );
        cx.simulate_keystrokes("end enter");
        assert_eq!(response.now_or_never(), Some(TrustChoice::Once));
    }
}
