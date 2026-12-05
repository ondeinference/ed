//! Mirrors of the Python dataclasses, read by attribute, with conversions into the SDK's types.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use ed_a2a::types::AgentSkill;
use ed_a2a::{A2aOptions, A2aPeer};
use ed_acp::LlmEnv;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

#[derive(FromPyObject)]
pub struct PyLlmEnv {
    prefix: String,
    dir_name: String,
    default_model: String,
}

impl From<PyLlmEnv> for LlmEnv {
    /// `LlmEnv` borrows for `'static`: the strings live as long as the process, once per agent.
    fn from(env: PyLlmEnv) -> Self {
        Self {
            prefix: leak(env.prefix),
            dir_name: leak(env.dir_name),
            default_model: leak(env.default_model),
        }
    }
}

pub fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

#[derive(FromPyObject)]
pub struct PyAgentSkill {
    id: String,
    name: String,
    description: String,
    tags: Vec<String>,
    examples: Vec<String>,
}

impl From<PyAgentSkill> for AgentSkill {
    fn from(s: PyAgentSkill) -> Self {
        Self {
            id: s.id,
            name: s.name,
            description: s.description,
            tags: s.tags,
            examples: s.examples,
        }
    }
}

#[derive(FromPyObject)]
pub struct PyA2aPeer {
    name: String,
    card_url: String,
    token: Option<String>,
}

impl From<PyA2aPeer> for A2aPeer {
    fn from(p: PyA2aPeer) -> Self {
        Self {
            name: p.name,
            card_url: p.card_url,
            token: p.token,
        }
    }
}

/// `A2aOptions` without the reply hook, which crosses on its own.
#[derive(FromPyObject)]
pub struct PyA2aOptions {
    host: String,
    port: u16,
    public_url: Option<String>,
    description: Option<String>,
    skills: Vec<PyAgentSkill>,
    auto_approve: bool,
    workdir: Option<PathBuf>,
    bearer_token: Option<String>,
    turn_timeout: Option<f64>,
}

impl TryFrom<PyA2aOptions> for A2aOptions {
    type Error = PyErr;

    fn try_from(o: PyA2aOptions) -> PyResult<Self> {
        let ip: IpAddr = o
            .host
            .parse()
            .map_err(|_| PyValueError::new_err(format!("host {:?} is not an IP", o.host)))?;
        Ok(Self {
            bind: SocketAddr::new(ip, o.port),
            public_url: o.public_url,
            description: o.description,
            skills: o.skills.into_iter().map(Into::into).collect(),
            auto_approve: o.auto_approve,
            workdir: absolute(o.workdir)?,
            bearer_token: o.bearer_token,
            on_reply: None,
            turn_timeout: duration(o.turn_timeout)?,
        })
    }
}

/// The working directory of a session, which ACP requires to be absolute.
pub fn absolute(dir: Option<PathBuf>) -> PyResult<PathBuf> {
    let dir = dir.unwrap_or_else(|| PathBuf::from("."));
    Ok(std::path::absolute(dir)?)
}

pub fn duration(seconds: Option<f64>) -> PyResult<Option<Duration>> {
    seconds
        .map(Duration::try_from_secs_f64)
        .transpose()
        .map_err(|e| PyValueError::new_err(format!("bad timeout: {e}")))
}
