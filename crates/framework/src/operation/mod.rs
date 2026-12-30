use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{context::Context, error::FrameworkResult};

mod binding;
mod definition;

pub mod input;

pub use definition::OperationDef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationKind {
    Command,
    Query,
}

impl fmt::Display for OperationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Command => "command",
            Self::Query => "query",
        })
    }
}

#[derive(Debug, Clone)]
pub struct OperationInfo {
    pub id: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub hidden: bool,
    pub kind: OperationKind,
    pub is_public: bool,
}

impl OperationInfo {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            summary: None,
            description: None,
            tags: Vec::new(),
            deprecated: false,
            hidden: false,
            kind: OperationKind::Command,
            is_public: false,
        }
    }

    pub fn summary(mut self, value: impl Into<String>) -> Self {
        self.summary = Some(value.into());
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.description = Some(value.into());
        self
    }

    pub fn tag(mut self, value: impl Into<String>) -> Self {
        self.tags.push(value.into());
        self
    }

    pub fn deprecated(mut self, value: bool) -> Self {
        self.deprecated = value;
        self
    }

    pub fn hidden(mut self, value: bool) -> Self {
        self.hidden = value;
        self
    }
}

pub trait Operation: Send + Sync + 'static {
    type Input: Send + 'static;
    type Output: Send + 'static;
}

#[async_trait]
pub trait Handler<O>: Send + Sync + 'static
where
    O: Operation,
{
    async fn handle(&self, ctx: &Context, input: O::Input) -> FrameworkResult<O::Output>;
}
