//! MS-RDPEWA 2.2.1 and 2.2.2. The platform must verify the client data hash,
//! the origin and the user locally before returning any assertion.
mod cbor;
use self::cbor::Value::{self, *};
use crate::{Error, Result};
const INVALID: Error = Error::Invalid("WebAuthn call");

/// Name of the WebAuthn dynamic virtual channel.
pub const CHANNEL: &str = "WebAuthN_Channel";

/// A decoded WebAuthn RPC. Enumeration of stored credentials is not offered.
#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    /// Report supported platform API version.
    Version,
    /// Query local platform authenticator availability.
    Available,
    /// Cancel a specific local operation.
    Cancel([u8; 16]),
    /// Register or authenticate with local user consent.
    Authenticate(Operation<'a>),
    /// Return E_NOTIMPL.
    Unsupported,
}

/// CTAP operation and the original client data, borrowed from the received packet.
#[derive(Debug, PartialEq, Eq)]
pub struct Operation<'a> {
    /// Relying party ID.
    pub rp: &'a str,
    /// Local verification must cover these exact bytes.
    pub json: &'a [u8],
    /// SHA-256 of the original JSON supplied in the CTAP request.
    pub hash: &'a [u8; 32],
    /// Optional user registration details.
    pub registration: Option<Registration<'a>>,
    /// Allowed credentials for assertions or excluded credentials for registration.
    pub credentials: Vec<&'a [u8]>,
    /// Requested timeout in milliseconds.
    pub timeout: u32,
    /// Platform or external authenticator selection.
    pub attachment: u32,
    /// Requested user verification policy.
    pub verification: u32,
    /// Remote cancellation identifier, never treated as a native pointer.
    pub cancellation: Option<[u8; 16]>,
}

/// Registration parameters for the local authenticator.
#[derive(Debug, PartialEq, Eq)]
pub struct Registration<'a> {
    /// User identifier.
    pub id: &'a [u8],
    /// Local prompt label.
    pub name: &'a str,
    /// Display name.
    pub display: &'a str,
    /// COSE algorithm IDs in server preference order.
    pub algorithms: Vec<i32>,
    /// Require a discoverable credential.
    pub resident: bool,
}

/// Decode one complete RPC including the nested CTAP request.
pub fn parse(data: &[u8]) -> Result<Command<'_>> {
    let outer = Value::parse(data)?;
    let get = |name| outer.get(Text(name)).ok_or(INVALID);
    let command = get("command")?.num()?;
    match command {
        8 => return Ok(Command::Version),
        6 => return Ok(Command::Available),
        7 => {
            return Ok(Command::Cancel(
                get("request")?.bytes()?.try_into().map_err(|_| INVALID)?,
            ));
        }
        5 => {}
        _ => return Ok(Command::Unsupported),
    }
    let (&kind, request) = get("request")?.bytes()?.split_first().ok_or(INVALID)?;
    if !matches!(kind, 1 | 2) {
        return Ok(Command::Unsupported);
    }
    let ctap = Value::parse(request)?;
    let item = |n| ctap.get(Int(n)).ok_or(INVALID);
    let params = get("webAuthNPara")?;
    if !matches!(params, Map(_)) {
        return Err(INVALID);
    }
    let number = |key| {
        params
            .get(Text(key))
            .map(Value::num)
            .transpose()
            .map(|n| n.unwrap_or(0))
    };
    let activation = number("attachment")?;
    let verification = number("userVerification")?;
    if activation > 2 || verification > 3 {
        return Ok(Command::Unsupported);
    }
    let registering = kind == 1;
    let rp = if registering {
        item(2)?.get(Text("id")).ok_or(INVALID)?.text()?
    } else {
        item(1)?.text()?
    };
    if rp.len() > 253
        || rp.split('.').any(|s| {
            s.is_empty()
                || s.len() > 63
                || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return Err(INVALID);
    }
    let hash = item(if registering { 1 } else { 2 })?
        .bytes()?
        .try_into()
        .map_err(|_| INVALID)?;
    let credentials = if let Some(values) = ctap.get(Int(if registering { 5 } else { 3 })) {
        let values = values.array()?;
        if values.is_empty() || values.len() > 128 {
            return Err(INVALID);
        }
        values
            .iter()
            .map(|v| {
                if v.get(Text("type")) != Some(&Text("public-key")) {
                    return Err(INVALID);
                }
                let id = v.get(Text("id")).ok_or(INVALID)?.bytes()?;
                if !(1..=4096).contains(&id.len()) {
                    return Err(INVALID);
                }
                Ok(id)
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let registration = if registering {
        let user = item(3)?;
        let id = user.get(Text("id")).ok_or(INVALID)?.bytes()?;
        if !(1..=64).contains(&id.len()) {
            return Err(INVALID);
        }
        let name = user.get(Text("name")).ok_or(INVALID)?.text()?;
        let algorithms = item(4)?
            .array()?
            .iter()
            .filter_map(|p| {
                if p.get(Text("type")) != Some(&Text("public-key")) {
                    return None;
                }
                let Int(n) = p.get(Text("alg"))? else {
                    return None;
                };
                i32::try_from(*n).ok()
            })
            .collect::<Vec<_>>();
        if algorithms.is_empty() || algorithms.len() > 64 {
            return Err(INVALID);
        }
        Some(Registration {
            id,
            name,
            display: user
                .get(Text("displayName"))
                .map(Value::text)
                .transpose()?
                .unwrap_or(name),
            algorithms,
            resident: params.get(Text("requireResident")) == Some(&Bool(true))
                || params.get(Text("preferResident")) == Some(&Bool(true))
                || ctap.get(Int(7)).and_then(|v| v.get(Text("rk"))) == Some(&Bool(true)),
        })
    } else {
        None
    };
    let cancellation = params
        .get(Text("cancellationId"))
        .map(|v| v.bytes()?.try_into().map_err(|_| INVALID))
        .transpose()?;
    Ok(Command::Authenticate(Operation {
        rp,
        json: get("clientDataJSON")?.bytes()?,
        hash,
        registration,
        credentials,
        timeout: outer
            .get(Text("timeout"))
            .map(Value::num)
            .transpose()?
            .unwrap_or(0),
        attachment: activation,
        verification,
        cancellation,
    }))
}

/// HRESULT-only reply.
pub fn status(code: i32) -> Vec<u8> {
    code.to_le_bytes().to_vec()
}
/// Successful availability or version reply.
pub fn number(n: u32) -> Vec<u8> {
    [0u32.to_le_bytes(), n.to_le_bytes()].concat()
}

fn response(body: Value<'_>) -> Vec<u8> {
    let mut operation = vec![0];
    body.encode(&mut operation);
    let mut msg = status(0);
    Map(vec![
        (Text("deviceInfo"), Map(vec![])),
        (Text("status"), Int(0)),
        (Text("response"), Bytes(&operation)),
    ])
    .encode(&mut msg);
    msg
}

/// Encode a signed assertion supplied by a local authenticator.
pub fn assertion(id: &[u8], data: &[u8], signature: &[u8], user: &[u8]) -> Vec<u8> {
    let mut fields = vec![
        (
            Int(1),
            Map(vec![
                (Text("id"), Bytes(id)),
                (Text("type"), Text("public-key")),
            ]),
        ),
        (Int(2), Bytes(data)),
        (Int(3), Bytes(signature)),
    ];
    if !user.is_empty() {
        fields.push((Int(4), Map(vec![(Text("id"), Bytes(user))])));
    }
    response(Map(fields))
}

/// Convert a WebAuthn attestation object to a CTAP MakeCredential response.
pub fn attestation(object: &[u8]) -> Result<Vec<u8>> {
    let Map(mut fields) = Value::parse(object)? else {
        return Err(INVALID);
    };
    let mut result = Vec::new();
    for (name, n) in [("fmt", 1), ("authData", 2), ("attStmt", 3)] {
        let index = fields
            .iter()
            .position(|(key, _)| *key == Text(name))
            .ok_or(INVALID)?;
        result.push((Int(n), fields.swap_remove(index).1));
    }
    Ok(response(Map(result)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn api_version_and_malformed_map() {
        assert_eq!(parse(b"\xa1\x67command\x08").unwrap(), Command::Version);
        assert_eq!(number(4), [0, 0, 0, 0, 4, 0, 0, 0]);
        for input in [
            b"\xa2\x67command\x08\x67command\x06".as_slice(),
            b"\xa1\x67command\x05",
            b"\xa1\x67command\x08\x00",
            b"\xbf\xff",
        ] {
            assert!(parse(input).is_err());
        }
    }
}

#[cfg(test)]
mod authenticators {
    use super::*;
    #[test]
    fn get_assertion_round_trip_keeps_the_rp_and_credential() {
        let mut ctap = vec![2];
        Map(vec![
            (Int(1), Text("login.example")),
            (Int(2), Bytes(&[1; 32])),
            (
                Int(3),
                Array(vec![Map(vec![
                    (Text("id"), Bytes(b"credential")),
                    (Text("type"), Text("public-key")),
                ])]),
            ),
        ])
        .encode(&mut ctap);
        let mut bytes = vec![];
        Map(vec![
            (Text("command"), Int(5)),
            (Text("request"), Bytes(&ctap)),
            (Text("clientDataJSON"), Bytes(b"{}")),
            (Text("webAuthNPara"), Map(vec![])),
        ])
        .encode(&mut bytes);
        let Command::Authenticate(request) = parse(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(request.rp, "login.example");
        assert_eq!(request.credentials, vec![b"credential"]);
        for n in 0..bytes.len() {
            assert!(parse(&bytes[..n]).is_err());
        }
        let signed = assertion(b"credential", b"data", b"signature", b"user");
        let message = Value::parse(&signed[4..]).unwrap();
        let body = message.get(Text("response")).unwrap().bytes().unwrap();
        assert_eq!(body[0], 0);
        assert_eq!(
            Value::parse(&body[1..])
                .unwrap()
                .get(Int(3))
                .unwrap()
                .bytes()
                .unwrap(),
            b"signature"
        );
    }
    #[test]
    fn make_credential_response_translates_attestation_fields() {
        let mut obj = vec![];
        Map(vec![
            (Text("fmt"), Text("none")),
            (Text("attStmt"), Map(vec![])),
            (Text("authData"), Bytes(&[2; 55])),
        ])
        .encode(&mut obj);
        let output = attestation(&obj).unwrap();
        let outer = Value::parse(&output[4..]).unwrap();
        let ctap = outer.get(Text("response")).unwrap().bytes().unwrap();
        let map = Value::parse(&ctap[1..]).unwrap();
        assert_eq!(map.get(Int(1)), Some(&Text("none")));
        assert_eq!(map.get(Int(2)), Some(&Bytes(&[2; 55])));
        assert_eq!(map.get(Int(3)), Some(&Map(vec![])));
    }
}
