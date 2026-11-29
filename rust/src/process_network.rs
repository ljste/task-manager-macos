use crate::model::Process;
use std::{
    collections::HashMap,
    io::{self, Read},
    os::fd::AsRawFd,
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Source(Child);

impl Source {
    fn open() -> io::Result<Self> {
        let child = Command::new("/usr/bin/nettop")
            .args([
                "-c",
                "-P",
                "-n",
                "-x",
                "-d",
                "-L",
                "0",
                "-s",
                "1",
                "-J",
                "time,bytes_in,bytes_out",
            ])
            .env("STDBUF1", "L")
            // nettop polls stdin even in CSV mode. EOF makes it spin between reports.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let source = Self(child);
        let fd = source.0.stdout.as_ref().unwrap().as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(source)
    }

    fn drain(&mut self, pending: &mut Vec<u8>) -> io::Result<()> {
        let pipe = self.0.stdout.as_mut().unwrap();
        let mut buf = [0; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => pending.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
            if pending.len() > 4 * 1024 * 1024 {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

type Identity = (i32, u64, u64);

#[derive(Default)]
struct Counter {
    frame: u64,
    rate: f64,
    observed: u64,
}

#[derive(Default)]
struct Reports {
    frame: u64,
    first_row: bool,
    start: Option<f64>,
    end: Option<f64>,
    counters: HashMap<Identity, Counter>,
}

impl Reports {
    fn line(&mut self, line: &[u8], live: &HashMap<i32, Identity>, midnight: f64, now: f64) {
        if line == b"time,,bytes_in,bytes_out," {
            self.first_row = true;
            return;
        }
        let line = String::from_utf8_lossy(line);
        let Some((time, values)) = line.split_once(',') else {
            return;
        };
        let Some((pid, bytes)) = row_bytes(values) else {
            return;
        };
        let Some(stamp) = local_seconds(time) else {
            return;
        };
        if self.frame == 0 && !self.first_row {
            return;
        }
        if self.first_row {
            let mut end = midnight + stamp;
            if end - now > 43200. {
                end -= 86400.
            }
            if now - end > 43200. {
                end += 86400.
            }
            self.frame += 1;
            self.start = self.end.replace(end);
            self.first_row = false;
        }
        // nettop's first delta report contains lifetime totals.
        let Some((start, end)) = self.start.zip(self.end) else {
            return;
        };
        if end <= start {
            return;
        }
        let Some(&key) = live.get(&pid) else { return };
        if key.1 as f64 + key.2 as f64 / 1e6 > end {
            return;
        }
        let entry = self.counters.entry(key).or_default();
        if entry.frame != self.frame {
            entry.observed = entry.observed.saturating_add(bytes);
            entry.rate = bytes as f64 / (end - start);
            entry.frame = self.frame;
        }
    }

    fn consume(&mut self, data: &[u8], processes: &[Process], wall: f64) {
        let midnight = local_midnight(wall);
        let live: HashMap<_, _> = processes
            .iter()
            .map(|p| {
                let r = &p.raw;
                (r.pid, (r.pid, r.start, r.micro))
            })
            .collect();
        self.counters.retain(|key, _| live.get(&key.0) == Some(key));
        for line in data.split(|&b| b == b'\n') {
            self.line(line, &live, midnight, wall);
        }
    }

    fn publish(&self, processes: &mut [Process], wall: f64) {
        let ready = self.ready(wall);
        for process in processes {
            let r = &process.raw;
            let counter = self.counters.get(&(r.pid, r.start, r.micro));
            let alive_at_sample = self
                .end
                .is_some_and(|end| r.start as f64 + r.micro as f64 / 1e6 <= end);
            process.network_rate = (ready && alive_at_sample).then(|| {
                counter
                    .filter(|c| c.frame == self.frame)
                    .map_or(0., |c| c.rate)
            });
            process.network_bytes = counter.map_or(0, |c| c.observed);
        }
    }

    fn ready(&self, now: f64) -> bool {
        self.start
            .zip(self.end)
            .is_some_and(|(start, end)| end > start && (-0.1..3.).contains(&(now - end)))
    }
}

fn row_bytes(values: &str) -> Option<(i32, u64)> {
    let mut fields = values.strip_suffix(',')?.rsplitn(3, ',');
    let sent: u64 = fields.next()?.parse().ok()?;
    let received: u64 = fields.next()?.parse().ok()?;
    let pid = fields
        .next()?
        .trim_end_matches('"')
        .rsplit_once('.')?
        .1
        .parse()
        .ok()?;
    Some((pid, received.checked_add(sent)?))
}

fn local_seconds(time: &str) -> Option<f64> {
    let mut parts = time.splitn(3, ':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    (h < 24 && m < 60 && (0.0..60.0).contains(&s)).then_some(f64::from(h * 3600 + m * 60) + s)
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn local_midnight(now: f64) -> f64 {
    let seconds = now as libc::time_t;
    let mut local = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut local) };
    (seconds - i64::from(local.tm_hour * 3600 + local.tm_min * 60 + local.tm_sec)) as f64
}

#[derive(Default)]
pub struct ProcessNetwork {
    source: Option<Source>,
    retry: Option<Instant>,
    last_output: Option<Instant>,
    pending: Vec<u8>,
    reports: Reports,
}

impl ProcessNetwork {
    fn poll(&mut self, processes: &[Process], wall: f64) -> io::Result<()> {
        let now = Instant::now();
        if self.source.is_none() {
            if self.retry.is_some_and(|at| at > now) {
                return Ok(());
            }
            self.source = Some(Source::open()?);
            self.last_output = Some(now);
        }
        self.source.as_mut().unwrap().drain(&mut self.pending)?;
        if let Some(end) = self.pending.iter().rposition(|&b| b == b'\n') {
            self.reports.consume(&self.pending[..end], processes, wall);
            self.pending.drain(..=end);
            self.last_output = Some(now);
        } else if self
            .last_output
            .is_some_and(|at| now.duration_since(at) > Duration::from_secs(6))
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub fn sample_once(processes: &mut [Process]) {
        let mut monitor = Self::default();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            monitor.sample(processes);
            let Some(source) = &monitor.source else { break };
            if monitor.reports.ready(unix_now()) {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let fd = source.0.stdout.as_ref().unwrap().as_raw_fd();
            let mut output = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut output, 1, remaining.as_millis() as i32) } <= 0 {
                break;
            }
        }
    }

    pub fn sample(&mut self, processes: &mut [Process]) {
        let wall = unix_now();
        if self.poll(processes, wall).is_err() {
            self.source = None;
            self.pending.clear();
            self.reports.start = None;
            self.reports.end = None;
            self.retry = Some(Instant::now() + Duration::from_secs(5));
        }
        self.reports.publish(processes, wall);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Sampler, private_memory::MemoryRefresh};
    use std::{net::UdpSocket, thread};

    #[test]
    fn network_collector_sleeps_between_reports() {
        let source = Source::open().unwrap();
        let pid = source.0.id() as i32;
        let cpu_time = || {
            let mut process: crate::model::RawProcess = unsafe { std::mem::zeroed() };
            assert_ne!(
                unsafe { crate::model::tm_read_process(pid, &mut process) },
                0
            );
            process.stats.cpu_ns
        };
        thread::sleep(Duration::from_millis(200));
        let start = Instant::now();
        let before = cpu_time();
        thread::sleep(Duration::from_millis(600));
        let cpu = Duration::from_nanos(cpu_time() - before);
        assert!(
            cpu < start.elapsed() / 4,
            "collector used {cpu:?} CPU between reports"
        );
    }

    #[test]
    fn live_udp_transfer_is_attributed_to_its_process() {
        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let address = socket.local_addr().unwrap();
        let mut process = Sampler::default()
            .sample_metrics(false, MemoryRefresh::Hidden, false)
            .processes
            .into_iter()
            .find(|p| p.raw.pid == std::process::id() as i32)
            .unwrap();
        let mut network = ProcessNetwork::default();
        let mut until = |p: &mut Process, condition: &dyn Fn(&Process) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                network.sample(std::slice::from_mut(p));
                if condition(p) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for a network reading"
                );
                thread::sleep(Duration::from_millis(50));
            }
        };
        until(&mut process, &|p| p.network_rate.is_some());
        let before = process.network_bytes;
        let payload = [0u8; 2048];
        let mut buffer = [0u8; 2048];
        for _ in 0..20 {
            assert_eq!(socket.send_to(&payload, address).unwrap(), payload.len());
            assert_eq!(socket.recv(&mut buffer).unwrap(), payload.len());
        }
        let transferred = 2 * 20 * payload.len() as u64;
        until(&mut process, &|p| {
            p.network_bytes >= before + transferred && p.network_rate.is_some_and(|v| v > 0.)
        });
    }

    #[test]
    fn delta_reports_skip_lifetime_bytes_and_follow_process_lifetimes() {
        let first = (42, 50, 0);
        let replacement = (42, 200, 0);
        let mut live = HashMap::from([(42, first)]);
        let mut reports = Reports::default();
        let feed =
            |reports: &mut Reports, live: &HashMap<i32, Identity>, stamp: &str, bytes: &str| {
                reports.line(b"time,,bytes_in,bytes_out,", live, 0., 102.);
                let line = format!("{stamp},Example, Inc.Helper.42,{bytes},");
                reports.line(line.as_bytes(), live, 0., 102.);
            };
        feed(&mut reports, &live, "00:01:40.000000", "9000,8000");
        assert!(!reports.ready(100.));
        feed(&mut reports, &live, "00:01:41.500000", "1000,500");
        assert!(reports.ready(101.5));
        assert_eq!(reports.counters[&first].rate, 1000.);
        assert_eq!(reports.counters[&first].observed, 1500);
        feed(&mut reports, &live, "00:01:42.500000", "0,0");
        assert_eq!(reports.counters[&first].rate, 0.);
        assert_eq!(reports.counters[&first].observed, 1500);
        assert!(!reports.ready(110.));
        live.insert(42, replacement);
        feed(&mut reports, &live, "00:01:43.500000", "123,456");
        assert!(!reports.counters.contains_key(&replacement));
    }
}
