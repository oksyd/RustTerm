use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub(super) struct EngineVersion {
    #[serde(rename = "ApiVersion")]
    api: String,
    #[serde(rename = "MinAPIVersion", default)]
    minimum_api: String,
}

impl EngineVersion {
    pub(super) fn negotiate(&self) -> Result<String> {
        let maximum = api(&self.api)?;
        let minimum = if self.minimum_api.is_empty() {
            (1, 24)
        } else {
            api(&self.minimum_api)?
        };
        let selected = maximum.min((1, 47));
        ensure!(
            selected >= (1, 41) && selected >= minimum,
            "incompatible Docker API"
        );
        Ok(format!("{}.{}", selected.0, selected.1))
    }
}

fn api(value: &str) -> Result<(u16, u16)> {
    let (major, minor) = value
        .split_once('.')
        .ok_or_else(|| anyhow::anyhow!("invalid Docker API version"))?;
    Ok((major.parse()?, minor.parse()?))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    id: String,
    #[serde(default, deserialize_with = "null_default")]
    names: Vec<String>,
    state: String,
    #[serde(default, deserialize_with = "null_default")]
    pub ports: Vec<Port>,
    #[serde(default, deserialize_with = "null_default")]
    pub labels: BTreeMap<String, String>,
}
impl Container {
    pub fn name(&self) -> &str {
        self.names
            .first()
            .map(|s| s.trim_start_matches('/'))
            .unwrap_or(&self.id)
    }
    pub fn project(&self) -> &str {
        self.labels
            .get("com.docker.compose.project")
            .map(String::as_str)
            .unwrap_or("")
    }
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Port {
    #[serde(rename = "IP")]
    pub ip: Option<String>,
    pub private_port: u16,
    pub public_port: Option<u16>,
    #[serde(rename = "Type")]
    pub kind: String,
}
fn null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}
