use super::{
    PromptSender, PveError, Result, Secret,
    http::{ApiCall, Endpoint},
};
use crate::{
    config::PveAuth,
    i18n::{messages as key, tr},
    session::{AuthenticationChallenge, AuthenticationPrompt, AuthenticationService},
};
use hyper::{
    body::Bytes,
    header::{self, HeaderMap, HeaderValue},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;
use url::{Position, form_urlencoded};
use zeroize::Zeroizing;

pub(super) enum Login {
    ApiToken(HeaderValue),
    Password { username: String, password: Secret },
}

impl Login {
    pub(super) fn new(auth: &PveAuth, secret: Secret) -> Result<Self> {
        match auth {
            PveAuth::Password(username) => {
                if secret.expose().is_empty() {
                    return Err(PveError::PasswordRejected);
                }
                Ok(Self::Password {
                    username: username.clone(),
                    password: secret,
                })
            }
            PveAuth::ApiToken(id) => {
                let value = secret.expose();
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err(PveError::Unauthorized);
                }
                let header = sensitive(&format!("PVEAPIToken={id}={value}"))?;
                Ok(Self::ApiToken(header))
            }
        }
    }

    pub(super) async fn authenticate(
        self,
        endpoint: &Endpoint,
        prompts: Option<PromptSender>,
    ) -> Result<Authentication> {
        match self {
            Self::ApiToken(header) => Ok(Authentication::ApiToken(header)),
            Self::Password { username, password } => {
                let mut reply = request_ticket(endpoint, &username, &password, None)
                    .await
                    .map_err(|err| match err {
                        PveError::Unauthorized => PveError::PasswordRejected,
                        err => err,
                    })?;
                drop(password);
                let username = reply.account(&username)?;
                if let Some(factors) = reply.factors()? {
                    let answer = factors.prompt(endpoint, &username, prompts).await?;
                    let mut completed =
                        request_ticket(endpoint, &username, &answer, Some(&reply.ticket))
                            .await
                            .map_err(|err| match err {
                                PveError::Unauthorized => PveError::FactorRejected,
                                err => err,
                            })?;
                    // The first login response supplies the CSRF token for this session.
                    completed.csrf = reply.csrf.or(completed.csrf);
                    reply = completed;
                }
                let ticket = reply.into_ticket(&username)?;
                Ok(Authentication::Session(Mutex::new(Some(ticket))))
            }
        }
    }
}

fn sensitive(value: &str) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(value).map_err(|_| PveError::Response)?;
    header.set_sensitive(true);
    Ok(header)
}

async fn request_ticket(
    endpoint: &Endpoint,
    username: &str,
    credential: &Secret,
    challenge: Option<&str>,
) -> Result<TicketReply> {
    let form = {
        let mut form = form_urlencoded::Serializer::new(String::new());
        form.append_pair("username", username)
            .append_pair("password", credential.expose());
        match challenge {
            Some(challenge) => form.append_pair("tfa-challenge", challenge),
            None => form.append_pair("new-format", "1"),
        };
        Bytes::from_owner(Zeroizing::new(form.finish().into_bytes()))
    };
    endpoint
        .request(
            ApiCall::Post,
            endpoint.url(&["access", "ticket"], &[])?,
            HeaderMap::new(),
            form,
        )
        .await
}

pub(super) enum Authentication {
    ApiToken(HeaderValue),
    Session(Mutex<Option<Ticket>>),
}

impl Authentication {
    pub(super) async fn headers(&self, endpoint: &Endpoint, write: bool) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        match self {
            Self::ApiToken(token) => {
                headers.insert(header::AUTHORIZATION, token.clone());
            }
            Self::Session(session) => {
                let mut slot = session.lock().await;
                let ticket = slot.as_ref().ok_or(PveError::SessionExpired)?;
                let now = Instant::now();
                if now >= ticket.expires_at {
                    *slot = None;
                    return Err(PveError::SessionExpired);
                }
                if now >= ticket.renew_at {
                    match ticket.renew(endpoint).await {
                        Ok(fresh) => *slot = Some(fresh),
                        Err(PveError::SessionExpired) => {
                            *slot = None;
                            return Err(PveError::SessionExpired);
                        }
                        Err(error) => return Err(error),
                    }
                }
                let ticket = slot.as_ref().ok_or(PveError::SessionExpired)?;
                headers.insert(header::COOKIE, ticket.cookie.clone());
                if write {
                    headers.insert("csrfpreventiontoken", ticket.csrf.clone());
                }
            }
        }
        Ok(headers)
    }

    pub(super) async fn reject_cookie(&self, rejected: &HeaderValue) -> PveError {
        if let Self::Session(session) = self {
            let mut slot = session.lock().await;
            if slot
                .as_ref()
                .is_some_and(|ticket| ticket.cookie != rejected)
            {
                // A late 401 for the previous ticket must not close the renewed session.
                return PveError::Http(401);
            }
            *slot = None;
        }
        PveError::SessionExpired
    }
}

pub(super) struct Ticket {
    username: String,
    value: Secret,
    cookie: HeaderValue,
    csrf: HeaderValue,
    renew_at: Instant,
    expires_at: Instant,
}

impl Ticket {
    async fn renew(&self, endpoint: &Endpoint) -> Result<Self> {
        let reply = request_ticket(endpoint, &self.username, &self.value, None)
            .await
            .map_err(|e| match e {
                PveError::Unauthorized => PveError::SessionExpired,
                e => e,
            })?;
        if reply.is_partial() {
            return Err(PveError::SessionExpired);
        }
        reply.into_ticket(&self.username)
    }
}

#[derive(Deserialize)]
struct TicketReply {
    ticket: String,
    username: Option<String>,
    #[serde(rename = "CSRFPreventionToken")]
    csrf: Option<String>,
    #[serde(default, rename = "NeedTFA", deserialize_with = "super::pve_boolean")]
    need_tfa: bool,
}

impl TicketReply {
    fn account(&self, requested: &str) -> Result<String> {
        let user = self.username.as_deref().unwrap_or(requested);
        if user != requested && user.to_lowercase() != requested.to_lowercase() {
            return Err(PveError::Response);
        }
        Ok(user.to_owned())
    }

    fn is_partial(&self) -> bool {
        self.need_tfa || self.ticket.starts_with("PVE:!tfa!")
    }

    fn factors(&self) -> Result<Option<Factors>> {
        if !self.is_partial() {
            return Ok(None);
        }
        let (encoded, _) = self
            .ticket
            .strip_prefix("PVE:!tfa!")
            .ok_or(PveError::UnsupportedFactor)?
            .split_once(':')
            .ok_or(PveError::Response)?;
        let json = percent_decode_str(encoded)
            .decode_utf8()
            .map_err(|_| PveError::Response)?;
        let factors: Factors = serde_json::from_str(&json).map_err(|_| PveError::Response)?;
        if !factors.totp && factors.recovery.is_empty() {
            return Err(PveError::UnsupportedFactor);
        }
        Ok(Some(factors))
    }

    fn into_ticket(self, requested: &str) -> Result<Ticket> {
        if self.is_partial() {
            return Err(PveError::FactorRejected);
        }
        let username = self.account(requested)?;
        let csrf = self
            .csrf
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(PveError::Response)?;
        if !self.ticket.starts_with("PVE:")
            || self.ticket.len() <= 4
            || self.ticket.len() > 8192
            || self.ticket.chars().any(char::is_control)
        {
            return Err(PveError::Response);
        }
        const URI_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~');
        let cookie = sensitive(&format!(
            "PVEAuthCookie={}",
            utf8_percent_encode(&self.ticket, URI_ESCAPE)
        ))?;
        // PVE tickets last two hours. Its login client renews during the final half hour.
        let issued = Instant::now();
        Ok(Ticket {
            username,
            value: Secret::new(self.ticket),
            cookie,
            csrf: sensitive(csrf)?,
            renew_at: issued + Duration::from_secs(90 * 60),
            expires_at: issued + Duration::from_secs(2 * 60 * 60),
        })
    }
}

#[derive(Deserialize)]
struct Factors {
    #[serde(default)]
    totp: bool,
    #[serde(default)]
    recovery: Vec<usize>,
}

impl Factors {
    fn answer(&self, input: &str) -> Result<Secret> {
        let input = input.trim();
        let kind = if self.totp
            && (6..=8).contains(&input.len())
            && input.bytes().all(|b| b.is_ascii_digit())
        {
            "totp"
        } else if !self.recovery.is_empty()
            && input.len() == 19
            && input
                .split('-')
                .all(|part| part.len() == 4 && part.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            "recovery"
        } else {
            return Err(PveError::FactorRejected);
        };
        Ok(Secret::new(format!("{kind}:{input}")))
    }

    async fn prompt(
        &self,
        endpoint: &Endpoint,
        username: &str,
        prompts: Option<PromptSender>,
    ) -> Result<Secret> {
        let sender = prompts.ok_or(PveError::FactorRequired)?;
        let label = if !self.totp {
            key::PVE_API_RECOVERY_KEY
        } else if self.recovery.is_empty() {
            key::PVE_API_TOTP_CODE
        } else {
            key::PVE_API_CODE_OR_RECOVERY_KEY
        };
        let (reply, response) = oneshot::channel();
        let cancelled = CancellationToken::new();
        let _guard = cancelled.clone().drop_guard();
        sender
            .send(AuthenticationChallenge {
                service: AuthenticationService::Pve,
                host: endpoint.origin[Position::BeforeHost..Position::AfterPort].into(),
                username: username.to_owned(),
                name: String::new(),
                instructions: String::new(),
                prompts: vec![AuthenticationPrompt {
                    label: tr(label).into(),
                    echo: false,
                }],
                reply,
                cancelled,
            })
            .await
            .map_err(|_| PveError::Cancelled)?;
        let answers = response.await.map_err(|_| PveError::Cancelled)?;
        let [answer] = answers.as_slice() else {
            return Err(PveError::Cancelled);
        };
        self.answer(answer.expose())
    }
}

#[cfg(test)]
mod tests;
