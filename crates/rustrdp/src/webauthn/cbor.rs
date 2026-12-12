//! Bounded, definite-length CBOR subset used in MS-RDPEWA and CTAP.
use super::{INVALID, Result};
use crate::wire::Reader;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Value<'a> {
    Int(i128),
    Bool(bool),
    Bytes(&'a [u8]),
    Text(&'a str),
    Array(Vec<Self>),
    Map(Vec<(Self, Self)>),
    Null,
}
impl<'a> Value<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > 1024 * 1024 {
            return Err(INVALID);
        }
        let mut reader = Reader::new(bytes);
        let value = Self::read(&mut reader, 0, &mut 4096)?;
        reader.finish()?;
        Ok(value)
    }
    fn read(reader: &mut Reader<'a>, depth: u8, budget: &mut usize) -> Result<Self> {
        if depth >= 12 || *budget == 0 {
            return Err(INVALID);
        }
        *budget -= 1;
        let head = reader.u8()?;
        let major = head >> 5;
        let len = match head & 31 {
            n @ 0..=23 => u64::from(n),
            24 => u64::from(reader.u8()?),
            25..=27 => {
                let bytes = 1usize << ((head & 31) - 24);
                reader
                    .take(bytes)?
                    .iter()
                    .fold(0u64, |v, &b| (v << 8) | u64::from(b))
            }
            _ => return Err(INVALID),
        };
        let size = || usize::try_from(len).map_err(|_| INVALID);
        Ok(match major {
            0 => Self::Int(i128::from(len)),
            1 => Self::Int(-1 - i128::from(len)),
            2 => Self::Bytes(reader.take(size()?)?),
            3 => Self::Text(std::str::from_utf8(reader.take(size()?)?).map_err(|_| INVALID)?),
            4 if len <= 256 => Self::Array(
                (0..len)
                    .map(|_| Self::read(reader, depth + 1, budget))
                    .collect::<Result<_>>()?,
            ),
            5 if len <= 128 => {
                let mut fields = Vec::new();
                for _ in 0..len {
                    let key = Self::read(reader, depth + 1, budget)?;
                    if !matches!(key, Self::Int(_) | Self::Text(_))
                        || fields.iter().any(|(k, _)| *k == key)
                    {
                        return Err(INVALID);
                    }
                    fields.push((key, Self::read(reader, depth + 1, budget)?));
                }
                Self::Map(fields)
            }
            7 if matches!(head, 244 | 245) => Self::Bool(head == 245),
            7 if head == 246 => Self::Null,
            _ => return Err(INVALID),
        })
    }
    pub(super) fn get(&self, key: Value<'_>) -> Option<&Self> {
        let Self::Map(fields) = self else {
            return None;
        };
        fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
    pub(super) fn text(&self) -> Result<&'a str> {
        match self {
            Self::Text(v) if !v.is_empty() && v.len() <= 1024 && !v.contains('\0') => Ok(v),
            _ => Err(INVALID),
        }
    }
    pub(super) fn bytes(&self) -> Result<&'a [u8]> {
        match self {
            Self::Bytes(v) => Ok(v),
            _ => Err(INVALID),
        }
    }
    pub(super) fn num(&self) -> Result<u32> {
        match self {
            Self::Int(v) => u32::try_from(*v).map_err(|_| INVALID),
            _ => Err(INVALID),
        }
    }
    pub(super) fn array(&self) -> Result<&[Self]> {
        if let Self::Array(values) = self {
            Ok(values)
        } else {
            Err(INVALID)
        }
    }
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Int(v) if *v >= 0 => prefix(out, 0, *v as u64),
            Self::Int(v) => prefix(out, 1, (-1 - *v) as u64),
            Self::Bool(v) => out.push(244 + u8::from(*v)),
            Self::Null => out.push(246),
            Self::Bytes(v) => {
                prefix(out, 2, v.len() as u64);
                out.extend(*v);
            }
            Self::Text(v) => {
                prefix(out, 3, v.len() as u64);
                out.extend(v.as_bytes());
            }
            Self::Array(entries) => {
                prefix(out, 4, entries.len() as u64);
                for v in entries {
                    v.encode(out);
                }
            }
            Self::Map(entries) => {
                prefix(out, 5, entries.len() as u64);
                for (k, v) in entries {
                    k.encode(out);
                    v.encode(out);
                }
            }
        }
    }
}
fn prefix(out: &mut Vec<u8>, major: u8, value: u64) {
    let tag = major << 5;
    if value <= 23 {
        out.push(tag | value as u8);
        return;
    }
    let n = match value {
        0..=255 => 0,
        256..=65535 => 1,
        65536..=0xffff_ffff => 2,
        _ => 3,
    };
    out.push(tag | (24 + n));
    out.extend(&value.to_be_bytes()[8 - (1 << n)..]);
}
