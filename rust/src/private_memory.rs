use crate::model::ProcessStats;
use crate::services::command;
use std::{
    collections::HashMap,
    sync::{
        mpsc::{channel, Receiver, Sender},
        Mutex,
    },
    time::{Duration, Instant},
};

extern "C" {
    fn tm_private_resident(pid: i32, start: u64, micro: u64, bytes: *mut u64) -> i32;
    fn tm_matches_process(pid: i32, uid: i32, start: u64, micro: u64) -> i32;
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
    pub source: Source,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Native,
    AwaitingReport,
    Report,
}

impl Reading {
    pub fn read(process: &ProcessStats) -> Self {
        let mut bytes = 0;
        let success =
            unsafe { tm_private_resident(process.pid, process.start, process.micro, &mut bytes) };
        Self {
            bytes: (success == 1).then_some(bytes),
            transient: success == -1,
            source: if success == -2 {
                Source::AwaitingReport
            } else {
                Source::Native
            },
            checked: Some(Instant::now()),
            rss: process.memory,
        }
    }

    fn from_report(process: &ProcessStats, report: &HashMap<i32, u64>) -> Self {
        let bytes = report.get(&process.pid).copied().filter(|_| unsafe {
            tm_matches_process(process.pid, process.uid, process.start, process.micro) != 0
        });
        Self {
            bytes,
            checked: Some(Instant::now()),
            rss: process.memory,
            transient: false,
            source: Source::Report,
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
    Done {
        background_cost: Duration,
        sampled_report: bool,
    },
}

fn report_bytes(value: &str) -> Option<u64> {
    let unit = value.as_bytes().last()?;
    let shift = match unit {
        b'B' => 0,
        b'K' => 10,
        b'M' => 20,
        b'G' => 30,
        b'T' => 40,
        b'P' => 50,
        _ => return None,
    };
    value[..value.len() - 1]
        .parse::<u64>()
        .ok()?
        .checked_mul(1 << shift)
}

fn parse_report(text: &str) -> HashMap<i32, u64> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let pid = fields.next()?.parse::<i32>().ok()?;
            let bytes = report_bytes(fields.next()?)?;
            let regions = fields.next()?.parse::<u64>().ok()?;
            (pid > 0 && regions > 0 && fields.next().is_none()).then_some((pid, bytes))
        })
        .collect()
}

#[derive(Default)]
pub struct Batch {
    pub immediate: Vec<Job>,
    pub background: Vec<Job>,
    pub protected: Vec<Job>,
    pub resolve_denied: bool,
    pub allowance: Duration,
}

impl Batch {
    fn run(self, results: &Sender<ResultEvent>) -> bool {
        let protected = Mutex::new(self.protected);
        let send = |job: Job| {
            let reading = Reading::read(&job.process);
            if self.resolve_denied && reading.source == Source::AwaitingReport {
                protected.lock().unwrap().push(job);
            }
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
        let background_cost = start.elapsed();
        let protected = protected.into_inner().unwrap();
        let sampled_report = !protected.is_empty();
        if sampled_report {
            let report = command(
                "/usr/bin/top",
                &["-l", "1", "-r", "-F", "-stats", "pid,rprvt,mregion"],
                Duration::from_secs(5),
            )
            .map(|text| parse_report(&text))
            .unwrap_or_default();
            for job in protected {
                let reading = Reading::from_report(&job.process, &report);
                if results.send(ResultEvent::Reading(job, reading)).is_err() {
                    return false;
                }
            }
        }
        results
            .send(ResultEvent::Done {
                background_cost,
                sampled_report,
            })
            .is_ok()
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
        if matches!(event, Some(ResultEvent::Done { .. })) {
            self.busy = false;
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{tm_read_process, RawProcess};

    #[test]
    fn report_requires_a_private_reading_and_a_measured_map() {
        let report = "PID RPRVT #MREGS\n10 32K 48\n11 45M 300\n12 0B 6\n13 N/A 2\n14 0B 0\n15 4M -\n16 -12K 3\n17 18446744073709551615G 6\n18 200 20\n19 4K 2 extra";
        assert_eq!(
            parse_report(report),
            HashMap::from([(10, 32 << 10), (11, 45 << 20), (12, 0)])
        );
    }

    #[test]
    fn report_readings_require_the_original_process_identity() {
        let pid = std::process::id() as i32;
        let mut raw: RawProcess = unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { tm_read_process(pid, &mut raw) }, 0);
        let report = HashMap::from([(pid, 32_768)]);
        let read = |process: &ProcessStats| Reading::from_report(process, &report).bytes;
        assert_eq!(read(&raw.stats), Some(32_768));
        assert_eq!(
            read(&ProcessStats {
                micro: raw.stats.micro + 1,
                ..raw.stats
            }),
            None
        );
        assert_eq!(
            read(&ProcessStats {
                uid: raw.stats.uid + 1,
                ..raw.stats
            }),
            None
        );
        assert_eq!(
            Reading::from_report(&raw.stats, &HashMap::new()).bytes,
            None
        );
    }
}
