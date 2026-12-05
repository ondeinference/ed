//! The Agent Card and the router: a2a-rs serves the protocol, this fills it in.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use a2a::{AgentCapabilities, AgentCard, AgentInterface};
use a2a_server::{
    agent_card::agent_card_router, jsonrpc::jsonrpc_router, DefaultRequestHandler,
    InMemoryTaskStore, StaticAgentCard, WELL_KNOWN_AGENT_CARD_PATH,
};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use ed_acp::Profile;

use crate::bridge::Bridge;
use crate::executor::EdExecutor;
use crate::reply::ReplyHook;
use crate::types::AgentSkill;

/// Where and how an agent is served.
#[derive(Clone)]
pub struct A2aOptions {
    pub bind: SocketAddr,
    /// The URL callers reach this server at, advertised in the card. Defaults to `bind`.
    pub public_url: Option<String>,
    pub description: Option<String>,
    pub skills: Vec<AgentSkill>,
    /// Approve tool calls without asking the caller: the same switch as `--yolo` over ACP.
    pub auto_approve: bool,
    /// The directory every session works in.
    pub workdir: PathBuf,
    /// When set, callers must send `Authorization: Bearer <token>`.
    pub bearer_token: Option<String>,
    /// Rewrites each finished turn before it is reported.
    pub on_reply: Option<Arc<dyn ReplyHook>>,
    /// Fail a turn that runs longer than this, including time spent waiting for approval.
    pub turn_timeout: Option<Duration>,
}

impl Default for A2aOptions {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 9999)),
            public_url: None,
            description: None,
            skills: Vec::new(),
            auto_approve: false,
            workdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            bearer_token: None,
            on_reply: None,
            turn_timeout: None,
        }
    }
}

/// Serve `profile` over A2A until the process stops.
pub async fn serve_http(profile: Arc<dyn Profile>, mut opts: A2aOptions) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(opts.bind)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind {}: {e}", opts.bind))?;
    let local = listener.local_addr()?;
    opts.public_url
        .get_or_insert_with(|| format!("http://{local}"));
    let app = router(profile, opts).await?;
    tracing::info!("A2A listening on {local}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The A2A routes, for a caller that owns the listener.
pub async fn router(profile: Arc<dyn Profile>, opts: A2aOptions) -> anyhow::Result<Router> {
    let card = card(profile.as_ref(), &opts);
    let bridge = Bridge::start(profile, opts.auto_approve, opts.workdir.clone())
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let handler = Arc::new(
        DefaultRequestHandler::new(
            EdExecutor::new(bridge, opts.on_reply.clone(), opts.turn_timeout),
            InMemoryTaskStore::new(),
        )
        .with_capabilities(card.capabilities.clone()),
    );
    let mut app =
        jsonrpc_router(handler).merge(agent_card_router(Arc::new(StaticAgentCard::new(card))));
    if let Some(token) = opts.bearer_token {
        let token: Arc<str> = token.into();
        app = app.layer(from_fn_with_state(token, require_token));
    }
    Ok(app)
}

fn card(profile: &dyn Profile, opts: &A2aOptions) -> AgentCard {
    let info = profile.info();
    let url = opts
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{}", opts.bind));
    let skills = if opts.skills.is_empty() {
        vec![AgentSkill {
            id: info.name.to_string(),
            name: info.display_name.to_string(),
            description: format!("Ask {} anything it has tools for.", info.display_name),
            tags: Vec::new(),
            examples: Vec::new(),
        }]
    } else {
        opts.skills.clone()
    };
    AgentCard {
        name: info.display_name.to_string(),
        description: opts
            .description
            .clone()
            .unwrap_or_else(|| format!("{} over A2A.", info.display_name)),
        version: info.version.to_string(),
        supported_interfaces: vec![AgentInterface::new(
            format!("{}/", url.trim_end_matches('/')),
            "JSONRPC",
        )],
        capabilities: AgentCapabilities {
            streaming: Some(true),
            push_notifications: Some(false),
            extensions: None,
            extended_agent_card: Some(false),
        },
        default_input_modes: vec!["text/plain".into()],
        default_output_modes: vec!["text/plain".into()],
        skills: skills
            .into_iter()
            .map(|s| a2a::AgentSkill {
                id: s.id,
                name: s.name,
                description: s.description,
                tags: s.tags,
                examples: (!s.examples.is_empty()).then_some(s.examples),
                input_modes: None,
                output_modes: None,
                security_requirements: None,
            })
            .collect(),
        provider: None,
        documentation_url: None,
        icon_url: None,
        security_schemes: None,
        security_requirements: None,
        signatures: None,
    }
}

/// The Agent Card stays public; everything else needs the token.
async fn require_token(State(token): State<Arc<str>>, req: Request, next: Next) -> Response {
    let public = req.uri().path() == WELL_KNOWN_AGENT_CARD_PATH;
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| t == token.as_ref());
    if !public && !given {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(req).await
}
