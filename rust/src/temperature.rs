use std::num::NonZeroU32;

extern "C" {
    fn tm_temperature_open() -> u32;
    fn tm_temperature_has_sensor(connection: u32, key: u32) -> bool;
    fn tm_temperature_read(connection: u32, key: u32) -> f32;
    fn tm_temperature_close(connection: u32);
}

type SensorKeys = &'static [&'static [u8; 4]];

// Core sensor identifiers from https://github.com/exelban/stats/blob/master/Modules/Sensors/values.swift.
fn sensor_keys(brand: &str) -> (SensorKeys, SensorKeys) {
    let mut words = brand.split_ascii_whitespace();
    if words.next() != Some("Apple") {
        return (&[], &[]);
    }
    match words.next() {
        Some("M1") => (
            &[
                b"Tp09", b"Tp0T", b"Tp01", b"Tp05", b"Tp0D", b"Tp0H", b"Tp0L", b"Tp0P", b"Tp0X",
                b"Tp0b",
            ],
            &[b"Tg05", b"Tg0D", b"Tg0L", b"Tg0T"],
        ),
        Some("M2") => (
            &[
                b"Tp1h", b"Tp1t", b"Tp1p", b"Tp1l", b"Tp01", b"Tp05", b"Tp09", b"Tp0D", b"Tp0X",
                b"Tp0b", b"Tp0f", b"Tp0j",
            ],
            &[b"Tg0f", b"Tg0j"],
        ),
        Some("M3") => (
            &[
                b"Te05", b"Te0L", b"Te0P", b"Te0S", b"Tf04", b"Tf09", b"Tf0A", b"Tf0B", b"Tf0D",
                b"Tf0E", b"Tf44", b"Tf49", b"Tf4A", b"Tf4B", b"Tf4D", b"Tf4E",
            ],
            &[
                b"Tf14", b"Tf18", b"Tf19", b"Tf1A", b"Tf24", b"Tf28", b"Tf29", b"Tf2A",
            ],
        ),
        Some("M4") => {
            let gpu: SensorKeys = match words.next() {
                None => &[
                    b"Tg0G", b"Tg0H", b"Tg0K", b"Tg0L", b"Tg0d", b"Tg0e", b"Tg0j", b"Tg0k",
                ],
                Some("Pro" | "Max") => &[
                    b"Tg1U", b"Tg1k", b"Tg0K", b"Tg0L", b"Tg0d", b"Tg0e", b"Tg0j", b"Tg0k",
                ],
                _ => &[b"Tg0K", b"Tg0L", b"Tg0d", b"Tg0e", b"Tg0j", b"Tg0k"],
            };
            (
                &[
                    b"Te05", b"Te0S", b"Te09", b"Te0H", b"Tp01", b"Tp05", b"Tp09", b"Tp0D",
                    b"Tp0V", b"Tp0Y", b"Tp0b", b"Tp0e",
                ],
                gpu,
            )
        }
        Some("M5") => (
            &[
                b"Tp00", b"Tp04", b"Tp08", b"Tp0C", b"Tp0G", b"Tp0K", b"Tp0O", b"Tp0R", b"Tp0U",
                b"Tp0X", b"Tp0a", b"Tp0d", b"Tp0g", b"Tp0j", b"Tp0m", b"Tp0p", b"Tp0u", b"Tp0y",
            ],
            &[
                b"Tg0U", b"Tg0X", b"Tg0d", b"Tg0g", b"Tg0j", b"Tg1Y", b"Tg1c", b"Tg1g",
            ],
        ),
        Some("M6") => (
            &[
                b"Tp0j", b"Tp0g", b"Tp09", b"Tp07", b"Tp0m", b"Tp0L", b"Tp0I", b"Tp0d", b"Tp0E",
                b"Tp0G", b"Tp0b", b"Tp05", b"Te07", b"Te08", b"Te09", b"Te0c", b"Te0h", b"Te0i",
            ],
            &[
                b"Tg1e", b"Tg0d", b"Tg0c", b"Tg0b", b"Tg1c", b"Tg1d", b"Tg07", b"Tg1f", b"Tg09",
                b"Tg0a", b"Tg1g", b"Tg1h",
            ],
        ),
        _ => (&[], &[]),
    }
}

fn average(readings: impl Iterator<Item = f32>) -> Option<f32> {
    // Powered-down cores on Apple Silicon can report single-digit temperatures.
    let mut count = 0u32;
    let mut sum = 0.;
    for celsius in readings.filter(|&v| v > 10. && v <= 150.) {
        count += 1;
        sum += celsius;
    }
    (count > 0).then(|| sum / count as f32)
}

#[derive(Default)]
pub struct TemperatureSensors {
    connection: Option<NonZeroU32>,
    cpu: Vec<u32>,
    gpu: Vec<u32>,
}

impl TemperatureSensors {
    pub fn open(brand: &str) -> Self {
        let (cpu, gpu) = sensor_keys(brand);
        if cpu.is_empty() && gpu.is_empty() {
            return Self::default();
        }
        let Some(connection) = NonZeroU32::new(unsafe { tm_temperature_open() }) else {
            return Self::default();
        };
        let available = |keys: SensorKeys| {
            keys.iter()
                .map(|&&key| u32::from_be_bytes(key))
                .filter(|&key| unsafe { tm_temperature_has_sensor(connection.get(), key) })
                .collect()
        };
        Self {
            connection: Some(connection),
            cpu: available(cpu),
            gpu: available(gpu),
        }
    }

    pub fn read(&self) -> (Option<f32>, Option<f32>) {
        let Some(connection) = self.connection else {
            return (None, None);
        };
        let read = |keys: &[u32]| {
            average(
                keys.iter()
                    .map(|&key| unsafe { tm_temperature_read(connection.get(), key) }),
            )
        };
        (read(&self.cpu), read(&self.gpu))
    }
}

impl Drop for TemperatureSensors {
    fn drop(&mut self) {
        if let Some(connection) = self.connection {
            unsafe { tm_temperature_close(connection.get()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeping_and_unreadable_cores_do_not_lower_temperature() {
        assert_eq!(average([4.63, 6.7, f32::NAN, 157.].into_iter()), None);
        assert_eq!(average([6.7, 62., 66., f32::NAN].into_iter()), Some(64.));
    }

    #[test]
    fn unknown_chip_has_no_temperature_readings() {
        assert_eq!(TemperatureSensors::open("Apple M20").read(), (None, None));
    }
}
