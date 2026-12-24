//! Fixed-model subagents the specialized roles dispatch.
//!
//! Planner and Goal Runner hand work to three lanes — an implementer, a
//! reviewer, and an adversarial tester. Each lane has a model, a reasoning
//! effort and a tool scope fixed here, so the role prompt only has to name the
//! lane: a dispatch that forgets to pick a model no longer inherits the
//! session's most expensive one.
//!
//! The same definitions reach every provider that has subagents. Claude gets
//! them as SDK agent definitions through the bridge on every session; Codex
//! reads custom agents from `~/.codex/agents/*.toml`. Known shipped instructions
//! and untouched shipped model settings are upgraded; customized ones are kept.

use std::{io::Write, path::Path};

use serde_json::{Value, json};

/// One dispatchable lane.
pub struct Subagent {
    /// The agent type the role prompt names, e.g. `devez-reviewer`.
    pub name: &'static str,
    /// Shown to the dispatching model when it chooses an agent type.
    pub description: &'static str,
    /// The lane's own system prompt.
    pub prompt: &'static str,
    /// Claude model alias.
    pub claude_model: &'static str,
    /// Claude reasoning effort for the lane.
    pub claude_effort: &'static str,
    /// Claude tool allow-list; the implementer edits, the other two read.
    pub claude_tools: &'static [&'static str],
    /// Codex has no alias that follows a grade, so this id names the grade
    /// (`sol`, `astra`) whose newest listed version goes into the agent file. It
    /// is written as is only when Codex has not saved a model list yet.
    pub codex_model: &'static str,
    /// Codex reasoning effort written into the agent file.
    pub codex_effort: &'static str,
}

const IMPLEMENTER_PROMPT: &str = include_str!("../prompts/agents/subagents/implementer.md");
const REVIEWER_PROMPT: &str = include_str!("../prompts/agents/subagents/reviewer.md");
const QA_PROMPT: &str = include_str!("../prompts/agents/subagents/qa.md");

// Exact shipped bodies, used only to recognize defaults safe to upgrade. Every
// body ever shipped stays here, so a file written by any earlier release is
// still recognized.
const LEGACY_IMPLEMENTER: &[&str] = &[
    include_str!("../prompts/agents/subagents/legacy/implementer.md"),
    include_str!("../prompts/agents/subagents/legacy/implementer-v2.md"),
    include_str!("../prompts/agents/subagents/legacy/implementer-v3.md"),
    include_str!("../prompts/agents/subagents/legacy/implementer-v4.md"),
];
const LEGACY_REVIEWER: &[&str] = &[
    include_str!("../prompts/agents/subagents/legacy/reviewer.md"),
    include_str!("../prompts/agents/subagents/legacy/reviewer-v2.md"),
    include_str!("../prompts/agents/subagents/legacy/reviewer-v3.md"),
    include_str!("../prompts/agents/subagents/legacy/reviewer-v4.md"),
    include_str!("../prompts/agents/subagents/legacy/reviewer-v5.md"),
];
const LEGACY_QA: &[&str] = &[
    include_str!("../prompts/agents/subagents/legacy/qa.md"),
    include_str!("../prompts/agents/subagents/legacy/qa-v2.md"),
    include_str!("../prompts/agents/subagents/legacy/qa-v3.md"),
    include_str!("../prompts/agents/subagents/legacy/qa-v4.md"),
    include_str!("../prompts/agents/subagents/legacy/qa-v5.md"),
];

const EDITING_TOOLS: &[&str] = &["Read", "Edit", "Write", "Glob", "Grep", "Bash"];
const READ_ONLY_TOOLS: &[&str] = &["Read", "Glob", "Grep", "Bash"];

pub const SUBAGENTS: [Subagent; 4] = [
    Subagent {
        name: "devez-implementer",
        description: "Implements one plan task exactly as dispatched, test-first where a \
                      harness exists, and reports status, changed files, and verification. \
                      Use for a big task the Goal Runner delegates; it never reviews.",
        prompt: IMPLEMENTER_PROMPT,
        claude_model: "sonnet",
        claude_effort: "medium",
        claude_tools: EDITING_TOOLS,
        codex_model: "gpt-6.2-sol",
        codex_effort: "medium",
    },
    Subagent {
        name: "devez-reviewer",
        description: "Read-only reviewer for a task diff, a fix round, or a bounded plan. \
                      Returns findings with severity and a verdict. Use for Standard-intensity \
                      task reviews, scoped re-reviews, and bounded plan reviews; it never edits \
                      and never spawns subagents.",
        prompt: REVIEWER_PROMPT,
        claude_model: "sonnet",
        claude_effort: "high",
        claude_tools: READ_ONLY_TOOLS,
        codex_model: "gpt-6.2-sol",
        codex_effort: "high",
    },
    Subagent {
        name: "devez-senior-reviewer",
        description: "Read-only reviewer on the most capable model, reserved for the final \
                      whole-change review, Strict-intensity task reviews, and architectural \
                      plan reviews. Same contract as devez-reviewer; it never edits and never \
                      spawns subagents.",
        prompt: REVIEWER_PROMPT,
        claude_model: "opus",
        claude_effort: "xhigh",
        claude_tools: READ_ONLY_TOOLS,
        codex_model: "gpt-6.3-astra",
        codex_effort: "xhigh",
    },
    Subagent {
        name: "devez-qa",
        description: "Adversarial tester that drives the real surface to break a change: \
                      boundary, malformed, repeated, and failing inputs, with evidence fit \
                      for the surface. Use for the final adversarial lane; read-only on code.",
        prompt: QA_PROMPT,
        claude_model: "sonnet",
        claude_effort: "medium",
        claude_tools: READ_ONLY_TOOLS,
        codex_model: "gpt-6.2-sol",
        codex_effort: "medium",
    },
];

/// The `agents` option the Claude bridge passes to the SDK on every session.
pub fn claude_agent_definitions() -> Value {
    let mut agents = serde_json::Map::new();
    for agent in &SUBAGENTS {
        agents.insert(
            agent.name.to_owned(),
            json!({
                "description": agent.description,
                "prompt": agent.prompt.trim(),
                "tools": agent.claude_tools,
                "model": agent.claude_model,
                "effort": agent.claude_effort,
            }),
        );
    }
    Value::Object(agents)
}

/// `gpt-6.2-sol` as its version and grade.
fn codex_version_and_grade(slug: &str) -> Option<((u32, u32), &str)> {
    let (version, grade) = slug.strip_prefix("gpt-")?.split_once('-')?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some(((major.parse().ok()?, minor.parse().ok()?), grade))
}

/// The newest model of the lane's grade in Codex's own `models_cache.json`,
/// which holds what this account may pick. `None` when the list is missing.
fn latest_codex_model(agent: &Subagent, catalog: &Value) -> Option<String> {
    let (_, grade) = codex_version_and_grade(agent.codex_model)?;
    catalog["models"]
        .as_array()?
        .iter()
        .filter(|model| model["visibility"] == "list")
        .filter_map(|model| model["slug"].as_str())
        .filter_map(|slug| codex_version_and_grade(slug).map(|(version, found)| (version, found, slug)))
        .filter(|(_, found, _)| *found == grade)
        .max_by_key(|(version, ..)| *version)
        .map(|(.., slug)| slug.to_owned())
}

/// The comment repeats the values below it, so a file where they differ was
/// edited by the user and keeps its model.
const AUTO_SETTINGS: &str = "# 자동 설정: ";
const AUTO_SETTINGS_HELP: &str = ". 아래 두 줄을 고치지 않으면 같은 등급의 새 버전으로 갱신합니다.";

fn codex_settings(model: &str, effort: &str) -> String {
    format!(
        "{AUTO_SETTINGS}{model}, {effort}{AUTO_SETTINGS_HELP}\n\
         model = \"{model}\"\nmodel_reasoning_effort = \"{effort}\"\n"
    )
}

/// The settings lines still as DevezVibe wrote them, or `None` once edited.
fn untouched_codex_settings(existing: &str, earlier: &[(&str, &str)]) -> Option<String> {
    let marker = existing.lines().find_map(|line| {
        line.strip_prefix(AUTO_SETTINGS)?.strip_suffix(AUTO_SETTINGS_HELP)?.split_once(", ")
    });
    let candidates = match marker {
        Some((model, effort)) => vec![codex_settings(model, effort)],
        None => earlier
            .iter()
            .map(|(model, effort)| format!("model = \"{model}\"\nmodel_reasoning_effort = \"{effort}\"\n"))
            .collect(),
    };
    candidates.into_iter().find(|block| existing.matches(&format!("\n{block}")).count() == 1)
}

/// One Codex custom-agent file. The instructions ride in a literal multi-line
/// string so nothing in the prompt needs escaping.
pub fn codex_agent_toml(agent: &Subagent, model: &str) -> String {
    format!(
        "# DevezVibe가 만든 서브에이전트 정의입니다. 모델이나 지침을 자유롭게 고쳐도 되며,\n\
         # 배포된 기본 지침과 기본 모델 설정만 갱신하며, 직접 고친 내용은 보존합니다.\n\
         name = \"{name}\"\n\
         description = \"{description}\"\n\
         {settings}\
         developer_instructions = '''\n{prompt}\n'''\n",
        name = agent.name,
        description = agent.description,
        settings = codex_settings(model, agent.codex_effort),
        prompt = agent.prompt.trim(),
    )
}

/// Replace only a recognized shipped instruction block, and the model settings
/// DevezVibe itself wrote last. Unrecognized or customized parts are left
/// byte-for-byte intact, and so is the model while no list names a newer one.
fn upgraded_codex_agent(existing: &str, agent: &Subagent, latest: Option<&str>) -> Option<String> {
    if !existing.starts_with("# DevezVibe가 만든 서브에이전트 정의입니다.") {
        return None;
    }
    // Every pair shipped before the settings carried their own marker.
    let (legacy, earlier): (_, &[_]) = match agent.name {
        "devez-implementer" => (LEGACY_IMPLEMENTER, &[("gpt-5.6-luna", "medium"), ("gpt-6-luna", "high")]),
        "devez-reviewer" => (LEGACY_REVIEWER, &[("gpt-5.6-terra", "high"), ("gpt-6.1-sol", "high")]),
        "devez-senior-reviewer" => (LEGACY_REVIEWER, &[("gpt-5.6-sol", "high"), ("gpt-6.1-sol", "xhigh")]),
        "devez-qa" => (LEGACY_QA, &[("gpt-5.6-terra", "medium"), ("gpt-6-luna", "high")]),
        _ => return None,
    };
    let newline = if existing.contains("\r\n") { "\r\n" } else { "\n" };
    let source = existing.replace("\r\n", "\n");
    let block = |prompt: &str| {
        format!("\ndeveloper_instructions = '''\n{}\n'''", prompt.replace("\r\n", "\n").trim())
    };
    let mut updated = source.clone();
    if let Some(old) = legacy
        .iter()
        .map(|body| block(body))
        .find(|old| source.matches(old.as_str()).count() == 1)
    {
        updated = updated.replacen(&old, &block(agent.prompt), 1);
    }
    if let Some(old) = untouched_codex_settings(&source, earlier) {
        let marked = old.starts_with(AUTO_SETTINGS);
        if let Some(model) = latest.or((!marked).then_some(agent.codex_model)) {
            updated = updated.replacen(&old, &codex_settings(model, agent.codex_effort), 1);
        }
    }
    if updated == source {
        return None;
    }
    let comment = "# 배포된 기본 지침과 기본 모델 설정만 갱신하며, 직접 고친 내용은 보존합니다.";
    Some(
        updated
            .replacen("# 이 파일이 있는 동안 DevezVibe는 다시 덮어쓰지 않습니다.", comment, 1)
            .replacen("# 배포된 기본 지침만 갱신하며, 직접 고친 지침과 나머지 설정은 보존합니다.", comment, 1)
            .replace('\n', newline),
    )
}

/// Keep a recovery copy before replacing the file with a fully written sibling.
fn save_upgraded_agent(path: &Path, existing: &str, updated: &str) -> std::io::Result<()> {
    for generation in 1.. {
        let extension = if generation == 1 {
            "toml.pre-readability.bak".to_owned()
        } else {
            format!("toml.pre-readability-{generation}.bak")
        };
        let backup = path.with_extension(extension);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&backup) {
            Ok(mut file) => {
                file.write_all(existing.as_bytes())?;
                file.sync_all()?;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&backup)? == existing.as_bytes() {
                    break;
                }
            }
            Err(error) => return Err(error),
        }
    }
    let temporary = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = (|| {
        file.write_all(updated.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Provision missing files and upgrade known defaults, preserving user settings.
pub fn provision_codex_agents(home: &Path) -> std::io::Result<()> {
    let directory = home.join("agents");
    std::fs::create_dir_all(&directory)?;
    let catalog: Value = std::fs::read_to_string(home.join("models_cache.json"))
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    for agent in &SUBAGENTS {
        let latest = latest_codex_model(agent, &catalog);
        let path = directory.join(format!("{}.toml", agent.name));
        match std::fs::read_to_string(&path) {
            Ok(existing) => {
                if let Some(updated) = upgraded_codex_agent(&existing, agent, latest.as_deref()) {
                    save_upgraded_agent(&path, &existing, &updated)?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::write(&path, codex_agent_toml(agent, latest.as_deref().unwrap_or(agent.codex_model)))?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lane_ships_a_prompt_and_a_fixed_model() {
        for agent in &SUBAGENTS {
            assert!(!agent.prompt.trim().is_empty(), "{} prompt is empty", agent.name);
            assert!(!agent.claude_model.is_empty());
            assert!(!agent.codex_model.is_empty());
            assert!(agent.name.starts_with("devez-"));
        }
    }

    #[test]
    fn claude_definitions_pin_model_and_tools_per_lane() {
        let agents = claude_agent_definitions();
        assert_eq!(agents.as_object().map(|map| map.len()), Some(4));
        let reviewer = &agents["devez-reviewer"];
        assert_eq!(reviewer["model"], "sonnet");
        assert_eq!(reviewer["effort"], "high");
        assert!(!reviewer["tools"].as_array().unwrap().iter().any(|tool| tool == "Edit"));
        // The most capable model is reserved for one lane.
        assert_eq!(agents["devez-senior-reviewer"]["model"], "opus");
        assert_eq!(agents["devez-senior-reviewer"]["effort"], "xhigh");
        assert_eq!(
            SUBAGENTS.iter().filter(|agent| agent.claude_model == "opus").count(),
            1
        );
        let implementer = &agents["devez-implementer"];
        assert_eq!(implementer["model"], "sonnet");
        assert!(implementer["tools"].as_array().unwrap().iter().any(|tool| tool == "Edit"));
    }

    #[test]
    fn codex_agent_file_carries_name_model_and_instructions() {
        let toml = codex_agent_toml(&SUBAGENTS[1], SUBAGENTS[1].codex_model);
        assert!(toml.contains("name = \"devez-reviewer\""));
        assert!(toml.contains("\nmodel = \"gpt-6.2-sol\"\n"));
        assert!(toml.contains("model_reasoning_effort = \"high\""));
        // Same split as Claude: one lane on the most capable grade, the rest on the everyday one.
        let grades: Vec<_> = SUBAGENTS.iter().map(|agent| codex_version_and_grade(agent.codex_model).unwrap().1).collect();
        assert_eq!(grades, ["sol", "sol", "astra", "sol"]);
        assert!(SUBAGENTS.iter().all(|agent| agent.codex_effort == agent.claude_effort));
        assert!(toml.contains("developer_instructions = '''"));
        assert!(toml.contains("DevezVibe reviewer"));
        assert!(!SUBAGENTS.iter().any(|agent| agent.prompt.contains("'''")));
    }

    #[test]
    fn provisioning_writes_missing_files_and_keeps_existing_ones() {
        let home = std::env::temp_dir().join(format!("devez-subagents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let agents = home.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let custom = agents.join("devez-qa.toml");
        std::fs::write(&custom, "model = \"custom\"\n").unwrap();

        provision_codex_agents(&home).unwrap();

        assert!(agents.join("devez-implementer.toml").exists());
        assert!(agents.join("devez-reviewer.toml").exists());
        assert_eq!(std::fs::read_to_string(&custom).unwrap(), "model = \"custom\"\n");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn upgrades_shipped_prompts_with_backups_and_preserves_settings_on_repeat() {
        for (index, newline) in ["\n", "\r\n"].into_iter().enumerate() {
            let home = std::env::temp_dir().join(format!("devez-upgrade-{}-{index}", std::process::id()));
            let agents = home.join("agents");
            std::fs::create_dir_all(&agents).unwrap();
            for (agent, legacy) in SUBAGENTS.iter().zip([
                LEGACY_IMPLEMENTER, LEGACY_REVIEWER, LEGACY_REVIEWER, LEGACY_QA,
            ]) {
                // Every shipped body, oldest first, must upgrade to the current one.
                for legacy in legacy.iter() {
                    let prefix = format!(
                        "# DevezVibe가 만든 서브에이전트 정의입니다.\nname = \"{}\"\n\
                         model = \"my-model\"\nmodel_reasoning_effort = \"low\"\n\
                         developer_instructions = '''\n", agent.name,
                    );
                    let suffix = "\n'''\nsandbox_mode = \"read-only\"\n# user comment\n";
                    let existing = format!("{prefix}{}{suffix}", legacy.trim()).replace('\n', newline);
                    let path = agents.join(format!("{}.toml", agent.name));
                    std::fs::write(&path, &existing).unwrap();
                    provision_codex_agents(&home).unwrap();
                    let expected = format!("{prefix}{}{suffix}", agent.prompt.trim()).replace('\n', newline);
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
                    let backup = path.with_extension("toml.pre-readability.bak");
                    assert_eq!(std::fs::read_to_string(&backup).unwrap(), existing);
                    provision_codex_agents(&home).unwrap();
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
                    assert_eq!(std::fs::read_to_string(&backup).unwrap(), existing);
                    // A later body in the same directory would reuse the backup name,
                    // so each shipped body gets a clean directory of its own.
                    std::fs::remove_file(&backup).unwrap();
                    std::fs::remove_file(&path).unwrap();
                }
            }
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn customized_and_unrecognized_instruction_blocks_are_not_upgraded() {
        let agent = &SUBAGENTS[1];
        let old = format!(
            "# DevezVibe가 만든 서브에이전트 정의입니다.\ndeveloper_instructions = '''\n{}\n'''\n",
            LEGACY_REVIEWER[0].trim(),
        );
        for custom in [
            old.replace("You are a DevezVibe reviewer.", "Custom reviewer instructions."),
            old.replace("\n'''", "\nKeep my custom rule.\n'''"),
            old.replace("\n'''", ""),
            old.replace("# DevezVibe가 만든 서브에이전트 정의입니다.", "# user file"),
            format!("{old}{old}"),
            codex_agent_toml(agent, agent.codex_model),
        ] {
            assert!(upgraded_codex_agent(&custom, agent, None).is_none());
        }
    }

    #[test]
    fn a_later_prompt_upgrade_preserves_each_previous_backup() {
        let home = std::env::temp_dir().join(format!("devez-upgrade-later-{}", std::process::id()));
        let agents = home.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let agent = &SUBAGENTS[1];
        let path = agents.join("devez-reviewer.toml");
        let existing = codex_agent_toml(agent, agent.codex_model).replace(agent.prompt.trim(), LEGACY_REVIEWER.last().unwrap().trim());
        let original_backup = path.with_extension("toml.pre-readability.bak");
        std::fs::write(&original_backup, "earlier shipped settings").unwrap();
        std::fs::write(&path, &existing).unwrap();

        provision_codex_agents(&home).unwrap();
        provision_codex_agents(&home).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), codex_agent_toml(agent, agent.codex_model));
        assert_eq!(std::fs::read_to_string(original_backup).unwrap(), "earlier shipped settings");
        assert_eq!(std::fs::read_to_string(path.with_extension("toml.pre-readability-2.bak")).unwrap(), existing);
        assert!(!path.with_extension("toml.pre-readability-3.bak").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    fn catalog(slugs: &[&str]) -> Value {
        json!({"models": slugs.iter().map(|slug| json!({"slug": slug, "visibility": "list"})).collect::<Vec<_>>()})
    }

    #[test]
    fn codex_lanes_pick_the_newest_listed_version_of_their_grade() {
        let mut models = catalog(&["gpt-6.9-sol", "gpt-6.10-sol", "gpt-6-luna", "gpt-5.6-luna", "gpt-7-astra", "codex-auto-review"]);
        models["models"].as_array_mut().unwrap().push(json!({"slug": "gpt-8-sol", "visibility": "hide"}));
        let pick = |index: usize, models: &Value| latest_codex_model(&SUBAGENTS[index], models);
        assert_eq!(pick(1, &models).as_deref(), Some("gpt-6.10-sol"));
        assert_eq!(pick(2, &models).as_deref(), Some("gpt-7-astra"));
        assert_eq!(pick(1, &catalog(&["gpt-7-astra"])), None);
        assert_eq!(pick(1, &Value::Null), None);
    }

    #[test]
    fn untouched_codex_models_follow_new_versions_and_edited_ones_stay() {
        let agent = &SUBAGENTS[1];
        for newline in ["\n", "\r\n"] {
            let file = |model: &str| codex_agent_toml(agent, model).replace('\n', newline);
            // Files from before the marker: both earlier defaults move, even without a list.
            for (model, header) in [
                ("gpt-5.6-terra", "# 배포된 기본 지침만 갱신하며, 직접 고친 지침과 나머지 설정은 보존합니다."),
                ("gpt-6.1-sol", "# 배포된 기본 지침과 기본 모델 설정만 갱신하며, 직접 고친 내용은 보존합니다."),
            ] {
                let settings = format!("model = \"{model}\"\nmodel_reasoning_effort = \"high\"\n");
                let previous = codex_agent_toml(agent, model)
                    .replace(&codex_settings(model, "high"), &settings)
                    .replace("# 배포된 기본 지침과 기본 모델 설정만 갱신하며, 직접 고친 내용은 보존합니다.", header)
                    .replace('\n', newline);
                assert!(!previous.contains(AUTO_SETTINGS));
                assert_eq!(upgraded_codex_agent(&previous, agent, None), Some(file(agent.codex_model)));
                assert_eq!(upgraded_codex_agent(&previous, agent, Some("gpt-7-sol")), Some(file("gpt-7-sol")));
                for custom in [
                    previous.replace(model, "my-model"),
                    previous.replace("effort = \"high\"", "effort = \"low\""),
                ] {
                    assert!(upgraded_codex_agent(&custom, agent, Some("gpt-7-sol")).is_none());
                }
            }
            // Marked files: follow the list, wait without one, and never touch an edited value.
            let marked = file("gpt-6.2-sol");
            assert_eq!(upgraded_codex_agent(&marked, agent, Some("gpt-7-sol")), Some(file("gpt-7-sol")));
            assert!(upgraded_codex_agent(&file("gpt-7-sol"), agent, None).is_none());
            assert!(upgraded_codex_agent(&marked, agent, Some("gpt-6.2-sol")).is_none());
            for custom in [
                marked.replace("model = \"gpt-6.2-sol\"", "model = \"gpt-6.1-sol\""),
                marked.replace("effort = \"high\"", "effort = \"low\""),
            ] {
                assert!(upgraded_codex_agent(&custom, agent, Some("gpt-7-sol")).is_none());
            }
        }
    }

    #[test]
    fn a_backup_failure_does_not_replace_the_original_agent() {
        let home = std::env::temp_dir().join(format!("devez-upgrade-failure-{}", std::process::id()));
        let agents = home.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let path = agents.join("devez-implementer.toml");
        let original = format!(
            "# DevezVibe가 만든 서브에이전트 정의입니다.\ndeveloper_instructions = '''\n{}\n'''\n",
            LEGACY_IMPLEMENTER[0].trim(),
        );
        std::fs::write(&path, &original).unwrap();
        std::fs::create_dir_all(path.with_extension("toml.pre-readability.bak")).unwrap();
        assert!(provision_codex_agents(&home).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn provider_subagent_prompts_have_no_builder_length_limit() {
        let claude = claude_agent_definitions();
        for agent in &SUBAGENTS {
            let codex = codex_agent_toml(agent, agent.codex_model);
            for prompt in [claude[agent.name]["prompt"].as_str().unwrap(), codex.as_str()] {
                for limit in ["under fifteen lines", "200자", "불릿 두세 개"] {
                    assert!(!prompt.contains(limit), "{}: {limit}", agent.name);
                }
                assert!(prompt.contains("한국어"));
            }
        }
    }
}
