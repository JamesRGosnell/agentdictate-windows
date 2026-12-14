//! The prepared meeting on disk, and turning what the user pasted into it.
//!
//! The main window writes the plan and the copilot's own process reads it
//! and records progress, so the file is the one place both agree on.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use agentdictate_core::{
    CopilotEffort, CopilotSettings, MeetingPlan, PLAN_SOURCE_CHARS, parse_plan,
    plan_prepare_system_prompt, plan_prepare_user_prompt,
};
use agentdictate_runtime::write_atomic;

use super::providers::{AnswerProvider, AnswerRequest, complete_document};

pub(crate) const MEETING_PLAN_FILE: &str = "meeting-plan.json";

const PREPARE_MAX_TOKENS: u32 = 6_000;

#[must_use]
pub(crate) fn plan_path(config_file: &Path) -> PathBuf {
    config_file.with_file_name(MEETING_PLAN_FILE)
}

/// The saved plan; a missing or damaged file is no plan.
#[must_use]
pub(crate) fn load(path: &Path) -> Option<MeetingPlan> {
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&contents)
        .map_err(|error| tracing::warn!(%error, "the meeting plan is unreadable"))
        .ok()
}

pub(crate) fn save(path: &Path, plan: &MeetingPlan) -> std::io::Result<()> {
    let mut contents = serde_json::to_string_pretty(plan).map_err(std::io::Error::other)?;
    contents.push('\n');
    write_atomic(path, contents.as_bytes(), 0o600)
}

/// Removes the plan; one that is already gone is fine.
pub(crate) fn clear(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Turns what the user pasted into a plan with their instant model.
pub(crate) fn prepare(
    provider: &dyn AnswerProvider,
    settings: &CopilotSettings,
    source: &str,
) -> Result<MeetingPlan, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("Paste your questions first.".into());
    }
    if source.chars().count() > PLAN_SOURCE_CHARS {
        return Err(
            "That is too long to prepare from. Keep the questions here, and put documents in the knowledge folder."
                .into(),
        );
    }
    let request = AnswerRequest {
        system: plan_prepare_system_prompt().to_owned(),
        user: plan_prepare_user_prompt(source, &settings.profile),
        image_jpeg: None,
        model: settings.fast_model(),
        effort: CopilotEffort::Low,
        web_search: false,
        max_output_tokens: PREPARE_MAX_TOKENS,
        cache_key: "agentdictate-plan".into(),
    };
    let reply = complete_document(provider, &request, &AtomicBool::new(false))?;
    parse_plan(&reply, source, &uuid::Uuid::new_v4().to_string()).ok_or_else(|| {
        "No questions were found in that text. Try listing them one per line.".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copilot::stream::StreamEvent;

    struct Replies(&'static str);

    impl AnswerProvider for Replies {
        fn stream(
            &self,
            _request: &AnswerRequest,
            _cancel: &AtomicBool,
            sink: &mut dyn FnMut(StreamEvent),
        ) -> Result<(), String> {
            sink(StreamEvent::Text(self.0.into()));
            sink(StreamEvent::Done);
            Ok(())
        }
    }

    #[test]
    fn a_prepared_plan_survives_on_disk_until_cleared() {
        let directory = tempfile::tempdir().unwrap();
        let path = plan_path(&directory.path().join("config.json"));
        assert!(load(&path).is_none());
        let settings = CopilotSettings::default();
        let plan = prepare(
            &Replies(
                r#"{"title":"Vanta","questions":[{"label":"Cost","ask":"What is it all in?"}]}"#,
            ),
            &settings,
            " 1. cost? ",
        )
        .unwrap();
        assert_eq!(plan.source, "1. cost?");
        save(&path, &plan).unwrap();
        assert_eq!(load(&path), Some(plan));
        clear(&path).unwrap();
        clear(&path).unwrap();
        assert!(load(&path).is_none());
        std::fs::write(&path, "{broken").unwrap();
        assert!(load(&path).is_none());
    }

    #[test]
    fn text_without_questions_is_turned_down() {
        let settings = CopilotSettings::default();
        assert!(prepare(&Replies("{}"), &settings, "  ").is_err());
        assert!(prepare(&Replies(r#"{"questions":[]}"#), &settings, "hello").is_err());
        assert!(
            prepare(
                &Replies("{}"),
                &settings,
                &"a".repeat(PLAN_SOURCE_CHARS + 1)
            )
            .is_err()
        );
    }
}
