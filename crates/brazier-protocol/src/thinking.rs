//! Elapsed time across reasoning spans in a streamed turn.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct ThinkingTimer {
    start: Option<Instant>,
    elapsed: Duration,
    seen: bool,
}

impl ThinkingTimer {
    pub fn start(&mut self) {
        self.seen = true;
        self.start.get_or_insert_with(Instant::now);
    }

    pub fn pause(&mut self) {
        if let Some(start) = self.start.take() {
            self.elapsed += start.elapsed();
        }
    }

    pub fn active(&self) -> bool {
        self.start.is_some()
    }

    pub fn millis(&self) -> Option<u64> {
        self.seen.then(|| {
            (self.elapsed + self.start.map_or(Duration::ZERO, |t| t.elapsed())).as_millis() as u64
        })
    }
}
