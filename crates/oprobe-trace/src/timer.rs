//! Sleeping without Tokio's timers: a runtime may be built without them, `tokio::time::sleep`
//! then panics in the application's own request, and nothing tells beforehand.
//!
//! One thread wakes every sleeper of the process. It starts with the first and ends
//! [`IDLE`] after the last.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(1);

/// A future that ends `after` from now. Never, when the thread cannot start: what sleeps here
/// only watches.
pub(crate) fn sleep(after: Duration) -> Sleep {
    Sleep {
        due: Instant::now() + after,
        waker: None,
    }
}

pub(crate) struct Sleep {
    due: Instant,
    waker: Option<Arc<Mutex<Waker>>>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        match &self.waker {
            // Before the clock is read: a waker replaced after it was used is not lost.
            Some(w) => w
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone_from(cx.waker()),
            None => {
                let w = Arc::new(Mutex::new(cx.waker().clone()));
                wake_at(self.due, w.clone());
                self.waker = Some(w);
            }
        }
        if Instant::now() >= self.due {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

struct Sleeper {
    due: Instant,
    waker: Arc<Mutex<Waker>>,
}

impl PartialEq for Sleeper {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due
    }
}
impl Eq for Sleeper {}
impl PartialOrd for Sleeper {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Sleeper {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.due.cmp(&other.due)
    }
}

struct Sleepers {
    /// The soonest first.
    queue: BinaryHeap<Reverse<Sleeper>>,
    running: bool,
}

static SLEEPERS: Mutex<Sleepers> = Mutex::new(Sleepers {
    queue: BinaryHeap::new(),
    running: false,
});
static CHANGED: Condvar = Condvar::new();

fn sleepers() -> MutexGuard<'static, Sleepers> {
    SLEEPERS.lock().unwrap_or_else(|e| e.into_inner())
}

fn wake_at(due: Instant, waker: Arc<Mutex<Waker>>) {
    let mut s = sleepers();
    let soonest = s.queue.peek().is_none_or(|Reverse(x)| due < x.due);
    s.queue.push(Reverse(Sleeper { due, waker }));
    if s.running {
        if soonest {
            CHANGED.notify_one();
        }
        return;
    }
    // With the usual stack: a wake runs its runtime's code, and may drop the last of a task.
    s.running = std::thread::Builder::new()
        .name("oprobe-timer".into())
        .spawn(run)
        .is_ok();
    if !s.running {
        s.queue.clear();
    }
}

fn run() {
    let mut s = sleepers();
    loop {
        let now = Instant::now();
        let mut due = Vec::new();
        while let Some(Reverse(x)) = s.queue.peek()
            && x.due <= now
        {
            due.extend(s.queue.pop());
        }
        if !due.is_empty() {
            drop(s);
            for Reverse(x) in due {
                let w = x.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
                w.wake();
            }
            s = sleepers();
            continue;
        }
        let next = s.queue.peek().map(|Reverse(x)| x.due - now);
        let idle = next.is_none();
        s = CHANGED
            .wait_timeout(s, next.unwrap_or(IDLE))
            .unwrap_or_else(|e| e.into_inner())
            .0;
        if idle && s.queue.is_empty() {
            s.running = false;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            // The thread ends when nobody sleeps, and starts again.
            std::thread::sleep(IDLE + ms(500));
            sleep(ms(5)).await;
        });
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
        let mut asleep = std::pin::pin!(sleep(Duration::from_millis(5)));
        let _ = asleep.as_mut().poll(&mut Context::from_waker(&waker));
        assert_eq!(wait.recv_timeout(Duration::from_secs(10)), Ok(1));
    }
}
