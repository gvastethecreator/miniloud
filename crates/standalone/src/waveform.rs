//! A bounded overview of the selected file, decoded away from the window and audio threads.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use miniloud_batch::Source;

const BINS: usize = 2048;

pub struct Waveform {
    pub peaks: Vec<[f32; 2]>,
    pub frames: u64,
    pub rate: u32,
    pub bin_frames: u64,
}

impl Waveform {
    fn read(path: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let mut source = Source::open(path).map_err(|e| e.to_string())?;
        let channels = source.channels;
        let mut wave = Self {
            peaks: Vec::with_capacity(BINS),
            frames: 0,
            rate: source.rate,
            bin_frames: source.frames.unwrap_or(256 * BINS as u64).div_ceil(BINS as u64).max(1),
        };
        while let Some(block) = source.next_block().map_err(|e| e.to_string())? {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            for frame in block.chunks_exact(channels) {
                wave.push(frame);
            }
        }
        Ok(wave)
    }

    fn push(&mut self, frame: &[f32]) {
        if self.frames / self.bin_frames >= BINS as u64 {
            for i in 0..BINS / 2 {
                self.peaks[i] = [self.peaks[2 * i][0].min(self.peaks[2 * i + 1][0]), self.peaks[2 * i][1].max(self.peaks[2 * i + 1][1])];
            }
            self.peaks.truncate(BINS / 2);
            self.bin_frames *= 2;
        }
        let bin = (self.frames / self.bin_frames) as usize;
        if bin == self.peaks.len() {
            self.peaks.push([0.0; 2]);
        }
        for &sample in frame.iter().filter(|s| s.is_finite()) {
            self.peaks[bin][0] = self.peaks[bin][0].min(sample);
            self.peaks[bin][1] = self.peaks[bin][1].max(sample);
        }
        self.frames += 1;
    }
}

#[derive(Default)]
pub struct Preview {
    pub path: Option<PathBuf>,
    pub result: Option<Result<Waveform, String>>,
    worker: Option<(Arc<AtomicBool>, JoinHandle<Result<Waveform, String>>)>,
    pending: bool,
}

impl Preview {
    pub fn select(&mut self, path: &Path) {
        if self.path.as_deref() == Some(path) {
            return;
        }
        self.cancel();
        self.path = Some(path.to_path_buf());
        self.result = None;
        self.pending = true;
    }

    pub fn cancel(&mut self) {
        if let Some((cancel, _)) = &self.worker {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn poll(&mut self) {
        if self.worker.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            let (cancel, handle) = self.worker.take().unwrap();
            let result = handle.join().unwrap_or_else(|_| Err("Waveform worker stopped".into()));
            if !cancel.load(Ordering::Relaxed) {
                self.result = Some(result);
            }
        }
        if self.pending && self.worker.is_none() {
            let path = self.path.clone().unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            self.worker = Some((cancel, thread::spawn(move || Waveform::read(&path, &flag))));
            self.pending = false;
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_keeps_stereo_extrema_and_tail_with_bounded_storage() {
        let mut wave = Waveform { peaks: Vec::new(), frames: 0, rate: 48000, bin_frames: 1 };
        for i in 0..20_001 {
            wave.push(&[if i == 0 { -0.9 } else { -0.2 }, if i == 20_000 { 0.8 } else { 0.1 }]);
        }
        assert_eq!(wave.frames, 20_001);
        assert!(wave.peaks.len() <= BINS);
        assert_eq!(wave.peaks[0][0], -0.9);
        assert_eq!(wave.peaks.last().unwrap()[1], 0.8);
    }
}
