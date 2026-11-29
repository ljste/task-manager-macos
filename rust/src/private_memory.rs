use crate::model::ProcessStats;
use std::{
    sync::mpsc::{channel, Receiver, Sender},
    time::{Duration, Instant},
};

extern "C" {
    fn tm_private_resident(pid: i32, start: u64, micro: u64, bytes: *mut u64) -> i32;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemoryRefresh {
    Hidden,
    Scheduled,
    Full,
}

#[derive(Clone, Copy, Default)]
pub struct Reading {
    pub bytes: Option<u64>,
    pub checked: Option<Instant>,
    rss: u64,
    pub transient: bool,
}

impl Reading {
    pub fn read(process: &ProcessStats) -> Self {
        let mut bytes = 0;
        let success =
            unsafe { tm_private_resident(process.pid, process.start, process.micro, &mut bytes) };
        Self {
            bytes: (success == 1).then_some(bytes),
            transient: success < 0,
            checked: Some(Instant::now()),
            rss: process.memory,
        }
    }

    pub fn needs_first_read(&self, now: Instant) -> bool {
        self.checked.is_none_or(|at| {
            self.transient && now.saturating_duration_since(at) >= Duration::from_secs(1)
        })
    }

    pub fn priority(
        &self,
        now: Instant,
        rss: u64,
        focused: bool,
        oldest_first: bool,
    ) -> Option<u64> {
        if self.transient {
            return None;
        }
        let age = now.saturating_duration_since(self.checked?);
        let delta = self.rss.abs_diff(rss);
        let recheck = Duration::from_secs(if focused && self.bytes.is_some() {
            1
        } else {
            60
        });
        if (self.bytes.is_none() || delta == 0) && age < recheck {
            return None;
        }
        let weight = if oldest_first {
            1
        } else {
            1 + (delta / 65536 + 1).ilog2() as u64
        };
        Some((age.as_millis() as u64).saturating_mul(weight))
    }
}

#[derive(Clone, Copy)]
pub struct Job {
    pub process: ProcessStats,
    pub uuid: [u8; 16],
    pub start_ticks: u64,
}

pub enum ResultEvent {
    Reading(Job, Reading),
    Done(Duration),
}

#[derive(Default)]
pub struct Batch {
    pub immediate: Vec<Job>,
    pub background: Vec<Job>,
    pub allowance: Duration,
}

impl Batch {
    fn run(self, results: &Sender<ResultEvent>) -> bool {
        let send = |job: Job| {
            let reading = Reading::read(&job.process);
            results.send(ResultEvent::Reading(job, reading)).is_ok()
        };
        // One extra reader shortens large first passes without adding a permanent thread.
        let complete = if self.immediate.len() >= 32 {
            std::thread::scope(|scope| {
                let jobs = &self.immediate;
                let odd = scope.spawn(|| jobs.iter().skip(1).step_by(2).copied().all(&send));
                let even = jobs.iter().step_by(2).copied().all(&send);
                odd.join().unwrap_or(false) && even
            })
        } else {
            self.immediate.into_iter().all(&send)
        };
        if !complete {
            return false;
        }
        let start = Instant::now();
        for job in self.background {
            if start.elapsed() >= self.allowance {
                break;
            }
            if !send(job) {
                return false;
            }
        }
        results.send(ResultEvent::Done(start.elapsed())).is_ok()
    }
}

pub struct Worker {
    requests: Sender<Batch>,
    results: Receiver<ResultEvent>,
    pub busy: bool,
}

impl Worker {
    pub fn start() -> Self {
        let (requests, work) = channel::<Batch>();
        let (output, results) = channel();
        std::thread::spawn(move || {
            for batch in work {
                if !batch.run(&output) {
                    break;
                }
            }
        });
        Self {
            requests,
            results,
            busy: false,
        }
    }

    pub fn submit(&mut self, batch: Batch) {
        debug_assert!(!self.busy);
        self.busy = self.requests.send(batch).is_ok();
    }

    pub fn next(&mut self, wait: bool) -> Option<ResultEvent> {
        if !self.busy {
            return None;
        }
        let event = if wait {
            self.results.recv().ok()
        } else {
            self.results.try_recv().ok()
        };
        if matches!(event, Some(ResultEvent::Done(_))) {
            self.busy = false;
        }
        event
    }
}
