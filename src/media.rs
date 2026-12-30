use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::state::{MediaCmd, MediaInfo, SharedState};

pub fn run_media_worker(
    shared: Arc<Mutex<SharedState>>,
    cmd_rx: Receiver<MediaCmd>,
    ctx: egui::Context,
) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let should_uninit = com_hr.is_ok();

    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.join())
    {
        Ok(m) => m,
        Err(_) => {
            if should_uninit {
                unsafe { CoUninitialize() };
            }
            return;
        }
    };

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let Ok(session) = manager.GetCurrentSession() {
                match cmd {
                    MediaCmd::Prev => {
                        let _ = session.TrySkipPreviousAsync().and_then(|op| op.join());
                    }
                    MediaCmd::PlayPause => {
                        let _ = session.TryTogglePlayPauseAsync().and_then(|op| op.join());
                    }
                    MediaCmd::Next => {
                        let _ = session.TrySkipNextAsync().and_then(|op| op.join());
                    }
                }
            }
        }

        let info = manager.GetCurrentSession().ok().and_then(|session| {
            let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
            let playback = session.GetPlaybackInfo().ok()?;
            let status = playback.PlaybackStatus().ok()?;
            let source_app = session
                .SourceAppUserModelId()
                .map(|s| s.to_string())
                .unwrap_or_default();

            Some(MediaInfo {
                title: props.Title().map(|s| s.to_string()).unwrap_or_default(),
                artist: props.Artist().map(|s| s.to_string()).unwrap_or_default(),
                source_app,
                is_playing: status
                    == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing,
            })
        });

        if let Ok(mut state) = shared.lock() {
            state.media = info;
        }
        ctx.request_repaint();

        thread::sleep(Duration::from_millis(400));
    }
}
