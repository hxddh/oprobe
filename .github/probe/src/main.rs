use std::time::{Duration, Instant};
fn say(load: &str, what: &str, us: u64, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
    println!("{load:6} {what:9} wait {us:5} us  late ms p10 {:7.3} p50 {:7.3} p90 {:7.3} p99 {:7.3} max {:7.3}", q(0.1), q(0.5), q(0.9), q(0.99), q(1.0));
}
async fn wait(how: &str, due: Instant) {
    match how {
        // 18.3: the system's timer, on a thread of the blocking pool.
        "thread" => { let left = due.saturating_duration_since(Instant::now()); let _ = tokio::task::spawn_blocking(move || std::thread::sleep(left)).await; }
        // The runtime's timer alone (whole milliseconds).
        "tokio" => tokio::time::sleep_until(due.into()).await,
        // The runtime's timer to a millisecond before, then yield until due.
        "yield" => {
            if let Some(d) = due.checked_sub(Duration::from_millis(1)) && d > Instant::now() { tokio::time::sleep_until(d.into()).await; }
            while Instant::now() < due { tokio::task::yield_now().await }
        }
        _ => unreachable!(),
    }
}
fn main() {
    for (load, tasks) in [("idle", 0usize), ("busy", 32)] {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        for _ in 0..tasks {
            rt.spawn(async { loop {
                tokio::time::sleep(Duration::from_millis(3)).await;
                let t = Instant::now();
                while t.elapsed() < Duration::from_micros(100) { std::hint::spin_loop() }
            }});
        }
        for us in [200u64, 1000, 1900, 5000] {
            for how in ["thread", "tokio", "yield"] {
                let v = rt.block_on(rt.spawn(async move {
                    let mut v = vec![];
                    for _ in 0..150 {
                        let due = Instant::now() + Duration::from_micros(us);
                        wait(how, due).await;
                        v.push((Instant::now().saturating_duration_since(due)).as_secs_f64() * 1e3);
                    }
                    v
                })).unwrap();
                say(load, how, us, v);
            }
        }
        rt.shutdown_background();
    }
}
