use crate::config::{Document, Edit};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const MAX: usize = 1024 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub request_id: String,
    pub command: Command,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Status { host: Option<String> },
    Plan(Change),
    Apply { plan: String },
    Block { host: String, fingerprint: String },
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Edit(Edit),
    Import(Document),
    Rollback(String),
}

pub fn error(code: &str, message: &str) -> Value {
    json!({"code":code,"message":message,"version":1})
}

pub async fn send(io: &mut (impl AsyncWriteExt + Unpin), message: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(message)?;
    ensure!(data.len() <= MAX, "message too large");
    io.write_u32(data.len() as u32).await?;
    io.write_all(&data).await?;
    Ok(())
}
pub async fn receive<T: DeserializeOwned>(io: &mut (impl AsyncReadExt + Unpin)) -> Result<T> {
    let len = io.read_u32().await? as usize;
    ensure!(len <= MAX, "message too large");
    let mut data = vec![0; len];
    io.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}
