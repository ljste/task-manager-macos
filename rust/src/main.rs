mod draw;
mod model;
mod power;
mod private_memory;
mod process_gpu;
mod process_network;
mod services;
mod startup;
mod state;
mod temperature;
mod ui;
fn main() {
    if std::env::args().any(|a| a == "--bench-model") {
        state::benchmark_model();
        return;
    }
    if std::env::args().any(|a| a == "--sample") {
        let mut s = model::Sampler::default();
        let a = s.sample();
        println!(
            "{} processes, {} logical CPUs; {:0.2} ms",
            a.processes.len(),
            a.system.raw.logical,
            a.system.sample_ms
        );
    } else {
        ui::run();
    }
}
