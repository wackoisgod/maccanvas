use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, atomic::Ordering},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use native_hevc::{Decoder, DisplayFrame, FfmpegDecoder};

use crate::{error::Result, telemetry::Counters};

use super::{failed, rtp::Unit};

// A reference picture cannot be dropped while retaining the pictures after it.
// Bound the delay and memory, then let the session request a fresh keyframe.
const MAX_QUEUED_PICTURES: usize = 8;
const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONVERSION_INTERVAL: Duration = Duration::from_millis(65);

#[derive(Clone, Copy)]
pub(super) enum Backend {
    Libde265,
    Ffmpeg,
}

impl Backend {
    pub fn selected() -> Self {
        if std::env::var("MACCANVAS_VIDEO_DECODER").as_deref() == Ok("ffmpeg") {
            Self::Ffmpeg
        } else {
            Self::Libde265
        }
    }

    pub fn check(self) -> Result<()> {
        match self {
            Self::Libde265 => Ok(()),
            Self::Ffmpeg => FfmpegDecoder::check_available().map_err(failed),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Libde265 => "libde265",
            Self::Ffmpeg => "ffmpeg",
        }
    }

    pub fn counter(self) -> i32 {
        match self {
            Self::Libde265 => 3,
            Self::Ffmpeg => 4,
        }
    }
}

enum DecodeContext {
    Libde265(Decoder),
    Ffmpeg(FfmpegDecoder),
}

impl DecodeContext {
    fn new(backend: Backend) -> native_hevc::Result<Self> {
        match backend {
            Backend::Libde265 => Decoder::new().map(Self::Libde265),
            Backend::Ffmpeg => FfmpegDecoder::new().map(Self::Ffmpeg),
        }
    }

    fn decode(
        &mut self,
        unit: &Unit,
        convert: bool,
        viewport: Option<(u32, u32)>,
    ) -> native_hevc::Result<(u64, Option<DisplayFrame>)> {
        match self {
            Self::Libde265(decoder) if convert => {
                let mut frames = decoder.push(&unit.annex_b, unit.timestamp)?;
                Ok((
                    frames.len() as u64,
                    frames.pop().map(|decoded| DisplayFrame {
                        source: (decoded.width, decoded.height),
                        decoded,
                    }),
                ))
            }
            Self::Libde265(decoder) => Ok((decoder.advance(&unit.annex_b, unit.timestamp)?, None)),
            Self::Ffmpeg(decoder) => {
                decoder.decode_for_display(&unit.annex_b, unit.timestamp, convert, viewport)
            }
        }
    }
}

#[derive(Default)]
struct State {
    generation: u64,
    input: VecDeque<Unit>,
    input_bytes: usize,
    output: Option<Result<Picture>>,
    decoded: u64,
    decode_micros: u64,
    stopped: bool,
}

pub(super) struct Output {
    pub frame: Result<Picture>,
    pub decoded: u64,
    pub decode_micros: u64,
}

pub(super) struct Picture {
    pub frame: DisplayFrame,
    pub assembled_at: Option<Instant>,
}

pub(super) struct SoftwareDecoder {
    shared: Arc<(Mutex<State>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl SoftwareDecoder {
    pub fn new(backend: Backend, counters: Arc<Counters>) -> Result<Self> {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let worker_state = shared.clone();
        let worker = thread::Builder::new()
            .name("hevc-software-decode".into())
            .spawn(move || run(&worker_state, backend, &counters))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub fn queue(&self, unit: Unit) -> Result<bool> {
        let (lock, ready) = &*self.shared;
        let mut state = lock
            .lock()
            .map_err(|_| failed("software decoder queue failed"))?;
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return Err(failed("software decoder stopped unexpectedly"));
        }
        let bytes = state.input_bytes + unit.annex_b.len();
        if state.input.len() >= MAX_QUEUED_PICTURES || bytes > MAX_QUEUED_BYTES {
            return Ok(false);
        }
        state.input_bytes = bytes;
        state.input.push_back(unit);
        ready.notify_one();
        Ok(true)
    }

    pub fn reset(&self) -> Result<()> {
        let mut state = self
            .shared
            .0
            .lock()
            .map_err(|_| failed("software decoder queue failed"))?;
        state.generation += 1;
        state.input.clear();
        state.input_bytes = 0;
        state.output = None;
        state.decoded = 0;
        state.decode_micros = 0;
        Ok(())
    }

    pub fn take(&self) -> Result<Option<Output>> {
        let mut state = self
            .shared
            .0
            .lock()
            .map_err(|_| failed("software decoder queue failed"))?;
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return Err(failed("software decoder stopped unexpectedly"));
        }
        Ok(state.output.take().map(|frame| Output {
            frame,
            decoded: std::mem::take(&mut state.decoded),
            decode_micros: std::mem::take(&mut state.decode_micros),
        }))
    }
}

impl Drop for SoftwareDecoder {
    fn drop(&mut self) {
        let mut state = self
            .shared
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.stopped = true;
        drop(state);
        self.shared.1.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(shared: &(Mutex<State>, Condvar), backend: Backend, counters: &Counters) {
    let (lock, ready) = shared;
    let mut decoder = None;
    let mut generation = None;
    let mut last_conversion: Option<Instant> = None;
    let mut timestamps = VecDeque::with_capacity(32);
    loop {
        let Ok(state) = lock.lock() else { return };
        let Ok(mut state) = ready.wait_while(state, |state| {
            !state.stopped
                && (state.input.is_empty() || state.output.as_ref().is_some_and(Result::is_err))
        }) else {
            return;
        };
        if state.stopped {
            return;
        }
        let Some(unit) = state.input.pop_front() else {
            continue;
        };
        state.input_bytes -= unit.annex_b.len();
        let current = state.generation;
        let backlogged = state.input.len() > 1;
        drop(state);

        if generation != Some(current) {
            decoder = None;
            generation = Some(current);
            last_conversion = None;
            timestamps.clear();
        }
        if timestamps.len() == 32 {
            timestamps.pop_front();
        }
        timestamps.push_back((unit.timestamp, unit.assembled_at));
        let start = Instant::now();
        let convert = !backlogged
            || last_conversion.is_none_or(|last| start - last >= MAX_CONVERSION_INTERVAL);
        let result: native_hevc::Result<_> = (|| {
            if decoder.is_none() {
                decoder = Some(DecodeContext::new(backend)?);
            }
            let decoder = decoder.as_mut().expect("initialized decoder");
            let viewport = counters.video_viewport.load(Ordering::Relaxed);
            let viewport = (viewport != 0).then_some(((viewport >> 32) as u32, viewport as u32));
            decoder.decode(&unit, convert, viewport)
        })();

        let Ok(mut state) = lock.lock() else { return };
        if state.generation != current {
            continue;
        }
        state.decode_micros += start.elapsed().as_micros() as u64;
        match result {
            Ok((decoded, frame)) => {
                state.decoded += decoded;
                counters.video_decoded.fetch_add(decoded, Ordering::Relaxed);
                if let Some(frame) = frame {
                    if frame.source != (frame.decoded.width, frame.decoded.height) {
                        counters.video_planar_fits.fetch_add(1, Ordering::Relaxed);
                    }
                    let assembled_at = timestamps
                        .iter()
                        .position(|&(pts, _)| pts == frame.decoded.pts)
                        .and_then(|index| timestamps.remove(index))
                        .map(|(_, time)| time);
                    last_conversion = Some(start);
                    state.output = Some(Ok(Picture {
                        frame,
                        assembled_at,
                    }));
                }
            }
            Err(error) => {
                state.output = Some(Err(failed(error)));
                state.input.clear();
                state.input_bytes = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_discards_old_results_and_restarts_decoding() {
        let decoder = SoftwareDecoder::new(Backend::Libde265, Counters::new()).unwrap();
        let picture = |timestamp| Unit {
            annex_b: include_bytes!("../../crates/native-hevc/tests/data/pattern444.hevc").to_vec(),
            timestamp,
            assembled_at: Instant::now(),
            random_access: true,
        };
        assert!(decoder.queue(picture(1)).unwrap());
        decoder.reset().unwrap();
        assert!(decoder.queue(picture(2)).unwrap());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(output) = decoder.take().unwrap() {
                let picture = output.frame.unwrap();
                assert_eq!(picture.frame.decoded.pts, 2);
                assert!(picture.assembled_at.is_some());
                assert_eq!(output.decoded, 1);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "worker did not deliver a decoded frame"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}
