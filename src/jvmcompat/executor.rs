//! JVM executor, timer and shutdown adaptation.

use anyhow::Result;
use futures_lite::future;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        OnceLock,
    },
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

static TASK_THREAD_ID: AtomicUsize = AtomicUsize::new(0);
static TIMER_SENDER: OnceLock<Sender<TimerRequest>> = OnceLock::new();

pub fn run<F>(future: F) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    future::block_on(future)
}

pub fn spawn_detached<F>(future: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let id = TASK_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    thread::Builder::new()
        .name(format!("flux-jvm-task-{id}"))
        .spawn(move || future::block_on(future))
        .map(|_| ())
}

struct TimerRequest {
    deadline: Instant,
    waker: Waker,
}

fn timer_sender() -> &'static Sender<TimerRequest> {
    TIMER_SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("flux-jvm-timer".into())
            .spawn(move || timer_loop(receiver))
            .expect("spawn Flux JVM timer service");
        sender
    })
}

fn timer_loop(receiver: Receiver<TimerRequest>) {
    let mut pending = Vec::<TimerRequest>::new();
    loop {
        let now = Instant::now();
        let mut index = 0;
        while index < pending.len() {
            if pending[index].deadline <= now {
                pending.swap_remove(index).waker.wake();
            } else {
                index += 1;
            }
        }

        if pending.is_empty() {
            match receiver.recv() {
                Ok(request) => pending.push(request),
                Err(_) => return,
            }
            continue;
        }

        let next_deadline = pending.iter().map(|request| request.deadline).min().unwrap();
        let timeout = next_deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(timeout) {
            Ok(request) => pending.push(request),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

pub async fn sleep(duration: Duration) {
    Sleep {
        deadline: Instant::now() + duration,
        registered_waker: None,
    }
    .await
}

struct Sleep {
    deadline: Instant,
    registered_waker: Option<Waker>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if Instant::now() >= self.deadline {
            return Poll::Ready(());
        }

        let should_register = self
            .registered_waker
            .as_ref()
            .map(|waker| !waker.will_wake(context.waker()))
            .unwrap_or(true);
        if should_register {
            let waker = context.waker().clone();
            let _ = timer_sender().send(TimerRequest {
                deadline: self.deadline,
                waker: waker.clone(),
            });
            self.registered_waker = Some(waker);
        }
        Poll::Pending
    }
}

/// Console `stop`/`quit` remains the graceful shutdown path. A Java shutdown
/// hook can be added once the backend exposes it without invasive engine code.
pub async fn shutdown_signal() -> Result<()> {
    future::pending::<Result<()>>().await
}
