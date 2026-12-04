//! What a product fills in about itself. The A2A wire types come from [`crate::a2a`].

/// One thing the agent can do, listed in its Agent Card.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub examples: Vec<String>,
}
