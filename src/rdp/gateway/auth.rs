//! The HTTPS peer has already passed platform certificate verification.
//! One authentication exchange per TLS connection. Never retry a rejected
//! credential with a weaker scheme or forward it to another authority.
use super::{Gateway, RdpError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::header::{HeaderMap, HeaderValue, WWW_AUTHENTICATE};
use sha2::{Digest, Sha256, Sha384, Sha512};
use sspi::{
    AuthIdentity, BufferType, ClientRequestFlags, CredentialUse, DataRepresentation, Ntlm,
    SecurityBuffer, SecurityStatus, Sspi, SspiImpl, Username,
};
use x509_cert::der::Decode;
use zeroize::Zeroizing;

#[derive(PartialEq, Eq)]
pub(super) enum Phase {
    Anonymous,
    Extended,
    Challenge,
    Authenticated,
}

impl Phase {
    pub fn request(
        &mut self,
        headers: &HeaderMap,
        gateway: &Gateway,
        ntlm: &mut impl FnMut(&[u8]) -> rustrdp::Result<Vec<u8>>,
    ) -> Result<HeaderValue> {
        let find = |scheme: &str| challenge(headers, scheme);
        let (phase, authorization) = match self {
            Self::Anonymous if find("SSPI_NTLM").is_some() => (Self::Extended, "SSPI_NTLM".into()),
            Self::Anonymous if find("NTLM") == Some("") => (
                Self::Challenge,
                format!("NTLM {}", STANDARD.encode(ntlm(&[])?)),
            ),
            Self::Challenge => {
                let challenge = find("NTLM")
                    .filter(|s| !s.is_empty())
                    .ok_or(RdpError::Authentication)?;
                let bytes = STANDARD
                    .decode(challenge)
                    .map_err(|_| RdpError::Authentication)?;
                (
                    Self::Authenticated,
                    format!("NTLM {}", STANDARD.encode(ntlm(&bytes)?)),
                )
            }
            Self::Anonymous if find("Basic").is_some() && !gateway.account.contains(':') => {
                let raw =
                    Zeroizing::new(format!("{}:{}", gateway.account, gateway.password.expose()));
                let mut value = String::from("Basic ");
                STANDARD.encode_string(raw.as_bytes(), &mut value);
                (Self::Authenticated, value)
            }
            _ => return Err(RdpError::Authentication),
        };
        *self = phase;
        let mut value = HeaderValue::from_str(&Zeroizing::new(authorization))
            .map_err(|_| RdpError::Authentication)?;
        value.set_sensitive(true);
        Ok(value)
    }
}

fn binding(der: &[u8]) -> Result<Vec<u8>> {
    let cert = x509_cert::Certificate::from_der(der).map_err(|_| RdpError::Tls)?;
    let mut token = b"tls-server-end-point:".to_vec();
    match cert.signature_algorithm().oid.to_string().as_str() {
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => token.extend(Sha384::digest(der)),
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => token.extend(Sha512::digest(der)),
        _ => token.extend(Sha256::digest(der)),
    }
    Ok(token)
}

pub(super) fn ntlm(
    gateway: &Gateway,
    host: &str,
    cert: &[u8],
) -> Result<impl FnMut(&[u8]) -> rustrdp::Result<Vec<u8>> + Send + 'static> {
    let target = format!("HTTP/{host}");
    let mut provider = Ntlm::new();
    provider.set_channel_bindings(&binding(cert)?);
    let identity = AuthIdentity {
        username: Username::parse(&gateway.account).map_err(|_| RdpError::InvalidConfig)?,
        password: gateway.password.expose().to_owned().into(),
    };
    let mut credentials = provider
        .acquire_credentials_handle()
        .with_credential_use(CredentialUse::Outbound)
        .with_auth_data(&identity)
        .execute(&mut provider)
        .map_err(|_| RdpError::Authentication)?
        .credentials_handle;
    Ok(move |bytes: &[u8]| {
        let mut input = [SecurityBuffer::new(bytes.to_vec(), BufferType::Token)];
        let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let mut builder = provider
            .initialize_security_context()
            .with_credentials_handle(&mut credentials)
            .with_context_requirements(
                ClientRequestFlags::CONFIDENTIALITY | ClientRequestFlags::ALLOCATE_MEMORY,
            )
            .with_target_data_representation(DataRepresentation::Native)
            .with_target_name(&target)
            .with_input(&mut input)
            .with_output(&mut output);
        let failure = || rustrdp::Error::Invalid("gateway NTLM authentication");
        let result = provider
            .initialize_security_context_impl(&mut builder)
            .map_err(|_| failure())?
            .resolve_to_result()
            .map_err(|_| failure())?;
        let expected = if bytes.is_empty() {
            SecurityStatus::ContinueNeeded
        } else {
            SecurityStatus::Ok
        };
        if expected != result.status || output[0].buffer.is_empty() {
            return Err(failure());
        }
        Ok(std::mem::take(&mut output[0].buffer))
    })
}

fn challenge<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .map(|s| s.split_once(' ').unwrap_or((s, "")))
        .find_map(|(name, args)| name.eq_ignore_ascii_case(scheme).then(|| args.trim()))
}

type TokenProvider = Box<dyn FnMut(&[u8]) -> rustrdp::Result<Vec<u8>> + Send>;

pub(super) enum Exchange {
    Password(Phase, TokenProvider),
    Kerberos(Box<Kerberos>),
}

impl Exchange {
    pub fn new(gateway: &Gateway, host: &str, cert: &[u8]) -> Result<Self> {
        match &gateway.kerberos {
            Some(url) => Ok(Self::Kerberos(Box::new(Kerberos::new(
                gateway,
                host,
                cert,
                url.clone(),
            )?))),
            None => Ok(Self::Password(
                Phase::Anonymous,
                Box::new(ntlm(gateway, host, cert)?),
            )),
        }
    }
    pub fn extended(&self) -> bool {
        matches!(self, Self::Password(Phase::Extended, _))
    }
    pub fn can_switch(&self) -> bool {
        match self {
            Self::Password(phase, _) => *phase != Phase::Challenge,
            Self::Kerberos(k) => k.steps == 0 || k.complete,
        }
    }
    pub async fn respond(&mut self, headers: &HeaderMap, gateway: &Gateway) -> Result<HeaderValue> {
        match self {
            Self::Password(phase, ntlm) => phase.request(headers, gateway, ntlm),
            Self::Kerberos(k) => {
                let bytes = k.step(headers).await?;
                if bytes.is_empty() {
                    return Err(RdpError::Authentication);
                }
                let value = Zeroizing::new(format!("Negotiate {}", STANDARD.encode(bytes)));
                let mut authorization =
                    HeaderValue::from_str(&value).map_err(|_| RdpError::Authentication)?;
                authorization.set_sensitive(true);
                Ok(authorization)
            }
        }
    }
    pub async fn confirm(&mut self, headers: &HeaderMap) -> Result<()> {
        match self {
            Self::Password(Phase::Extended | Phase::Authenticated, _) => Ok(()),
            Self::Password(_, _) => Err(RdpError::Authentication),
            Self::Kerberos(k) => {
                if k.steps == 0 {
                    return Err(RdpError::Authentication);
                }
                if !k.complete && !k.step(headers).await?.is_empty() {
                    return Err(RdpError::Authentication);
                }
                if !k.complete {
                    return Err(RdpError::Authentication);
                }
                Ok(())
            }
        }
    }
}

pub(super) struct Kerberos {
    provider: sspi::Negotiate,
    credentials: <sspi::Negotiate as SspiImpl>::CredentialsHandle,
    kdc: crate::rdp::kdc::Kdc<'static>,
    channel: Vec<u8>,
    target: String,
    steps: u8,
    complete: bool,
}

impl Kerberos {
    fn new(gateway: &Gateway, host: &str, cert: &[u8], url: url::Url) -> Result<Self> {
        use crate::rdp::kdc;
        let mut provider = sspi::Negotiate::new_client(kdc::kerberos_config(url.clone()))?;
        let identity = sspi::Credentials::from(AuthIdentity {
            username: Username::parse(&gateway.account).map_err(|_| RdpError::InvalidConfig)?,
            password: gateway.password.expose().to_owned().into(),
        });
        let credentials = provider
            .acquire_credentials_handle()
            .with_credential_use(CredentialUse::Outbound)
            .with_auth_data(&identity)
            .execute(&mut provider)?
            .credentials_handle;
        let binding = binding(cert)?;
        let mut channel = vec![0; 24];
        channel.extend((binding.len() as u32).to_le_bytes());
        channel.extend(32u32.to_le_bytes());
        channel.extend(binding);
        Ok(Self {
            provider,
            credentials,
            channel,
            target: format!("HTTP/{host}"),
            kdc: kdc::Kdc::new(url, None),
            steps: 0,
            complete: false,
        })
    }
    async fn step(&mut self, headers: &HeaderMap) -> Result<Vec<u8>> {
        let challenge = challenge(headers, "Negotiate").ok_or(RdpError::Authentication)?;
        if self.complete || self.steps >= 8 || (self.steps == 0) != challenge.is_empty() {
            return Err(RdpError::Authentication);
        }
        self.steps += 1;
        let bytes = STANDARD
            .decode(challenge)
            .map_err(|_| RdpError::Authentication)?;
        let mut input = [
            SecurityBuffer::new(bytes, BufferType::Token),
            SecurityBuffer::new(self.channel.clone(), BufferType::ChannelBindings),
        ];
        let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
        let mut builder = self
            .provider
            .initialize_security_context()
            .with_credentials_handle(&mut self.credentials)
            .with_context_requirements(
                ClientRequestFlags::MUTUAL_AUTH
                    | ClientRequestFlags::ALLOCATE_MEMORY
                    | ClientRequestFlags::CONNECTION,
            )
            .with_target_data_representation(DataRepresentation::Native)
            .with_target_name(&self.target)
            .with_input(&mut input)
            .with_output(&mut output);
        let producer = self
            .provider
            .initialize_security_context_impl(&mut builder)?;
        let result = crate::rdp::kdc::Kdc::resolve(Some(&self.kdc), producer).await?;
        self.complete = match result.status {
            SecurityStatus::Ok => true,
            SecurityStatus::ContinueNeeded => false,
            _ => return Err(RdpError::Authentication),
        };
        Ok(std::mem::take(&mut output[0].buffer))
    }
}
