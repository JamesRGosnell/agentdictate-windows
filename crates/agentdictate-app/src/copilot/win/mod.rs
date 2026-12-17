//! Windows platform services for the meeting copilot.

pub(crate) mod audio;
pub(crate) mod comms_mic;
pub(crate) mod desktop;
pub(crate) mod host;
pub(crate) mod hotkeys;
pub(crate) mod instance;
pub(crate) mod replay;
pub(crate) mod signals;
pub(crate) mod tray;

use super::engine::{AudioControl, AudioSink, CallShot, Platform};

pub(crate) struct WindowsPlatform;

impl Platform for WindowsPlatform {
    fn start_audio(
        &self,
        microphone: bool,
        system_audio: bool,
        sink: AudioSink,
    ) -> Result<Box<dyn AudioControl>, String> {
        if let Some(path) = std::env::var_os(replay::REPLAY_VARIABLE) {
            return replay::ReplayAudio::start(path.into(), sink)
                .map(|replay| Box::new(replay) as Box<dyn AudioControl>);
        }
        audio::WasapiCapture::start(microphone, system_audio, sink)
            .map(|capture| Box::new(capture) as Box<dyn AudioControl>)
    }

    fn capture_screen(&self) -> Result<Vec<u8>, String> {
        desktop::capture_primary_jpeg()
    }

    fn capture_call_window(&self) -> Result<CallShot, String> {
        desktop::capture_call_window()
    }

    fn meeting_signal(&self) -> Option<String> {
        let signal = super::meeting::classify(
            &signals::active_microphone_apps(),
            &signals::window_titles(),
        );
        signal.in_meeting.then_some(signal.reason)
    }

    fn copy_text(&self, text: &str) {
        desktop::copy_text(text);
    }

    fn open(&self, target: &str) {
        desktop::open(target);
    }

    fn open_meeting(&self, notes_file: &str) -> bool {
        let opened = std::env::current_exe().and_then(|executable| {
            std::process::Command::new(executable.with_file_name("agentdictate.exe"))
                .args(["--route", "meetings", "--meeting", notes_file])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        });
        match opened {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(%error, "the finished meeting could not be opened");
                false
            }
        }
    }
}
