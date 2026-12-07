use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{Arc, Condvar, Mutex},
};

const MAX_PENDING_UPDATES: usize = 64;

#[derive(Default)]
struct WriterState {
    updates: VecDeque<Vec<u8>>,
    latest_waveform: Option<Vec<u8>>,
    closing: bool,
    closed: bool,
}

/// Non-blocking stdin writer for the overlay helper child process.
///
/// Lifecycle [`OverlayUpdate`] frames are delivered in FIFO order on their own
/// queue while high-frequency waveform frames occupy a single latest-wins slot,
/// so waveform traffic can never crowd out state transitions or block the
/// overlay supervisor if the helper pauses or hangs.
pub(super) struct OverlayInputWriter {
    state: Arc<(Mutex<WriterState>, Condvar)>,
}

impl OverlayInputWriter {
    pub(super) fn spawn<W: Write + Send + 'static>(mut writer: W) -> io::Result<Self> {
        let state = Arc::new((Mutex::new(WriterState::default()), Condvar::new()));
        let worker_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("agentdictate-overlay-writer".into())
            .spawn(move || {
                let (lock, condvar) = &*worker_state;
                loop {
                    let next_frame = {
                        let mut guard = match lock.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        while guard.updates.is_empty()
                            && guard.latest_waveform.is_none()
                            && !guard.closing
                        {
                            guard = match condvar.wait(guard) {
                                Ok(guard) => guard,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                        }
                        if guard.closed {
                            break;
                        }
                        if let Some(frame) = guard.updates.pop_front() {
                            Some(frame)
                        } else if let Some(frame) = guard.latest_waveform.take() {
                            Some(frame)
                        } else {
                            // `closing` is set and all queued updates have been drained.
                            guard.closed = true;
                            break;
                        }
                    };

                    if let Some(frame) = next_frame
                        && (writer.write_all(&frame).is_err() || writer.flush().is_err())
                    {
                        let mut guard = match lock.lock() {
                            Ok(guard) => guard,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        guard.updates.clear();
                        guard.latest_waveform = None;
                        guard.closed = true;
                        break;
                    }
                }
            })?;
        Ok(Self { state })
    }

    pub(super) fn push_update(&self, frame: Vec<u8>) -> io::Result<()> {
        let (lock, condvar) = &*self.state;
        let mut guard = lock
            .lock()
            .map_err(|_| io::Error::other("overlay writer lock poisoned"))?;
        if guard.closed || guard.closing {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "overlay writer is closed",
            ));
        }
        if guard.updates.len() >= MAX_PENDING_UPDATES {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "overlay writer queue overflowed",
            ));
        }
        guard.updates.push_back(frame);
        condvar.notify_one();
        Ok(())
    }

    pub(super) fn push_waveform(&self, frame: Vec<u8>) {
        let (lock, condvar) = &*self.state;
        let Ok(mut guard) = lock.lock() else {
            return;
        };
        if guard.closed || guard.closing {
            return;
        }
        guard.latest_waveform = Some(frame);
        condvar.notify_one();
    }

    pub(super) fn finish(&self) {
        let (lock, condvar) = &*self.state;
        let Ok(mut guard) = lock.lock() else {
            return;
        };
        guard.closing = true;
        condvar.notify_one();
    }

    pub(super) fn abort(&self) {
        let (lock, condvar) = &*self.state;
        let Ok(mut guard) = lock.lock() else {
            return;
        };
        guard.updates.clear();
        guard.latest_waveform = None;
        guard.closing = true;
        guard.closed = true;
        condvar.notify_one();
    }
}

impl Drop for OverlayInputWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct RecordingWriter {
        chunks: mpsc::Sender<Vec<u8>>,
        block_first: Option<mpsc::Receiver<()>>,
    }

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(gate) = self.block_first.take() {
                let _ = gate.recv();
            }
            self.chunks
                .send(buf.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn updates_are_prioritized_and_waveforms_coalesce_to_latest() {
        let (chunk_tx, chunk_rx) = mpsc::channel();
        let (unblock_tx, unblock_rx) = mpsc::channel();
        let writer = OverlayInputWriter::spawn(RecordingWriter {
            chunks: chunk_tx,
            block_first: Some(unblock_rx),
        })
        .expect("writer should spawn");

        writer
            .push_update(b"u1\n".to_vec())
            .expect("first update should enqueue");
        // Let the worker pick up u1 and block in write().
        std::thread::sleep(std::time::Duration::from_millis(20));
        writer.push_waveform(b"w1\n".to_vec());
        writer.push_waveform(b"w2\n".to_vec());
        writer.push_waveform(b"w3\n".to_vec());
        writer
            .push_update(b"u2\n".to_vec())
            .expect("second update should never be blocked by waveform traffic");
        writer.finish();
        unblock_tx.send(()).expect("unblock writer");

        let mut received = Vec::new();
        while let Ok(chunk) = chunk_rx.recv_timeout(std::time::Duration::from_secs(2)) {
            received.push(String::from_utf8(chunk).expect("utf8"));
        }
        assert_eq!(received, vec!["u1\n", "u2\n", "w3\n"]);
    }
}
