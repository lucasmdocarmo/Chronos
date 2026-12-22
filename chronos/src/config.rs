//! What an agent, a team or a workflow is made of. These are stored as versioned component configs.
use crate::{db::Db, error::ApiError, models::{self, ModelRef, ToolDef}, tools};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Agent,
    Team,
    Workflow,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Agent => "agent",
            Kind::Team => "team",
            Kind::Workflow => "workflow",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Kind::Agent => "Agent",
            Kind::Team => "Team",
            Kind::Workflow => "Workflow",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Kind::Agent, Kind::Team, Kind::Workflow].into_iter().find(|k| k.as_str() == s)
    }
}

/// Instructions may be one string or a list of lines.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Text {
    One(String),
    Many(Vec<String>),
}

impl Default for Text {
    fn default() -> Self {
        Text::One(String::new())
    }
}

impl Text {
    pub fn join(&self) -> String {
        match self {
            Text::One(s) => s.trim().to_owned(),
            Text::Many(v) => v.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Coordinate,
    Route,
    Broadcast,
}

/// Agents and teams share one shape; `members` and `mode` apply to teams only.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    pub instructions: Text,
    pub tools: Vec<String>,
    /// Names of functions that must be approved, besides those that always are.
    pub confirm_tools: Vec<String>,
    pub knowledge: bool,
    pub memory: bool,
    pub add_history_to_context: bool,
    pub num_history_runs: usize,
    /// How many times the model may be called in one run.
    pub max_turns: usize,
    pub mode: Mode,
    pub members: Vec<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: None,
            instructions: Text::default(),
            tools: vec![],
            confirm_tools: vec![],
            knowledge: false,
            memory: false,
            add_history_to_context: true,
            num_history_runs: 5,
            max_turns: 20,
            mode: Mode::Coordinate,
            members: vec![],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
#[allow(clippy::enum_variant_names)] // These are the names in the stored configs.
pub enum Step {
    /// Runs one agent or team on the previous step's output.
    Step {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team: Option<String>,
        /// Text placed before the input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    /// Runs its steps at the same time and joins their outputs.
    Parallel { name: String, steps: Vec<Step> },
    /// Runs its steps only when the input contains `contains`, ignoring case.
    Condition { name: String, contains: String, steps: Vec<Step> },
    /// Repeats its steps until the output contains `until`, or `max_iterations` is reached.
    Loop {
        name: String,
        steps: Vec<Step>,
        #[serde(default = "three")]
        max_iterations: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<String>,
    },
}

fn three() -> usize {
    3
}

impl Step {
    pub fn name(&self) -> &str {
        match self {
            Step::Step { name, .. } | Step::Parallel { name, .. } | Step::Condition { name, .. } | Step::Loop { name, .. } => name,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowConfig {
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug)]
pub enum Config {
    Llm(LlmConfig),
    Workflow(WorkflowConfig),
}

#[derive(Clone, Debug)]
pub struct Component {
    pub kind: Kind,
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub config: Config,
}

fn read(kind: Kind, config: Value) -> Result<Config, ApiError> {
    let invalid = |e: serde_json::Error| ApiError::invalid(format!("Invalid {} config: {e}", kind.as_str()));
    Ok(match kind {
        Kind::Workflow => Config::Workflow(serde_json::from_value(config).map_err(invalid)?),
        _ => Config::Llm(serde_json::from_value(config).map_err(invalid)?),
    })
}

impl Component {
    pub fn load(db: &Db, kind: Kind, id: &str) -> Result<Option<Self>, ApiError> {
        let Some(doc) = db.get("component", id)? else { return Ok(None) };
        if doc["component_type"] != kind.as_str() || !doc["deleted_at"].is_null() {
            return Ok(None);
        }
        let Some(version) = doc["current_version"].as_i64() else { return Ok(None) };
        let Some(saved) = db.get("component_config", &format!("{id}@{version}"))? else { return Ok(None) };
        Ok(Some(Self {
            kind,
            id: id.into(),
            name: doc["name"].as_str().unwrap_or(id).into(),
            description: doc["description"].as_str().map(str::to_owned),
            config: read(kind, saved["config"].clone())?,
        }))
    }

    pub fn require(db: &Db, kind: Kind, id: &str) -> Result<Self, ApiError> {
        Self::load(db, kind, id)?.ok_or_else(|| ApiError::not_found(kind.title()))
    }

    /// Finds an agent or a team, which is what a team member or a workflow step can be.
    pub fn member(db: &Db, id: &str) -> Result<Option<Self>, ApiError> {
        Ok(match Self::load(db, Kind::Agent, id)? {
            Some(c) => Some(c),
            None => Self::load(db, Kind::Team, id)?,
        })
    }

    pub fn all(db: &Db, kind: Kind) -> Result<Vec<Self>, ApiError> {
        let mut out = Vec::new();
        for doc in db.all("component")? {
            if doc["component_type"] == kind.as_str()
                && let Some(c) = Self::load(db, kind, doc["component_id"].as_str().unwrap_or(""))?
            {
                out.push(c);
            }
        }
        Ok(out)
    }

    pub fn llm(&self) -> &LlmConfig {
        match &self.config {
            Config::Llm(c) => c,
            Config::Workflow(_) => unreachable!("workflows have no model"),
        }
    }

    pub fn model(&self) -> ModelRef {
        self.llm().model.clone().filter(|m| !m.provider.is_empty() && !m.id.is_empty()).unwrap_or_else(models::default_model)
    }

    pub fn tool_defs(&self, db: &Db) -> Vec<ToolDef> {
        let c = self.llm();
        let mut out: Vec<ToolDef> = Vec::new();
        let extra = [("memory", c.memory), ("knowledge", c.knowledge)];
        let names = c.tools.iter().map(String::as_str).chain(extra.iter().filter(|(_, on)| *on).map(|(n, _)| *n));
        for t in names.flat_map(tools::toolkit) {
            if !out.iter().any(|x| x.name == t.name) {
                out.push(t);
            }
        }
        for t in &mut out {
            t.requires_confirmation |= c.confirm_tools.contains(&t.name);
        }
        if self.kind == Kind::Team {
            out.push(self.delegate_def(db));
        }
        out
    }

    fn delegate_def(&self, db: &Db) -> ToolDef {
        let c = self.llm();
        let task = json!({"type": "string", "description": "What the member should do. Members do not see this conversation, so include every detail they need."});
        let ids: Vec<&String> = c.members.iter().filter(|id| Component::member(db, id).ok().flatten().is_some()).collect();
        let (name, description, parameters) = if c.mode == Mode::Broadcast {
            (
                "delegate_task_to_members",
                "Give the same task to every member of the team at once and get all of their answers.",
                json!({"type": "object", "properties": {"task": task}, "required": ["task"], "additionalProperties": false}),
            )
        } else {
            (
                "delegate_task_to_member",
                "Give a task to one member of the team and get its answer.",
                json!({"type": "object", "properties": {"member_id": {"type": "string", "enum": ids, "description": "The id of the member"}, "task": task},
                       "required": ["member_id", "task"], "additionalProperties": false}),
            )
        };
        ToolDef { name: name.into(), description: description.into(), parameters, requires_confirmation: false }
    }

    /// The form that the API returns.
    pub fn describe(&self, db: &Db) -> Value {
        let mut out = json!({"id": self.id, "name": self.name, "db_id": "chronos", "is_factory": false, "is_component": true, "sandboxed": false});
        if let Some(d) = &self.description {
            out["description"] = json!(d);
        }
        match &self.config {
            Config::Llm(c) => {
                let m = self.model();
                out["model"] = json!({"name": m.provider, "model": m.id, "provider": m.provider});
                let tools: Vec<Value> = self
                    .tool_defs(db)
                    .iter()
                    .map(|t| {
                        let mut v = json!({"name": t.name, "description": t.description, "parameters": t.parameters});
                        if t.requires_confirmation {
                            v["requires_confirmation"] = json!(true);
                        }
                        v
                    })
                    .collect();
                if !tools.is_empty() {
                    out["tools"] = json!({"tools": tools});
                }
                out["sessions"] = json!({"session_table": "sessions", "add_history_to_context": c.add_history_to_context});
                out["reasoning"] = json!({"reasoning": false});
                let text = c.instructions.join();
                if !text.is_empty() || self.description.is_some() {
                    out["system_message"] = crate::util::drop_nulls(json!({"description": self.description, "instructions": (!text.is_empty()).then_some(text)}));
                }
                if self.kind == Kind::Agent {
                    out["filesystem"] = json!(c.tools.iter().any(|t| t == "files"));
                } else {
                    out["mode"] = json!(c.mode);
                    out["streaming"] = json!({"stream_member_events": true});
                    out["members"] = c
                        .members
                        .iter()
                        // One level only: a nested team lists its members on its own page.
                        .filter_map(|id| Component::member(db, id).ok().flatten())
                        .map(|m| if m.kind == Kind::Agent { m.describe(db) } else { json!({"id": m.id, "name": m.name, "mode": m.llm().mode}) })
                        .collect();
                }
            }
            Config::Workflow(c) => {
                out["steps"] = c.steps.iter().map(|s| describe_step(db, s)).collect();
                out["workflow_agent"] = json!(false);
            }
        }
        out
    }
}

fn describe_step(db: &Db, step: &Step) -> Value {
    let nested = |steps: &[Step]| steps.iter().map(|s| describe_step(db, s)).collect::<Vec<_>>();
    match step {
        Step::Step { name, agent, team, .. } => {
            let mut v = json!({"name": name, "type": "Step"});
            for (key, id) in [("agent", agent), ("team", team)] {
                if let Some(c) = id.as_deref().and_then(|id| Component::member(db, id).ok().flatten()) {
                    v[key] = c.describe(db);
                }
            }
            v
        }
        Step::Parallel { name, steps } => json!({"name": name, "type": "Parallel", "steps": nested(steps)}),
        Step::Condition { name, contains, steps } => json!({"name": name, "type": "Condition", "contains": contains, "steps": nested(steps)}),
        Step::Loop { name, steps, max_iterations, until } => {
            json!({"name": name, "type": "Loop", "max_iterations": max_iterations, "until": until, "steps": nested(steps)})
        }
    }
}

/// Checks a config before it is saved, so that a component that exists can also run.
pub fn validate(db: &Db, kind: Kind, id: &str, config: &Value) -> Result<(), ApiError> {
    match read(kind, config.clone())? {
        Config::Llm(c) => {
            if let Some(m) = c.model.as_ref().filter(|m| !m.provider.is_empty()) {
                if !models::known(&m.provider) {
                    return Err(ApiError::invalid(format!("Unknown model provider: {}", m.provider)));
                }
                if m.id.is_empty() {
                    return Err(ApiError::invalid("Choose a model id for that provider"));
                }
            }
            if let Some(t) = c.tools.iter().find(|t| !tools::exists(t)) {
                return Err(ApiError::invalid(format!("Unknown toolkit: {t}")));
            }
            if !(1..=100).contains(&c.max_turns) {
                return Err(ApiError::invalid("max_turns must be from 1 to 100"));
            }
            if kind == Kind::Team {
                if c.members.is_empty() {
                    return Err(ApiError::invalid("A team needs at least one member"));
                }
                for m in &c.members {
                    if Component::member(db, m)?.is_none() && m != id {
                        return Err(ApiError::invalid(format!("Member not found: {m}")));
                    }
                    if m == id || contains_team(db, m, id, 0)? {
                        return Err(ApiError::invalid(format!("{m} would make the team a member of itself")));
                    }
                }
            }
        }
        Config::Workflow(c) => {
            if c.steps.is_empty() {
                return Err(ApiError::invalid("A workflow needs at least one step"));
            }
            check_steps(db, &c.steps, 0)?;
        }
    }
    Ok(())
}

fn contains_team(db: &Db, at: &str, target: &str, depth: usize) -> Result<bool, ApiError> {
    let Some(team) = Component::load(db, Kind::Team, at)? else { return Ok(false) };
    if depth > 8 {
        return Ok(true);
    }
    for m in &team.llm().members {
        if m == target || contains_team(db, m, target, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_steps(db: &Db, steps: &[Step], depth: usize) -> Result<(), ApiError> {
    if depth > 4 {
        return Err(ApiError::invalid("Steps are nested too deeply"));
    }
    for s in steps {
        if s.name().trim().is_empty() {
            return Err(ApiError::invalid("Every step needs a name"));
        }
        match s {
            Step::Step { name, agent, team, .. } => {
                let id = match (agent, team) {
                    (Some(a), None) => Component::load(db, Kind::Agent, a)?.map(|_| a),
                    (None, Some(t)) => Component::load(db, Kind::Team, t)?.map(|_| t),
                    _ => return Err(ApiError::invalid(format!("Step {name} needs either an agent or a team"))),
                };
                if id.is_none() {
                    return Err(ApiError::invalid(format!("Step {name} names an agent or team that does not exist")));
                }
            }
            Step::Parallel { name, steps } | Step::Condition { name, steps, .. } | Step::Loop { name, steps, .. } => {
                if steps.is_empty() {
                    return Err(ApiError::invalid(format!("{name} has no steps")));
                }
                if let Step::Loop { max_iterations, .. } = s
                    && !(1..=20).contains(max_iterations)
                {
                    return Err(ApiError::invalid("max_iterations must be from 1 to 20"));
                }
                check_steps(db, steps, depth + 1)?;
            }
        }
    }
    Ok(())
}
