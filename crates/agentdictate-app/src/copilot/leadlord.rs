//! Sends a saved meeting to Leadlord HQ, through the HQ CLI's
//! `meeting import`, when the user asks for it. HQ writes the recap, posts it
//! in Discord, and updates the company Brain from it.

use std::{io::Write, time::Duration};

use agentdictate_core::{CopilotSettings, MeetingNotes, Speaker};
use chrono::{Local, NaiveDateTime, TimeZone};
use serde_json::{Value, json};

use super::brain::{configured_command, run};

/// HQ's own calls give up after a minute.
const SEND_TIMEOUT: Duration = Duration::from_secs(90);

/// Sends the meeting saved as `id`. `account_name` names the user when their
/// settings do not.
pub(crate) fn send(
    settings: &CopilotSettings,
    account_name: &str,
    id: &str,
    notes: &MeetingNotes,
) -> Result<(), String> {
    let entry = settings.leadlord_brain_cli.trim();
    if entry.is_empty() {
        return Err("Set up Leadlord in Settings, under Meeting Copilot, first.".into());
    }
    let user = match settings.user_name.trim() {
        "" => account_name.trim(),
        name => name,
    };
    // Removed when it goes out of scope: it holds the whole conversation.
    let mut file = tempfile::Builder::new()
        .prefix("agentdictate-meeting-")
        .suffix(".json")
        .tempfile()
        .map_err(|error| format!("The meeting could not be prepared: {error}."))?;
    file.write_all(import_file(id, notes, user)?.to_string().as_bytes())
        .map_err(|error| format!("The meeting could not be prepared: {error}."))?;
    let file = file.into_temp_path();
    let path = file.to_string_lossy().into_owned();
    let mut command = configured_command(
        entry,
        &settings.leadlord_bws_access_token,
        &["meeting", "import", "--file", &path, "--json"],
    );
    command.stderr(std::process::Stdio::piped());
    let finished = run(command, SEND_TIMEOUT).map_err(|error| format!("{error:#}"))?;
    if finished.status.success() {
        tracing::info!("meeting sent to Leadlord HQ");
        return Ok(());
    }
    let code = finished.status.code();
    tracing::warn!(?code, "Leadlord HQ did not take the meeting");
    Err(refusal(code, &String::from_utf8_lossy(&finished.stderr)))
}

/// What the HQ CLI's failure means for the user.
fn refusal(code: Option<i32>, stderr: &str) -> String {
    if stderr.contains("ClankerlordMeetingAlreadyImported") {
        "HQ already has this meeting, from before its notes changed.".into()
    } else if stderr.contains("ClankerlordMeetingDeleted") {
        "This meeting was deleted in HQ, so it can't be sent again.".into()
    } else if stderr.contains("is not a meeting import") {
        "HQ could not read this meeting's transcript.".into()
    } else if code == Some(2) {
        "This computer's copy of Leadlord is too old to send meetings. Update it, then try again."
            .into()
    } else if code == Some(6) {
        "Leadlord's sign-in is missing. Check its Bitwarden access token in Settings.".into()
    } else {
        "Leadlord HQ could not be reached, or refused the meeting. Try again in a moment.".into()
    }
}

/// The meeting as `meeting import` reads it. One notes file is one meeting in
/// HQ, however often it is sent.
fn import_file(id: &str, notes: &MeetingNotes, user: &str) -> Result<Value, String> {
    let started = NaiveDateTime::parse_from_str(&notes.started, "%Y-%m-%d %H:%M")
        .ok()
        .and_then(|started| Local.from_local_datetime(&started).earliest())
        .ok_or("These notes don't say when the meeting started.")?
        .timestamp_millis();
    let mut spoken = notes.spoken_lines();
    if spoken.is_empty() {
        return Err("Nothing was said in this meeting.".into());
    }
    spoken.sort_by_key(|line| line.at_ms);
    let last = spoken.last().map_or(0, |line| line.at_ms);
    // The length is rounded down to a second, so it can fall on the last line.
    let length = notes.duration_ms().unwrap_or(0).max(last + 1_000);
    let lines: Vec<Value> = spoken
        .iter()
        .map(|line| {
            let speaker = if line.speaker == Speaker::Me.display() && !user.is_empty() {
                user
            } else {
                &line.speaker
            };
            json!({ "startedAtMillis": line.at_ms, "speaker": speaker, "text": line.text })
        })
        .collect();
    Ok(json!({
        "schemaVersion": 1,
        "importKey": format!("agentdictate:{id}"),
        "startedAt": started,
        "endedAt": started + length as i64,
        "lines": lines,
    }))
}

#[cfg(test)]
mod tests {
    use agentdictate_core::parse_meeting_notes;

    use super::*;

    const NOTES: &str = "# Pilot\n\n- **Started:** 2026-12-02 16:00\n- **Duration:** 1:01:05\n\n## Summary\n\nAgreed.\n\n## Transcript\n\n**[0:00] Them A:** I saw your site.\n\n**[0:07] You:** Thanks: it's new.\n\n**[1:01:05] Dana Whitfield:** Talk in January.\n\n";

    #[test]
    fn a_saved_meeting_becomes_an_import_file() {
        let file = import_file(
            "2026-12-02 1600 Pilot.md",
            &parse_meeting_notes(NOTES),
            "James",
        )
        .unwrap();
        let started = Local
            .with_ymd_and_hms(2026, 12, 2, 16, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            file,
            json!({
                "schemaVersion": 1,
                "importKey": "agentdictate:2026-12-02 1600 Pilot.md",
                "startedAt": started,
                // A second past the last line, which began as the meeting ended.
                "endedAt": started + 3_666_000,
                "lines": [
                    { "startedAtMillis": 0, "speaker": "Them A", "text": "I saw your site." },
                    { "startedAtMillis": 7_000, "speaker": "James", "text": "Thanks: it's new." },
                    { "startedAtMillis": 3_665_000, "speaker": "Dana Whitfield", "text": "Talk in January." },
                ],
            })
        );
    }

    #[test]
    fn a_meeting_without_words_or_a_start_is_not_sent() {
        for (notes, reason) in [
            (
                "# Pilot\n\n- **Started:** 2026-12-02 16:00\n\n## Transcript\n\n_No speech was transcribed._\n",
                "Nothing was said",
            ),
            (
                "# Pilot\n\n## Transcript\n\n**[0:00] Them:** Hello\n",
                "when the meeting started",
            ),
        ] {
            assert!(
                import_file("a.md", &parse_meeting_notes(notes), "James")
                    .unwrap_err()
                    .contains(reason)
            );
        }
        assert!(
            send(
                &CopilotSettings::default(),
                "James",
                "a.md",
                &parse_meeting_notes(NOTES)
            )
            .unwrap_err()
            .contains("Set up Leadlord")
        );
    }

    #[test]
    fn a_refusal_says_what_to_do() {
        for (code, stderr, says) in [
            (
                1,
                "HQ refused clankerlord/meeting_import:importMeeting: ClankerlordMeetingAlreadyImported.",
                "already has this meeting",
            ),
            (
                1,
                "HQ refused clankerlord/meeting_import:importMeeting: ClankerlordMeetingDeleted.",
                "deleted in HQ",
            ),
            (
                2,
                "Usage: pnpm run hq <area> <command> [options]",
                "too old",
            ),
            (6, "no BWS token", "sign-in is missing"),
            (1, "fetch failed", "could not be reached"),
        ] {
            assert!(refusal(Some(code), stderr).contains(says), "{stderr}");
        }
    }
}
