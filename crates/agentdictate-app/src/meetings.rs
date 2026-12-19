//! Saved meeting notes, read for the Meetings page in the settings window.

use std::path::{Path, PathBuf};

use agentdictate_core::{EmailDraft, MeetingNotes, parse_meeting_notes, with_follow_up};
use agentdictate_ui::{MeetingDetailViewModel, MeetingNoteViewModel};

/// Saved meetings, newest first. Notes files start with their date and time,
/// so names sort chronologically.
pub(crate) fn scan(folder: &Path) -> Vec<MeetingNoteViewModel> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_notes_file(name))
        .collect();
    names.sort_unstable_by(|left, right| right.cmp(left));
    names
        .into_iter()
        .filter_map(|name| {
            let markdown = std::fs::read_to_string(folder.join(&name)).ok()?;
            let mut notes = parse_meeting_notes(&markdown);
            if notes.title.is_empty() {
                notes.title = name.trim_end_matches(".md").to_owned();
            }
            Some(MeetingNoteViewModel::from_notes(name, &notes).with_search_text(&markdown))
        })
        .collect()
}

/// One saved meeting's notes, or `None` when the file is gone.
pub(crate) fn open(folder: &Path, id: &str) -> Option<MeetingDetailViewModel> {
    let path = note_path(folder, id)?;
    let markdown = std::fs::read_to_string(&path).ok()?;
    let mut detail = MeetingDetailViewModel::from_notes(id, parse_meeting_notes(&markdown));
    detail.summary_pending = summary_is_being_written(&path);
    Some(detail)
}

/// How long a meeting's summary is believed to be on its way. The copilot
/// gives up on it sooner; one that was killed leaves its marker behind.
const SUMMARY_WAIT: std::time::Duration = std::time::Duration::from_secs(4 * 60);

/// The file beside a meeting's notes that says its summary is being
/// written. The copilot makes it as it opens the meeting on the Meetings
/// page and takes it away once the summary is in the notes.
pub(crate) fn summary_marker(notes: &Path) -> PathBuf {
    let mut name = notes.file_name().unwrap_or_default().to_os_string();
    name.push(".writing");
    notes.with_file_name(name)
}

fn summary_is_being_written(notes: &Path) -> bool {
    std::fs::metadata(summary_marker(notes))
        .and_then(|marker| marker.modified())
        .is_ok_and(|written| written.elapsed().is_ok_and(|age| age < SUMMARY_WAIT))
}

/// A saved meeting's follow-up email as a draft, or `None` when the meeting
/// has none.
pub(crate) fn email_draft(folder: &Path, id: &str) -> Option<EmailDraft> {
    let notes = parse_meeting_notes(&std::fs::read_to_string(note_path(folder, id)?).ok()?);
    let email = notes.follow_up?;
    Some(EmailDraft::from_follow_up(&email, &notes.title))
}

/// One saved meeting's notes as parsed, or `None` when the file is gone.
pub(crate) fn read(folder: &Path, id: &str) -> Option<MeetingNotes> {
    let markdown = std::fs::read_to_string(note_path(folder, id)?).ok()?;
    Some(parse_meeting_notes(&markdown))
}

/// Adds a follow-up email to a saved meeting's notes file. The file is read
/// again here, as it may have changed while the email was written.
pub(crate) fn add_follow_up(folder: &Path, id: &str, email: &str) -> std::io::Result<()> {
    let path = note_path(folder, id)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such meeting"))?;
    let markdown = std::fs::read_to_string(&path)?;
    if parse_meeting_notes(&markdown).follow_up.is_some() {
        return Ok(());
    }
    std::fs::write(path, with_follow_up(&markdown, email))
}

/// Ticks or unticks the `index`th thing the user promised in a meeting, in
/// its notes file.
pub(crate) fn set_promise(
    folder: &Path,
    id: &str,
    index: usize,
    done: bool,
) -> std::io::Result<()> {
    let missing = || std::io::Error::new(std::io::ErrorKind::NotFound, "no such commitment");
    let path = note_path(folder, id).ok_or_else(missing)?;
    let markdown = std::fs::read_to_string(&path)?;
    let mut in_section = false;
    let mut seen = 0;
    let mut changed = false;
    let lines: Vec<String> = markdown
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("## ") {
                in_section = trimmed == agentdictate_core::PROMISES_HEADING;
                return line.to_owned();
            }
            let is_item = ["- [ ]", "- [x]", "- [X]"]
                .iter()
                .any(|mark| trimmed.starts_with(mark));
            if !in_section || !is_item {
                return line.to_owned();
            }
            seen += 1;
            if seen - 1 != index {
                return line.to_owned();
            }
            changed = true;
            let rest = &trimmed[5..];
            format!("- [{}]{rest}", if done { 'x' } else { ' ' })
        })
        .collect();
    if !changed {
        return Err(missing());
    }
    let mut contents = lines.join("\n");
    contents.push('\n');
    std::fs::write(path, contents)
}

/// The notes file for a meeting id. Ids are plain file names in the folder,
/// never paths, so a crafted id cannot reach other files.
pub(crate) fn note_path(folder: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.contains(['/', '\\', ':']) && id != "." && id != "..";
    (plain && is_notes_file(id)).then(|| folder.join(id))
}

fn is_notes_file(name: &str) -> bool {
    !name.starts_with('.')
        && Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// Moves a file to the Recycle Bin, where the user can restore it.
#[cfg(windows)]
pub(crate) fn recycle(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    // The list of files ends with an empty name.
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        ..SHFILEOPSTRUCTW::default()
    };
    // SAFETY: `operation` points at `from`, a double-null-terminated path
    // list that outlives the call; no target or name mappings are used.
    let status = unsafe { SHFileOperationW(&mut operation) };
    if status != 0 || operation.fAnyOperationsAborted != 0 {
        return Err(std::io::Error::other(format!(
            "the file could not be moved to the Recycle Bin (code {status})"
        )));
    }
    Ok(())
}

/// Moves a file to the desktop trash, where the user can restore it.
#[cfg(not(windows))]
pub(crate) fn recycle(path: &Path) -> std::io::Result<()> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| std::io::Error::other("no trash folder"))?;
    let trash = data.join("Trash").join("files");
    std::fs::create_dir_all(&trash)?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("not a file"))?;
    std::fs::rename(path, trash.join(name))
}

/// Opens a link, such as a `mailto:` draft, with its default app.
pub(crate) fn open_link(link: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

        let wide = |value: &str| value.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (operation, target) = (wide("open"), wide(link));
        // SAFETY: both strings are null-terminated and outlive the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        if result as usize <= 32 {
            return Err(std::io::Error::other(
                "no mail app is set up to open email drafts",
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(link)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(drop)
    }
}

/// Opens a folder in the file manager, or a file in its default app.
pub(crate) fn reveal(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(not(windows))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use agentdictate_core::{Speaker, TranscriptLine, meeting_notes_markdown};

    use super::*;

    fn save(folder: &Path, name: &str, title: &str, summary: Option<&str>) {
        let markdown = meeting_notes_markdown(
            title,
            "2026-10-13 09:00",
            65_000,
            summary,
            &[TranscriptLine {
                id: 1,
                speaker: Speaker::Them,
                text: "Hello".into(),
                at_ms: 0,
                voice: None,
            }],
            &agentdictate_core::VoiceNames::new(),
            &[],
        );
        std::fs::write(folder.join(name), markdown).unwrap();
    }

    #[test]
    fn a_meeting_whose_summary_is_on_its_way_says_so_until_it_arrives() {
        let folder = tempfile::tempdir().unwrap();
        let id = "2026-10-13 0900 Pilot planning.md";
        save(folder.path(), id, "Pilot planning", None);
        assert!(!open(folder.path(), id).unwrap().summary_pending);
        // The copilot marks the notes as it opens them on the page.
        let marker = summary_marker(&folder.path().join(id));
        std::fs::write(&marker, b"").unwrap();
        let pending = open(folder.path(), id).unwrap();
        assert!(pending.summary_pending);
        // Nothing is sent on or written again until the summary is in.
        assert!(!pending.can_write_email());
        // The marker is not a meeting.
        assert_eq!(scan(folder.path()).len(), 1);
        std::fs::remove_file(&marker).unwrap();
        let ready = open(folder.path(), id).unwrap();
        assert!(!ready.summary_pending);
        assert!(ready.can_write_email());
    }

    #[test]
    fn meetings_are_listed_newest_first_and_opened_by_name() {
        let folder = tempfile::tempdir().unwrap();
        save(
            folder.path(),
            "2026-10-12 1500 Hiring sync.md",
            "Hiring sync",
            None,
        );
        save(
            folder.path(),
            "2026-10-13 0900 Pilot planning.md",
            "Pilot planning",
            Some("Agreed on a pilot.\n\n**Follow-up email**\nHi Sam,"),
        );
        std::fs::write(folder.path().join("notes.txt"), "not a meeting").unwrap();
        let notes = scan(folder.path());
        let titles: Vec<&str> = notes.iter().map(|note| note.title.as_str()).collect();
        assert_eq!(titles, ["Pilot planning", "Hiring sync"]);
        // Search covers the whole notes, transcript included.
        assert!(notes[0].matches("pilot hello"));
        assert!(!notes[1].matches("pilot"));
        assert_eq!(notes[0].overview, "Agreed on a pilot.");
        assert_eq!(notes[0].metadata(), "2026-10-13 09:00 \u{00b7} 1:05");
        let detail = open(folder.path(), &notes[0].id).unwrap();
        assert_eq!(detail.follow_up.as_deref(), Some("Hi Sam,"));
        assert!(detail.transcript.contains("Hello"));
        assert!(open(folder.path(), "missing.md").is_none());
        let draft = email_draft(folder.path(), &notes[0].id).unwrap();
        assert_eq!(draft.subject, "Follow-up: Pilot planning");
        assert_eq!(draft.body, "Hi Sam,");
        assert!(email_draft(folder.path(), &notes[1].id).is_none());
        assert!(scan(&folder.path().join("absent")).is_empty());
    }

    #[test]
    fn meeting_ids_never_leave_the_folder() {
        let folder = Path::new("C:/meetings");
        assert!(note_path(folder, "2026-10-13 0900 Pilot.md").is_some());
        assert!(note_path(folder, "../secrets.md").is_none());
        assert!(note_path(folder, "..\\secrets.md").is_none());
        assert!(note_path(folder, "C:secrets.md").is_none());
        assert!(note_path(folder, "notes.txt").is_none());
    }

    #[test]
    fn a_commitment_is_ticked_off_in_its_notes_file() {
        use agentdictate_core::{NotesExtras, meeting_notes_with};

        let folder = tempfile::tempdir().unwrap();
        let markdown = meeting_notes_with(
            "Renewal",
            "2026-11-03 09:00",
            60_000,
            Some("They will renew.\n\n**Action items**\n- [ ] not a commitment of yours"),
            &[],
            &agentdictate_core::VoiceNames::new(),
            &[],
            &NotesExtras {
                promises: vec!["Send the contract".into(), "Share the deck".into()],
                ..NotesExtras::default()
            },
        );
        let id = "2026-11-03 0900 Renewal.md";
        std::fs::write(folder.path().join(id), markdown).unwrap();
        set_promise(folder.path(), id, 1, true).unwrap();
        let notes = scan(folder.path());
        assert_eq!(
            notes[0].promises,
            [
                ("Send the contract".to_owned(), false),
                ("Share the deck".to_owned(), true)
            ]
        );
        // The summary's own checkbox is left alone.
        let saved = std::fs::read_to_string(folder.path().join(id)).unwrap();
        assert!(saved.contains("- [ ] not a commitment of yours"));
        set_promise(folder.path(), id, 1, false).unwrap();
        assert!(!scan(folder.path())[0].promises[1].1);
        assert!(set_promise(folder.path(), id, 5, true).is_err());
        assert!(set_promise(folder.path(), "../other.md", 0, true).is_err());
    }
}
