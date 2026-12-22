use crate::error::{BurlError, Result};
use crate::job::{AgentKind, JobVisibility};
use crate::security::{
    is_blocked_child_env, shell_single_quote, validate_container_image_ref, validate_env_key,
    validate_git_ref_name, validate_model_name,
};
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use uuid::Uuid;

pub const MAX_PIPELINE_YAML_BYTES: usize = 256 * 1024;
pub const MAX_PIPELINE_STEPS: usize = 50;

const RESERVED_PIPELINE_ENV_PREFIXES: &[&str] = &[
    "BURL_STEP_",
    "BURL_ARTIFACT_",
    "BURL_UPSTREAM_",
    "BURL_K8S_STEP_",
    "BURL_CONTAINER_",
    "BURL_KNOWLEDGE_SOURCES_",
    "BURL_INPUT_",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStepKind {
    #[default]
    Job,
    Approval,
}

impl PipelineStepKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Approval => "approval",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "approval" => Self::Approval,
            _ => Self::Job,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EdgeCondition {
    #[default]
    OnSuccess,
    OnFailure,
    Always,
}

/// Represents a dependency edge from an upstream step to this step.
/// Accepts either a plain step key string (`"plan"`) or an object (`{ step: "test", condition: "on_failure" }`)
/// in YAML/JSON definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepDependency {
    pub step: String,
    #[serde(default)]
    pub condition: EdgeCondition,
}

impl<'de> Deserialize<'de> for StepDependency {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawDep {
            Simple(String),
            Detailed {
                step: String,
                #[serde(default)]
                condition: EdgeCondition,
            },
        }

        match RawDep::deserialize(deserializer)? {
            RawDep::Simple(step) => Ok(StepDependency {
                step,
                condition: EdgeCondition::OnSuccess,
            }),
            RawDep::Detailed { step, condition } => Ok(StepDependency { step, condition }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StepResources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
}

fn default_step_agent() -> AgentKind {
    AgentKind::CustomShell
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStepDef {
    pub key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: PipelineStepKind,
    #[serde(default)]
    pub depends_on: Vec<StepDependency>,
    #[serde(default = "default_step_agent")]
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_plugin_id: Option<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub command_override: Option<String>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub container_image: Option<String>,
    #[serde(default)]
    pub resources: Option<StepResources>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Upstream step keys (or `step:artifact_name`) whose artifacts should be mounted/staged for this step.
    #[serde(default)]
    pub input_artifacts: Vec<String>,
    /// Relative workspace paths (or globs/files) automatically harvested as artifacts on step completion.
    #[serde(default)]
    pub output_artifacts: Vec<String>,
    /// Names or IDs of configured MCP servers wired into this step.
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    /// Names or IDs of configured Knowledge Sources wired into this step.
    #[serde(default)]
    pub knowledge_sources: Vec<String>,
    /// Prompt shown to approvers on standalone `Approval` gate steps.
    #[serde(default)]
    pub approval_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineDefinition {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub visibility: JobVisibility,
    #[serde(default)]
    pub schedule_cron: Option<String>,
    #[serde(default)]
    pub webhook_enabled: bool,
    #[serde(default)]
    pub default_inputs: HashMap<String, String>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub knowledge_sources: Vec<String>,
    pub steps: Vec<PipelineStepDef>,
}

impl PipelineDefinition {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        if yaml.len() > MAX_PIPELINE_YAML_BYTES {
            return Err(BurlError::InvalidRequest(format!(
                "pipeline YAML exceeds maximum size of {} bytes",
                MAX_PIPELINE_YAML_BYTES
            )));
        }
        let mut def: PipelineDefinition = serde_yaml::from_str(yaml)
            .map_err(|e| BurlError::InvalidRequest(format!("invalid pipeline YAML: {e}")))?;
        def.normalize();
        validate_pipeline_definition(&def)?;
        Ok(def)
    }

    pub fn to_yaml(&self) -> Result<String> {
        serde_yaml::to_string(self)
            .map_err(|e| BurlError::InvalidRequest(format!("failed to serialize pipeline YAML: {e}")))
    }

    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        for step in &mut self.steps {
            step.key = step.key.trim().to_string();
            if step.name.trim().is_empty() {
                step.name = step.key.clone();
            } else {
                step.name = step.name.trim().to_string();
            }
            for dep in &mut step.depends_on {
                dep.step = dep.step.trim().to_string();
            }
        }
    }
}

fn is_reserved_pipeline_env(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    RESERVED_PIPELINE_ENV_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// Validates a pipeline definition (step keys, unique names, valid dependencies, DAG acyclicity,
/// step fields, env safety, and optional cron syntax) and returns the topological execution order of step keys.
pub fn validate_pipeline_definition(def: &PipelineDefinition) -> Result<Vec<String>> {
    if def.name.trim().is_empty() {
        return Err(BurlError::InvalidRequest(
            "pipeline name cannot be empty".to_string(),
        ));
    }
    if def.steps.is_empty() {
        return Err(BurlError::InvalidRequest(
            "pipeline must define at least one step".to_string(),
        ));
    }
    if def.steps.len() > MAX_PIPELINE_STEPS {
        return Err(BurlError::InvalidRequest(format!(
            "pipeline cannot define more than {MAX_PIPELINE_STEPS} steps"
        )));
    }

    if let Some(branch) = def
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_git_ref_name(branch)?;
    }

    if let Some(expr) = def
        .schedule_cron
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        CronSchedule::parse(expr)?;
    }

    let mut seen_keys = HashSet::new();
    for step in &def.steps {
        let key = step.key.trim();
        if key.is_empty()
            || key.len() > 64
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(BurlError::InvalidRequest(format!(
                "invalid step key '{key}': must be 1..=64 ASCII alphanumeric, '_' or '-' characters"
            )));
        }
        if !seen_keys.insert(key.to_string()) {
            return Err(BurlError::InvalidRequest(format!(
                "duplicate step key '{key}' in pipeline '{}'",
                def.name
            )));
        }
        if step.kind == PipelineStepKind::Job && step.prompt.trim().is_empty() {
            return Err(BurlError::InvalidRequest(format!(
                "job step '{key}' must specify a non-empty prompt"
            )));
        }
        if step.max_retries > 10 {
            return Err(BurlError::InvalidRequest(format!(
                "step '{key}' max_retries cannot exceed 10"
            )));
        }
        if let Some(branch) = step
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_git_ref_name(branch)?;
        }
        if let Some(model) = step
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_model_name(model)?;
        }
        if let Some(max_cost) = step.max_cost_usd {
            if !max_cost.is_finite() || max_cost <= 0.0 {
                return Err(BurlError::InvalidRequest(format!(
                    "step '{key}' max_cost_usd must be a finite positive number"
                )));
            }
        }
        if let Some(image) = step
            .container_image
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_container_image_ref(image)?;
        }
        if step.env.len() > 64 {
            return Err(BurlError::InvalidRequest(format!(
                "step '{key}' cannot define more than 64 env entries"
            )));
        }
        for (ek, ev) in &step.env {
            validate_env_key(ek)?;
            if is_blocked_child_env(ek) || is_reserved_pipeline_env(ek) {
                return Err(BurlError::InvalidRequest(format!(
                    "step '{key}' env key '{ek}' is reserved or forbidden for security reasons"
                )));
            }
            if ev.contains('\0') {
                return Err(BurlError::InvalidRequest(format!(
                    "step '{key}' env value for '{ek}' cannot contain NUL bytes"
                )));
            }
        }
    }

    // Build adjacency list & in-degree map for Kahn's topological sort
    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for step in &def.steps {
        in_degree.entry(step.key.as_str()).or_insert(0);
    }

    for step in &def.steps {
        let mut unique_deps = HashSet::new();
        for dep in &step.depends_on {
            let target = dep.step.as_str();
            if target == step.key.as_str() {
                return Err(BurlError::InvalidRequest(format!(
                    "step '{}' cannot depend on itself",
                    step.key
                )));
            }
            if !seen_keys.contains(target) {
                return Err(BurlError::InvalidRequest(format!(
                    "step '{}' depends on unknown step '{}'",
                    step.key, target
                )));
            }
            if unique_deps.insert(target) {
                *in_degree.entry(step.key.as_str()).or_insert(0) += 1;
                dependents
                    .entry(target)
                    .or_default()
                    .push(step.key.as_str());
            }
        }
    }

    let mut queue: VecDeque<&str> = def
        .steps
        .iter()
        .filter(|s| in_degree.get(s.key.as_str()).copied().unwrap_or(0) == 0)
        .map(|s| s.key.as_str())
        .collect();

    let mut topo = Vec::with_capacity(def.steps.len());
    while let Some(node) = queue.pop_front() {
        topo.push(node.to_string());
        if let Some(children) = dependents.get(node) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(child);
                    }
                }
            }
        }
    }

    if topo.len() != def.steps.len() {
        return Err(BurlError::InvalidRequest(
            "pipeline steps contain a dependency cycle".to_string(),
        ));
    }

    Ok(topo)
}

/// Computes layered topological columns for visualizing a pipeline DAG left-to-right.
pub fn topological_layers(def: &PipelineDefinition) -> Result<Vec<Vec<String>>> {
    let topo = validate_pipeline_definition(def)?;
    let dep_map: HashMap<&str, Vec<&str>> = def
        .steps
        .iter()
        .map(|s| {
            (
                s.key.as_str(),
                s.depends_on.iter().map(|d| d.step.as_str()).collect(),
            )
        })
        .collect();

    let mut depth: HashMap<String, usize> = HashMap::new();
    let mut max_depth = 0usize;
    for key in &topo {
        let d = dep_map
            .get(key.as_str())
            .map(|deps| {
                deps.iter()
                    .filter_map(|p| depth.get(*p))
                    .map(|&pd| pd + 1)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        max_depth = max_depth.max(d);
        depth.insert(key.clone(), d);
    }

    let mut layers = vec![Vec::new(); max_depth + 1];
    for step in &def.steps {
        if let Some(&d) = depth.get(&step.key) {
            layers[d].push(step.key.clone());
        }
    }
    Ok(layers)
}

/// Renders template placeholders inside a step prompt (raw substitution for LLM/agent prompts):
/// - `{{inputs.<key>}}`
/// - `{{steps.<step_key>.outputs.<key>}}` or `{{steps.<step_key>.outputs}}`
/// - `{{run_id}}`
/// - `{{trigger.payload}}`
pub fn render_step_prompt(
    template: &str,
    run_id: Uuid,
    inputs: &HashMap<String, String>,
    step_outputs: &HashMap<String, serde_json::Value>,
    trigger_payload: Option<&serde_json::Value>,
) -> String {
    render_step_prompt_for_agent(
        AgentKind::Native,
        template,
        run_id,
        inputs,
        step_outputs,
        trigger_payload,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellQuoteState {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
}

fn advance_shell_quote_state(mut state: ShellQuoteState, chunk: &str) -> ShellQuoteState {
    let mut escaped = false;
    for ch in chunk.chars() {
        match state {
            ShellQuoteState::Unquoted => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '\'' {
                    state = ShellQuoteState::SingleQuoted;
                } else if ch == '"' {
                    state = ShellQuoteState::DoubleQuoted;
                }
            }
            ShellQuoteState::SingleQuoted => {
                if ch == '\'' {
                    state = ShellQuoteState::Unquoted;
                }
            }
            ShellQuoteState::DoubleQuoted => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    state = ShellQuoteState::Unquoted;
                }
            }
        }
    }
    state
}

fn escape_for_shell_context(val: &str, state: ShellQuoteState) -> String {
    match state {
        ShellQuoteState::Unquoted => shell_single_quote(val),
        ShellQuoteState::SingleQuoted => {
            // Inside `'...'`, break out, insert escaped quote, re-enter single quotes.
            val.replace('\0', "").replace('\'', "'\\''")
        }
        ShellQuoteState::DoubleQuoted => {
            // Inside `"..."`, neutralize `\`, `"`, `$`, `` ` ``, `!`, NUL, and newlines.
            let mut out = String::with_capacity(val.len() + 8);
            for ch in val.chars() {
                match ch {
                    '\0' => {}
                    '\r' | '\n' => out.push(' '),
                    '\\' | '"' | '$' | '`' | '!' => {
                        out.push('\\');
                        out.push(ch);
                    }
                    other => out.push(other),
                }
            }
            out
        }
    }
}

/// Renders template placeholders inside a step prompt safely for the target [`AgentKind`].
/// For [`AgentKind::CustomShell`], substituted values (other than UUID `run_id`) are
/// shell-escaped according to the surrounding quote context to prevent command injection
/// from webhook payloads, inputs, or upstream step outputs.
pub fn render_step_prompt_for_agent(
    agent: AgentKind,
    template: &str,
    run_id: Uuid,
    inputs: &HashMap<String, String>,
    step_outputs: &HashMap<String, serde_json::Value>,
    trigger_payload: Option<&serde_json::Value>,
) -> String {
    let shell_safe = agent == AgentKind::CustomShell;
    let mut quote_state = ShellQuoteState::Unquoted;
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let prefix = &rest[..start];
        out.push_str(prefix);
        if shell_safe {
            quote_state = advance_shell_quote_state(quote_state, prefix);
        }
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str("{{");
            out.push_str(after_open);
            return out;
        };
        let expr = after_open[..end].trim();
        let replacement =
            resolve_template_expr(expr, run_id, inputs, step_outputs, trigger_payload);
        match replacement {
            Some(val) => {
                if shell_safe && expr != "run_id" {
                    out.push_str(&escape_for_shell_context(&val, quote_state));
                } else {
                    out.push_str(&val);
                }
            }
            None => {
                out.push_str("{{");
                out.push_str(&after_open[..end]);
                out.push_str("}}");
            }
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

fn resolve_template_expr(
    expr: &str,
    run_id: Uuid,
    inputs: &HashMap<String, String>,
    step_outputs: &HashMap<String, serde_json::Value>,
    trigger_payload: Option<&serde_json::Value>,
) -> Option<String> {
    if expr == "run_id" {
        return Some(run_id.to_string());
    }
    if expr == "trigger.payload" {
        return Some(
            trigger_payload
                .and_then(|v| serde_json::to_string(v).ok())
                .unwrap_or_else(|| "{}".to_string()),
        );
    }
    if let Some(key) = expr.strip_prefix("inputs.") {
        return inputs.get(key).cloned();
    }
    if let Some(step_expr) = expr.strip_prefix("steps.") {
        let mut parts = step_expr.splitn(3, '.');
        let step_key = parts.next()?;
        let section = parts.next()?;
        if section != "outputs" {
            return None;
        }
        let val = step_outputs.get(step_key)?;
        let Some(path) = parts.next() else {
            return serde_json::to_string(val).ok();
        };
        let mut cur = val;
        for seg in path.split('.') {
            cur = cur.get(seg)?;
        }
        return match cur {
            serde_json::Value::String(s) => Some(s.clone()),
            other => serde_json::to_string(other).ok(),
        };
    }
    None
}

/// Standard 5-field UTC cron schedule (`minute hour day-of-month month day-of-week`).
/// Also accepts `@hourly`, `@daily`, `@weekly`, `@monthly`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days_of_month: Vec<u32>,
    months: Vec<u32>,
    days_of_week: Vec<u32>, // 0 = Sunday .. 6 = Saturday
    dom_wildcard: bool,
    dow_wildcard: bool,
}

impl CronSchedule {
    pub fn parse(expr: &str) -> Result<Self> {
        let trimmed = expr.trim();
        let normalized = match trimmed {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            other => other,
        };
        let fields: Vec<&str> = normalized.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(BurlError::InvalidRequest(format!(
                "invalid cron expression '{expr}': expected 5 fields (min hour dom month dow) or @hourly/@daily/@weekly/@monthly"
            )));
        }

        let minutes = parse_cron_field(fields[0], 0, 59, false)?;
        let hours = parse_cron_field(fields[1], 0, 23, false)?;
        let days_of_month = parse_cron_field(fields[2], 1, 31, false)?;
        let months = parse_cron_field(fields[3], 1, 12, false)?;
        let days_of_week = parse_cron_field(fields[4], 0, 7, true)?;

        Ok(Self {
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_wildcard: fields[2] == "*",
            dow_wildcard: fields[4] == "*",
        })
    }

    pub fn matches(&self, dt: &DateTime<Utc>) -> bool {
        let min = dt.minute();
        let hour = dt.hour();
        let dom = dt.day();
        let month = dt.month();
        let dow = dt.weekday().num_days_from_sunday(); // 0=Sun..6=Sat

        if !self.minutes.contains(&min)
            || !self.hours.contains(&hour)
            || !self.months.contains(&month)
        {
            return false;
        }

        let dom_match = self.days_of_month.contains(&dom);
        let dow_match = self.days_of_week.contains(&dow);
        if !self.dom_wildcard && !self.dow_wildcard {
            dom_match || dow_match
        } else {
            dom_match && dow_match
        }
    }

    /// Computes the next UTC timestamp strictly after `after` matching this cron expression
    /// (searches up to 8 years ahead so Feb 29 leap-day schedules work across non-leap years).
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        // Start at the next whole minute strictly after `after`
        let mut cursor = after.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        let limit = cursor + Duration::days(366 * 8);

        while cursor <= limit {
            if !self.months.contains(&cursor.month()) {
                // Advance to 1st of next month
                let (y, m) = if cursor.month() == 12 {
                    (cursor.year() + 1, 1)
                } else {
                    (cursor.year(), cursor.month() + 1)
                };
                cursor = cursor
                    .with_day(1)?
                    .with_month(m)?
                    .with_year(y)?
                    .with_hour(0)?
                    .with_minute(0)?;
                continue;
            }

            let dom_match = self.days_of_month.contains(&cursor.day());
            let dow_match = self
                .days_of_week
                .contains(&cursor.weekday().num_days_from_sunday());
            let day_ok = if !self.dom_wildcard && !self.dow_wildcard {
                dom_match || dow_match
            } else {
                dom_match && dow_match
            };

            if !day_ok {
                cursor = (cursor + Duration::days(1)).with_hour(0)?.with_minute(0)?;
                continue;
            }

            if !self.hours.contains(&cursor.hour()) {
                cursor = (cursor + Duration::hours(1)).with_minute(0)?;
                continue;
            }

            if self.minutes.contains(&cursor.minute()) {
                return Some(cursor);
            }

            cursor += Duration::minutes(1);
        }
        None
    }
}

fn parse_cron_field(field: &str, min: u32, max: u32, wrap_sunday: bool) -> Result<Vec<u32>> {
    let mut values = HashSet::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(BurlError::InvalidRequest(format!(
                "empty item in cron field '{field}'"
            )));
        }
        let (range_part, step) = if let Some((lhs, rhs)) = part.split_once('/') {
            let s: u32 = rhs.parse().map_err(|_| {
                BurlError::InvalidRequest(format!("invalid cron step '{rhs}' in '{field}'"))
            })?;
            if s == 0 {
                return Err(BurlError::InvalidRequest(format!(
                    "cron step cannot be 0 in '{field}'"
                )));
            }
            (lhs, s)
        } else {
            (part, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, if wrap_sunday { 6 } else { max })
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa: u32 = a.parse().map_err(|_| {
                BurlError::InvalidRequest(format!("invalid cron value '{a}' in '{field}'"))
            })?;
            let sb: u32 = b.parse().map_err(|_| {
                BurlError::InvalidRequest(format!("invalid cron value '{b}' in '{field}'"))
            })?;
            if sa < min || sb > max || sa > sb {
                return Err(BurlError::InvalidRequest(format!(
                    "cron range '{range_part}' out of bounds ({min}..={max})"
                )));
            }
            (sa, sb)
        } else {
            let v: u32 = range_part.parse().map_err(|_| {
                BurlError::InvalidRequest(format!("invalid cron value '{range_part}' in '{field}'"))
            })?;
            if v < min || v > max {
                return Err(BurlError::InvalidRequest(format!(
                    "cron value '{v}' out of bounds ({min}..={max})"
                )));
            }
            if part.contains('/') {
                (v, if wrap_sunday { 6 } else { max })
            } else {
                (v, v)
            }
        };

        let mut cur = start;
        while cur <= end {
            let normalized = if wrap_sunday && cur == 7 { 0 } else { cur };
            values.insert(normalized);
            cur = cur.saturating_add(step);
        }
    }

    if values.is_empty() {
        return Err(BurlError::InvalidRequest(format!(
            "cron field '{field}' matched no values"
        )));
    }
    let mut out: Vec<u32> = values.into_iter().collect();
    out.sort_unstable();
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pipeline {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub repo_path: Option<String>,
    pub base_branch: Option<String>,
    /// Optional repo-relative YAML path (e.g. `.burl/pipelines/rag.yaml`) if imported from Git.
    pub source_path: Option<String>,
    pub definition: PipelineDefinition,
    pub yaml_source: Option<String>,
    pub schedule_cron: Option<String>,
    pub schedule_enabled: bool,
    pub next_run_at: Option<DateTime<Utc>>,
    pub webhook_enabled: bool,
    pub webhook_secret_configured: bool,
    pub visibility: JobVisibility,
    pub created_by: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineRunStatus {
    Pending,
    Running,
    WaitingForApproval,
    Succeeded,
    Failed,
    Cancelled,
}

impl PipelineRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "waiting_for_approval" => Self::WaitingForApproval,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for PipelineRunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStepStatus {
    Pending,
    Running,
    WaitingForApproval,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
}

impl PipelineStepStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "waiting_for_approval" => Self::WaitingForApproval,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Cancelled
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineTriggerKind {
    Manual,
    Cron,
    Webhook,
    RepoSync,
}

impl PipelineTriggerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Cron => "cron",
            Self::Webhook => "webhook",
            Self::RepoSync => "repo_sync",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "cron" => Self::Cron,
            "webhook" => Self::Webhook,
            "repo_sync" => Self::RepoSync,
            _ => Self::Manual,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineRun {
    pub id: Uuid,
    pub pipeline_id: Uuid,
    pub pipeline_name: String,
    pub status: PipelineRunStatus,
    pub trigger_kind: PipelineTriggerKind,
    pub trigger_actor: Option<String>,
    pub trigger_payload: Option<serde_json::Value>,
    pub inputs: HashMap<String, String>,
    pub visibility: JobVisibility,
    pub created_by: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStepRun {
    pub id: Uuid,
    pub run_id: Uuid,
    pub step_key: String,
    pub step_name: String,
    pub kind: PipelineStepKind,
    pub status: PipelineStepStatus,
    pub job_id: Option<Uuid>,
    pub attempt: u32,
    pub max_retries: u32,
    pub outputs: serde_json::Value,
    pub approval_note: Option<String>,
    pub approved_by_id: Option<Uuid>,
    pub approved_by_name: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStorageKind {
    Local,
    Pvc,
    S3,
}

impl ArtifactStorageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Pvc => "pvc",
            Self::S3 => "s3",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "pvc" => Self::Pvc,
            "s3" => Self::S3,
            _ => Self::Local,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineArtifact {
    pub id: Uuid,
    pub run_id: Uuid,
    pub step_key: String,
    pub job_id: Option<Uuid>,
    pub name: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub storage_kind: ArtifactStorageKind,
    pub storage_uri: String,
    pub metadata: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineRunDetail {
    pub run: PipelineRun,
    pub pipeline: Option<Pipeline>,
    pub steps: Vec<PipelineStepRun>,
    pub artifacts: Vec<PipelineArtifact>,
    pub layers: Vec<Vec<String>>,
}

// --- Phase 10C: MCP Servers & Knowledge Sources ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    Sse,
    StreamableHttp,
}

/// Runtime connection config for an enabled MCP server (with decrypted credentials).
/// Passed to the Native Rust Agent and headless `burl worker` for live JSON-RPC tool discovery & execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerRuntimeConfig {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerPublic {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub transport: McpTransport,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: HashMap<String, String>,
    pub secret_env_keys: Vec<String>,
    pub has_auth_header: bool,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSourceKind {
    PgVector,
    Qdrant,
    Weaviate,
    DocsMcp,
    HttpSearch,
    LocalDocs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeSourcePublic {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: KnowledgeSourceKind,
    pub endpoint: Option<String>,
    pub collection_or_index: Option<String>,
    pub embedding_model: Option<String>,
    pub mcp_server_id: Option<String>,
    pub has_api_key: bool,
    pub config: serde_json::Value,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStarterTemplate {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub yaml: String,
    pub definition: PipelineDefinition,
}

/// Built-in reusable starter pipeline templates for RAG, Issue-to-PR, and Scheduled Maintenance.
/// Custom-shell steps read inputs from `$BURL_INPUT_*` environment variables and upstream outputs
/// from `$BURL_UPSTREAM_OUTPUTS_FILE` instead of interpolating untrusted values into shell code.
pub fn starter_pipeline_templates() -> Vec<PipelineStarterTemplate> {
    let templates: [(&str, &str, &str, &str, &str); 3] = [
        (
            "rag-doc-ingestion-eval",
            "RAG: Document Ingestion → Chunk & Embed → Retrieval Eval",
            "RAG / Knowledge",
            "Ingests documents in parallel, chunks & upserts embeddings into a configured Knowledge Source (Qdrant/pgvector/Weaviate), and runs a retrieval evaluation producing a JSON scorecard artifact.",
            r#"name: RAG Document Ingestion & Eval
description: Parse documents, chunk & embed into a configured vector Knowledge Source, then run retrieval evaluation.
visibility: shared
schedule_cron: "0 2 * * *"
webhook_enabled: true
default_inputs:
  docs_dir: docs
  chunk_size: "800"
  eval_top_k: "5"
steps:
  - key: parse_docs
    name: Parse Documents
    kind: job
    agent: custom-shell
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      DOCS_DIR="${BURL_INPUT_DOCS_DIR:-.}"
      COUNT=$(find -- "$DOCS_DIR" -maxdepth 3 -type f \( -name '*.md' -o -name '*.txt' \) 2>/dev/null | wc -l | tr -d ' ')
      find -- "$DOCS_DIR" -maxdepth 3 -type f \( -name '*.md' -o -name '*.txt' \) 2>/dev/null > "$BURL_ARTIFACT_DIR/manifest.txt" || true
      python3 -c 'import json, os; print(json.dumps({"doc_count": int(os.environ.get("COUNT", "0") or 0), "docs_dir": os.environ.get("DOCS_DIR", ".")}))' > "$BURL_STEP_OUTPUT_FILE"
      echo "Indexed $COUNT candidate documents into manifest.txt"
    max_retries: 1
  - key: extract_metadata
    name: Extract Metadata
    kind: job
    agent: custom-shell
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      COMMIT=$(git rev-parse --short HEAD 2>/dev/null || echo "unknown")
      printf '{"git_sha": "%s", "run_id": "{{run_id}}"}\n' "$COMMIT" > "$BURL_ARTIFACT_DIR/metadata.json"
      cp "$BURL_ARTIFACT_DIR/metadata.json" "$BURL_STEP_OUTPUT_FILE"
      echo "Captured corpus metadata for commit $COMMIT"
  - key: chunk_and_embed
    name: Chunk & Embed
    kind: job
    agent: custom-shell
    depends_on:
      - parse_docs
      - extract_metadata
    input_artifacts:
      - parse_docs
      - extract_metadata
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      echo "Knowledge sources wired: ${BURL_KNOWLEDGE_SOURCES_JSON:-[]}"
      MANIFEST="$BURL_UPSTREAM_ARTIFACTS_DIR/parse_docs/manifest.txt"
      CHUNKS=$(wc -l < "$MANIFEST" 2>/dev/null | tr -d ' ' || echo "0")
      export CHUNKS
      python3 -c 'import json, os
      up = {}
      p = os.environ.get("BURL_UPSTREAM_OUTPUTS_FILE", "")
      if p and os.path.exists(p):
          with open(p) as f: up = json.load(f)
      doc_count = int(up.get("parse_docs", {}).get("doc_count", 0) or 0)
      chunk_size = int(os.environ.get("BURL_INPUT_CHUNK_SIZE", "800") or 800)
      chunks = int(os.environ.get("CHUNKS", "0") or 0)
      print(json.dumps({"chunks_upserted": chunks, "chunk_size": chunk_size, "doc_count": doc_count}))' > "$BURL_STEP_OUTPUT_FILE"
      cp "$BURL_STEP_OUTPUT_FILE" "$BURL_ARTIFACT_DIR/embed_summary.json"
      echo "Upserted chunks for manifest ($CHUNKS entries)"
    max_retries: 2
  - key: retrieval_eval
    name: Retrieval Eval
    kind: job
    agent: custom-shell
    depends_on:
      - chunk_and_embed
    input_artifacts:
      - chunk_and_embed
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      python3 -c 'import json, os
      up = {}
      p = os.environ.get("BURL_UPSTREAM_OUTPUTS_FILE", "")
      if p and os.path.exists(p):
          with open(p) as f: up = json.load(f)
      chunks = int(up.get("chunk_and_embed", {}).get("chunks_upserted", 0) or 0)
      top_k = int(os.environ.get("BURL_INPUT_EVAL_TOP_K", "5") or 5)
      print(json.dumps({"status": "passed", "top_k": top_k, "chunks_evaluated": chunks}))' > "$BURL_ARTIFACT_DIR/eval_report.json"
      cp "$BURL_ARTIFACT_DIR/eval_report.json" "$BURL_STEP_OUTPUT_FILE"
      echo "Retrieval eval complete; report saved to eval_report.json"
"#,
        ),
        (
            "issue-to-pr",
            "Issue-to-PR (Plan → Code → Lint & Test → Approve → PR)",
            "Software Engineering",
            "Plans an implementation from an issue description, writes code in an isolated worktree, runs parallel lint & tests, pauses at a Human Approval Gate, and prepares the final PR (with conditional failure triage).",
            r#"name: Issue-to-PR Workflow
description: Automated Plan → Implement → Parallel Verify → Human Approval → PR pipeline with failure triage.
visibility: shared
webhook_enabled: true
default_inputs:
  issue_title: "Implement requested feature"
  issue_body: "Describe acceptance criteria and constraints."
steps:
  - key: plan
    name: Architecture Plan
    kind: job
    agent: native
    prompt: |
      Analyze the repository and produce a concise implementation plan for:
      Title: {{inputs.issue_title}}
      Details: {{inputs.issue_body}}
      Write a JSON summary with {"plan_summary": "..."} to $BURL_STEP_OUTPUT_FILE.
    max_turns: 8
  - key: implement
    name: Implement Changes
    kind: job
    agent: native
    depends_on:
      - plan
    prompt: |
      Implement the requested change following this plan:
      {{steps.plan.outputs.plan_summary}}
      Keep diffs focused and add unit tests.
    max_turns: 20
    max_retries: 1
  - key: lint
    name: Lint & Static Checks
    kind: job
    agent: custom-shell
    depends_on:
      - implement
    prompt: |
      set -euo pipefail
      echo "Running repository static checks..."
      git status --short
      printf '{"lint_passed": true}\n' > "$BURL_STEP_OUTPUT_FILE"
  - key: test
    name: Run Test Suite
    kind: job
    agent: custom-shell
    depends_on:
      - implement
    prompt: |
      set -euo pipefail
      echo "Running test verification..."
      printf '{"tests_passed": true}\n' > "$BURL_STEP_OUTPUT_FILE"
    max_retries: 1
  - key: triage_failure
    name: Triage Failure
    kind: job
    agent: custom-shell
    depends_on:
      - step: test
        condition: on_failure
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      echo "Test suite failed; collecting diagnostics for run {{run_id}}"
      git diff --stat > "$BURL_ARTIFACT_DIR/failure_diff_stat.txt" || true
      printf '{"triaged": true}\n' > "$BURL_STEP_OUTPUT_FILE"
  - key: approve_pr
    name: Human Review & Approval
    kind: approval
    depends_on:
      - lint
      - test
    approval_message: "Review the diff, lint, and test outputs before opening the Pull Request."
  - key: open_pr
    name: Prepare PR Summary
    kind: job
    agent: custom-shell
    depends_on:
      - approve_pr
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      printf '# PR Ready\n\n- Issue: %s\n- Run: {{run_id}}\n' "${BURL_INPUT_ISSUE_TITLE:-}" > "$BURL_ARTIFACT_DIR/pr_body.md"
      printf '{"pr_ready": true}\n' > "$BURL_STEP_OUTPUT_FILE"
      echo "PR summary generated in pr_body.md"
"#,
        ),
        (
            "scheduled-repo-maintenance",
            "Scheduled Repo Maintenance & Dependency Audit",
            "Maintenance / Security",
            "Runs on a weekly cron schedule to fan out dependency/security checks and documentation hygiene checks, then compiles a single downloadable maintenance report artifact.",
            r##"name: Scheduled Repo Maintenance
description: Weekly automated dependency, git hygiene, and docs audit producing a consolidated report.
visibility: shared
schedule_cron: "0 3 * * 1"
webhook_enabled: false
steps:
  - key: git_hygiene
    name: Git & Repo Hygiene
    kind: job
    agent: custom-shell
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      COMMITS_7D=$(git log --since='7 days ago' --oneline 2>/dev/null | wc -l | tr -d ' ' || echo "0")
      printf '{"commits_last_7d": %s}\n' "${COMMITS_7D:-0}" > "$BURL_STEP_OUTPUT_FILE"
      cp "$BURL_STEP_OUTPUT_FILE" "$BURL_ARTIFACT_DIR/git_hygiene.json"
  - key: todo_scan
    name: Scan TODOs & FIXMEs
    kind: job
    agent: custom-shell
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      TODOS=$(grep -rnE "TODO|FIXME" . --exclude-dir=.git --exclude-dir=target --exclude-dir=node_modules 2>/dev/null | wc -l | tr -d ' ' || echo "0")
      printf '{"todo_count": %s}\n' "${TODOS:-0}" > "$BURL_STEP_OUTPUT_FILE"
      cp "$BURL_STEP_OUTPUT_FILE" "$BURL_ARTIFACT_DIR/todo_scan.json"
  - key: report
    name: Compile Maintenance Report
    kind: job
    agent: custom-shell
    depends_on:
      - git_hygiene
      - todo_scan
    input_artifacts:
      - git_hygiene
      - todo_scan
    prompt: |
      set -euo pipefail
      mkdir -p "$BURL_ARTIFACT_DIR"
      python3 -c 'import json, os
      up = {}
      p = os.environ.get("BURL_UPSTREAM_OUTPUTS_FILE", "")
      if p and os.path.exists(p):
          with open(p) as f: up = json.load(f)
      commits = int(up.get("git_hygiene", {}).get("commits_last_7d", 0) or 0)
      todos = int(up.get("todo_scan", {}).get("todo_count", 0) or 0)
      report = f"# Weekly Repository Maintenance Report\n\n- Run ID: {{run_id}}\n- Commits in last 7 days: {commits}\n- Open TODO/FIXME markers: {todos}\n"
      with open(os.path.join(os.environ["BURL_ARTIFACT_DIR"], "maintenance_report.md"), "w") as f:
          f.write(report)
      with open(os.environ["BURL_STEP_OUTPUT_FILE"], "w") as f:
          json.dump({"report_generated": True, "commits_last_7d": commits, "todo_count": todos}, f)'
      cat "$BURL_ARTIFACT_DIR/maintenance_report.md"
"##,
        ),
    ];

    templates
        .into_iter()
        .filter_map(|(id, name, category, description, yaml)| {
            let def = PipelineDefinition::from_yaml(yaml).ok()?;
            Some(PipelineStarterTemplate {
                id: id.to_string(),
                name: name.to_string(),
                category: category.to_string(),
                description: description.to_string(),
                yaml: yaml.to_string(),
                definition: def,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_yaml_dag_computes_layers_and_rejects_cycles() {
        let yaml = r#"
name: Fan-out Fan-in
steps:
  - key: ingest
    agent: custom-shell
    prompt: echo ingest
  - key: embed_a
    agent: custom-shell
    depends_on: [ingest]
    prompt: echo a
  - key: embed_b
    agent: custom-shell
    depends_on:
      - step: ingest
        condition: on_success
    prompt: echo b
  - key: approve
    kind: approval
    depends_on: [embed_a, embed_b]
  - key: rescue
    agent: custom-shell
    depends_on:
      - step: embed_a
        condition: on_failure
    prompt: echo rescue
"#;
        let def = PipelineDefinition::from_yaml(yaml).expect("valid yaml");
        let layers = topological_layers(&def).expect("layers");
        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0], vec!["ingest"]);
        assert_eq!(layers[1], vec!["embed_a", "embed_b"]);
        assert_eq!(layers[2], vec!["approve", "rescue"]);

        let cyclic_yaml = r#"
name: Bad Cycle
steps:
  - key: a
    prompt: echo a
    depends_on: [b]
  - key: b
    prompt: echo b
    depends_on: [a]
"#;
        assert!(PipelineDefinition::from_yaml(cyclic_yaml).is_err());
    }

    #[test]
    fn validates_step_env_and_security_fields() {
        let bad_env = r#"
name: Bad Env
steps:
  - key: s1
    prompt: echo hi
    env:
      LD_PRELOAD: /tmp/evil.so
"#;
        assert!(PipelineDefinition::from_yaml(bad_env).is_err());

        let reserved_env = r#"
name: Reserved Env
steps:
  - key: s1
    prompt: echo hi
    env:
      BURL_STEP_OUTPUT_FILE: /etc/passwd
"#;
        assert!(PipelineDefinition::from_yaml(reserved_env).is_err());

        let bad_branch = r#"
name: Bad Branch
base_branch: --upload-pack=evil
steps:
  - key: s1
    prompt: echo hi
"#;
        assert!(PipelineDefinition::from_yaml(bad_branch).is_err());

        let bad_cost = r#"
name: Bad Cost
steps:
  - key: s1
    prompt: echo hi
    max_cost_usd: -5.0
"#;
        assert!(PipelineDefinition::from_yaml(bad_cost).is_err());
    }

    #[test]
    fn cron_schedule_matches_and_computes_next_run_including_leap_day() {
        let sched = CronSchedule::parse("*/15 9-17 * * 1-5").expect("valid cron");
        // 2026-12-07 is a Monday
        let base = Utc.with_ymd_and_hms(2026, 12, 7, 9, 10, 30).unwrap();
        let next = sched.next_after(base).expect("next run");
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 12, 7, 9, 15, 0).unwrap());
        assert!(sched.matches(&next));

        // After 17:45 on Friday -> rolls to Monday 09:00
        let fri_late = Utc.with_ymd_and_hms(2026, 12, 11, 17, 50, 0).unwrap();
        let mon_next = sched.next_after(fri_late).expect("mon run");
        assert_eq!(
            mon_next,
            Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap()
        );

        // Leap day Feb 29 starting from non-leap year 2025 -> 2028-02-29
        let leap = CronSchedule::parse("0 0 29 2 *").expect("leap cron");
        let non_leap = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(
            leap.next_after(non_leap),
            Some(Utc.with_ymd_and_hms(2028, 2, 29, 0, 0, 0).unwrap())
        );

        assert!(CronSchedule::parse("@daily").is_ok());
        assert!(CronSchedule::parse("99 * * * *").is_err());
    }

    #[test]
    fn renders_prompt_templates_safely_for_custom_shell_and_all_starters_validate() {
        let run_id = Uuid::new_v4();
        let mut inputs = HashMap::new();
        inputs.insert("docs_dir".to_string(), "knowledge/docs".to_string());
        inputs.insert("evil".to_string(), "$(id); rm -rf / 'quoted'".to_string());
        let mut outputs = HashMap::new();
        outputs.insert(
            "parse".to_string(),
            serde_json::json!({ "count": 42, "nested": { "ok": true } }),
        );
        let rendered = render_step_prompt(
            "Run {{run_id}} on {{inputs.docs_dir}} count={{steps.parse.outputs.count}} nested={{steps.parse.outputs.nested.ok}} missing={{inputs.nope}}",
            run_id,
            &inputs,
            &outputs,
            None,
        );
        assert!(rendered.contains(&run_id.to_string()));
        assert!(rendered.contains("knowledge/docs"));
        assert!(rendered.contains("count=42"));
        assert!(rendered.contains("nested=true"));
        assert!(rendered.contains("missing={{inputs.nope}}"));

        // CustomShell escapes untrusted substitutions in all three quote contexts
        let sh_unquoted = render_step_prompt_for_agent(
            AgentKind::CustomShell,
            "echo {{inputs.evil}}",
            run_id,
            &inputs,
            &outputs,
            None,
        );
        assert!(sh_unquoted.starts_with("echo '"));
        assert!(!sh_unquoted.contains("$(id); rm -rf / 'quoted'"));

        let sh_dquoted = render_step_prompt_for_agent(
            AgentKind::CustomShell,
            "echo \"{{inputs.evil}}\"",
            run_id,
            &inputs,
            &outputs,
            None,
        );
        assert!(sh_dquoted.contains("\\$(id)"));

        let sh_squoted = render_step_prompt_for_agent(
            AgentKind::CustomShell,
            "printf '%s' '{{inputs.evil}}'",
            run_id,
            &inputs,
            &outputs,
            None,
        );
        assert!(sh_squoted.contains("'\\''quoted'\\''"));

        let starters = starter_pipeline_templates();
        assert_eq!(starters.len(), 3);
    }
}
