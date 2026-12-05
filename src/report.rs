//! `privsec.report/v1` envelope.

use chrono::{DateTime, Utc};
use serde::Serialize;

pub const SCHEMA: &str = "privsec.report/v1";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Informational,
    AttentionRecommended,
    ConfigurationIssue,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Observed,
    Unavailable,
    Unverified,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    pub source: String,
    pub observation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub id: String,
    pub check: String,
    pub title: String,
    pub severity: Severity,
    pub status: Status,
    pub confidence: Confidence,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remediation_hints: Vec<String>,
    pub related_tool: String,
}

impl Finding {
    pub fn new(
        id: impl Into<String>,
        check: &str,
        title: impl Into<String>,
        severity: Severity,
        status: Status,
        confidence: Confidence,
    ) -> Self {
        Self {
            id: id.into(),
            check: check.into(),
            title: title.into(),
            severity,
            status,
            confidence,
            evidence: vec![],
            limitation: None,
            remediation_hints: vec![],
            related_tool: "macrandom".into(),
        }
    }

    pub fn evidence(mut self, source: &str, observation: impl Into<String>) -> Self {
        self.evidence.push(Evidence {
            source: source.into(),
            observation: observation.into(),
        });
        self
    }

    pub fn limitation(mut self, l: impl Into<String>) -> Self {
        self.limitation = Some(l.into());
        self
    }

    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.remediation_hints.push(h.into());
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub state: String,
    pub duration_ms: u64,
    pub findings: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReportError {
    pub code: String,
    pub message: String,
}
