//! The examples added on first launch.
use crate::{api::save_new, db::Db, error::ApiError, goals, knowledge};
use serde_json::json;

pub fn examples(db: &Db) -> Result<(), ApiError> {
    for c in [
        json!({"component_id": "assistant", "name": "Assistant", "component_type": "agent", "description": "A general helper that remembers you and can do sums, read web pages and search your documents.",
               "config": {"instructions": "Be clear and brief. Use your tools for arithmetic, dates and page contents instead of guessing.",
                          "tools": ["calculator", "clock", "web_reader"], "knowledge": true, "memory": true}}),
        json!({"component_id": "file-keeper", "name": "File keeper", "component_type": "agent", "description": "Reads and writes files in the workspace folder, and asks before every change.",
               "config": {"instructions": "Work only on the files the user names. Read a file before you replace it.", "tools": ["files"]}}),
        json!({"component_id": "researcher", "name": "Researcher", "component_type": "agent", "description": "Gathers facts from web pages and your documents, and says where each came from.",
               "config": {"instructions": ["Give the source of every fact.", "Say plainly what you could not find."], "tools": ["web_reader", "clock"], "knowledge": true}}),
        json!({"component_id": "writer", "name": "Writer", "component_type": "agent", "description": "Turns notes into clear prose.",
               "config": {"instructions": "Write in plain language with short sentences. Keep every fact from the notes and add none."}}),
        json!({"component_id": "planner", "name": "Planner", "component_type": "agent", "description": "Looks at your goals and proposes the next tasks for them.",
               "config": {"instructions": "List the goals, then propose at most two useful tasks for each goal that has few open tasks. Never repeat an open task.", "tools": ["goals", "clock"]}}),
        json!({"component_id": "newsroom", "name": "Newsroom", "component_type": "team", "description": "A researcher and a writer who produce short briefings together.",
               "config": {"mode": "coordinate", "members": ["researcher", "writer"], "instructions": "Have the researcher gather facts first, then have the writer turn them into a briefing."}}),
        json!({"component_id": "briefing", "name": "Briefing", "component_type": "workflow", "description": "Research a topic, then write it up. The same two steps every time.",
               "config": {"steps": [
                   {"type": "Step", "name": "Research", "agent": "researcher", "prompt": "Gather the key facts about this topic:"},
                   {"type": "Step", "name": "Write", "agent": "writer", "prompt": "Turn these notes into a briefing of at most 200 words:"}]}}),
    ] {
        save_new(db, &c)?;
    }
    knowledge::add(db, "About Chronos", Some("How this copy of Chronos works"), "text/markdown", None, json!({"example": true}), GUIDE)?;
    let goal = goals::create_goal(db, &json!({"name": "Get to know Chronos", "objective": "Try each part of the dashboard once."}))?;
    goals::create_task(
        db,
        &json!({"goal_id": goal["id"], "title": "Write a one-paragraph introduction to Chronos", "brief": "Use the About Chronos document.",
                "executor_type": "agent", "executor_id": "assistant", "status": "ready"}),
        "human",
    )?;
    goals::create_task(db, &json!({"goal_id": goal["id"], "title": "Draft a weekly schedule for the Planner"}), "human")?;
    Ok(())
}

const GUIDE: &str = "Chronos runs agents, teams and workflows on your own computer.

Agents answer with a model and can use tools. Teams have a leader that delegates to members. Workflows run fixed steps in order.

Some tools ask for approval first: writing files, deleting files and running shell commands. The run pauses until you approve or reject it, and continues from the same place, even after a restart.

Goals hold tasks. A task starts in the backlog. Once accepted it is ready, and an agent can run it. The result then waits for your review.

Schedules send a message to an agent, team or workflow at set times. They run only while Chronos is running.

All data is stored in the chronos-data folder: chronos.db is the database, and workspace holds the files agents create.";
