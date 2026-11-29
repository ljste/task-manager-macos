use crate::model::Process;
use std::{collections::HashMap, ffi::c_void, time::Instant};

type Clients = HashMap<i32, Vec<(u64, i64)>>;
type Identity = (i32, u64, u64);
type Counters = HashMap<(Identity, u64), u64>;

extern "C" {
    fn tm_visit_gpu_clients(
        context: *mut c_void,
        visit: extern "C" fn(*mut c_void, i32, u64, i64),
    ) -> i32;
}

extern "C" fn collect(context: *mut c_void, pid: i32, client_id: u64, gpu_ns: i64) {
    // The bridge visits each client synchronously while the map is borrowed.
    let clients = unsafe { &mut *context.cast::<Clients>() };
    clients.entry(pid).or_default().push((client_id, gpu_ns));
}

fn process_usage(
    owner: Identity,
    clients: &[(u64, i64)],
    previous: &Counters,
    current: &mut Counters,
    elapsed_ns: f64,
) -> Option<f64> {
    let mut total = Some(0u64);
    for &(id, reading) in clients {
        let key = (owner, id);
        let delta = u64::try_from(reading).ok().and_then(|ns| {
            current.insert(key, ns);
            ns.checked_sub(*previous.get(&key)?)
        });
        total = total.zip(delta).and_then(|(sum, ns)| sum.checked_add(ns));
    }
    if elapsed_ns <= 0. {
        return None;
    }
    Some((100. * total? as f64 / elapsed_ns).min(100.))
}

#[derive(Default)]
pub struct ProcessGpu {
    previous: Counters,
    last: Option<Instant>,
}

impl ProcessGpu {
    pub fn sample(&mut self, processes: &mut [Process]) {
        let now = Instant::now();
        let mut clients = Clients::new();
        if unsafe { tm_visit_gpu_clients((&mut clients as *mut Clients).cast(), collect) } == 0 {
            *self = Self::default();
            return;
        }
        let elapsed_ns = self
            .last
            .replace(now)
            .map_or(0., |last| (now - last).as_secs_f64() * 1e9);
        let mut current = Counters::with_capacity(self.previous.len());
        for process in processes {
            let p = &process.raw;
            let counters = clients.get(&p.pid).map(Vec::as_slice).unwrap_or_default();
            process.gpu = process_usage(
                (p.pid, p.start, p.micro),
                counters,
                &self.previous,
                &mut current,
                elapsed_ns,
            );
        }
        self.previous = current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_client_lifetimes_and_process_identity() {
        let owner = (4, 10, 0);
        let previous = Counters::from([((owner, 10), 1_000), ((owner, 11), 50)]);
        let mut current = Counters::new();
        let mut read = |identity, clients: &[(u64, i64)], elapsed| {
            process_usage(identity, clients, &previous, &mut current, elapsed)
        };
        assert_eq!(read(owner, &[(10, 1_045), (11, 75)], 100.), Some(70.));
        assert_eq!(read(owner, &[(11, 75)], 100.), Some(25.));
        assert_eq!(read(owner, &[(10, 1_200)], 100.), Some(100.));
        assert_eq!(read(owner, &[], 100.), Some(0.));
        assert_eq!(read(owner, &[], 0.), None);
        assert_eq!(read(owner, &[(11, 0)], 100.), None);
        assert_eq!(read(owner, &[(11, -1)], 100.), None);
        assert_eq!(read(owner, &[(12, 1_000)], 100.), None);
        assert_eq!(read((4, 30, 0), &[(10, 1_045)], 100.), None);
    }
}
