//! Sleeping without the application's timers: a runtime may be built without them,
//! `tokio::time::sleep` then panics in the application's own request, and nothing tells
//! beforehand.
//!
//! One small runtime, on a thread of its own, keeps the time of the process. It has I/O enabled
//! too, for how it waits: macOS puts off a waiting thread by up to 75 ms to save power, and the
//! watch for stalls then found some in a client that had none; it does not put off a kqueue.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::runtime::{Builder, Handle};

static TIME: OnceLock<Option<Handle>> = OnceLock::new();

/// A future that ends `after` from now, on any runtime. Never, when the thread cannot start:
/// what sleeps here only watches.
pub(crate) fn sleep(after: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    match TIME.get_or_init(start) {
        Some(time) => {
            let _of = time.enter();
            Box::pin(tokio::time::sleep(after))
        }
        None => Box::pin(std::future::pending()),
    }
}

fn start() -> Option<Handle> {
    let rt = Builder::new_current_thread().enable_all().build().ok()?;
    let time = rt.handle().clone();
    std::thread::Builder::new()
        .name("oprobe-timer".into())
        .spawn(move || rt.block_on(std::future::pending::<()>()))
        .ok()?;
    Some(time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::task::{Context, Waker};
    use std::time::Instant;

    #[test]
    fn sleepers_wake_on_a_runtime_without_timers_whoever_sleeps_longest() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let t = Instant::now();
            let ms = Duration::from_millis;
            let all = [40, 5, 20].map(|n| async move {
                sleep(ms(n)).await;
                assert!(t.elapsed() >= ms(n));
            });
            futures::future::join_all(all).await;
        });
    }

    /// A sleep that ends late reads as a stall of the client (macOS: half of them by 15 to 65 ms,
    /// where a thread waited for them). Windows counts time in steps of 16 ms, and ends one up to
    /// a step late.
    #[test]
    fn a_sleep_ends_when_it_is_due() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut late: Vec<_> = (0..60)
            .map(|_| {
                let (t, tick) = (Instant::now(), Duration::from_millis(20));
                rt.block_on(sleep(tick));
                t.elapsed() - tick
            })
            .collect();
        late.sort();
        let most = Duration::from_millis(if cfg!(windows) { 20 } else { 10 });
        assert!(late[late.len() / 2] < most, "{late:?}");
    }

    /// A wake runs whatever its runtime does, down to dropping a task and all it holds: on
    /// Windows that overflowed a stack of 64 KiB, and the process with it.
    #[test]
    fn a_wake_has_a_whole_stack() {
        struct Deep(std::sync::mpsc::Sender<u8>);
        impl std::task::Wake for Deep {
            fn wake(self: Arc<Self>) {
                let used = std::hint::black_box([1u8; 512 * 1024]);
                let _ = self.0.send(used[used.len() / 2]);
            }
        }
        let (woken, wait) = std::sync::mpsc::channel();
        let waker = Waker::from(Arc::new(Deep(woken)));
        let mut asleep = sleep(Duration::from_millis(5));
        let _ = asleep.as_mut().poll(&mut Context::from_waker(&waker));
        assert_eq!(wait.recv_timeout(Duration::from_secs(10)), Ok(1));
    }
}
