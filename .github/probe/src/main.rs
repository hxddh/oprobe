#![allow(dead_code)]
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
#[path = "../../../crates/oprobe-trace/src/timer.rs"]
mod timer;
const T: Duration = Duration::from_millis(20);
fn say(what: &str, load: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    let late: Vec<f64> = v.iter().copied().filter(|x| *x >= 100.0).collect();
    let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
    println!("{load:9} {what:14} n {:4} late ms p50 {:6.1} p90 {:6.1} p99 {:6.1} max {:6.1} | >=100: {} sum {:.0}", v.len(), q(0.5), q(0.9), q(0.99), q(1.0), late.len(), late.iter().sum::<f64>());
}
fn blocking(f: impl Fn()) -> Vec<f64> {
    let end = Instant::now() + Duration::from_secs(4);
    let mut v = vec![];
    while Instant::now() < end { let t = Instant::now(); f(); v.push((t.elapsed().saturating_sub(T)).as_secs_f64() * 1e3); }
    v
}
async fn ticks(own: bool) -> Vec<f64> {
    let end = Instant::now() + Duration::from_secs(4);
    let mut v = vec![];
    while Instant::now() < end {
        let t = Instant::now();
        if own { timer::sleep(T).await } else { tokio::time::sleep(T).await }
        v.push((t.elapsed().saturating_sub(T)).as_secs_f64() * 1e3);
    }
    v
}
fn main() {
    for (load, workers, spin_us) in [("idle", 0usize, 0u64), ("light", 8, 0), ("medium", 32, 100), ("full", 64, 300)] {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        for _ in 0..workers {
            rt.spawn(async move { loop {
                tokio::time::sleep(Duration::from_millis(2)).await;
                let t = Instant::now();
                while t.elapsed() < Duration::from_micros(spin_us) { std::hint::spin_loop() }
            }});
        }
        let a = std::thread::spawn(|| blocking(|| { let m = Mutex::new(()); let c = Condvar::new(); let _ = c.wait_timeout(m.lock().unwrap(), T); }));
        let b = std::thread::spawn(|| blocking(|| std::thread::sleep(T)));
        let c = rt.spawn(ticks(true));
        let d = rt.spawn(ticks(false));
        say("condvar", load, a.join().unwrap());
        say("thread::sleep", load, b.join().unwrap());
        say("timer.rs", load, rt.block_on(c).unwrap());
        say("tokio", load, rt.block_on(d).unwrap());
        rt.shutdown_background();
    }
}
