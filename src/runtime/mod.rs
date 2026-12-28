use anyhow::Result;
#[cfg(not(feature = "jvm-dist"))]
use anyhow::Context;
use std::{
    future::Future,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

#[cfg(any(
    all(feature = "runtime-tokio", feature = "runtime-smol"),
    all(feature = "jvm-dist", feature = "runtime-tokio"),
    all(feature = "jvm-dist", feature = "runtime-smol"),
))]
compile_error!("Choose exactly one runtime personality: runtime-tokio, runtime-smol, or jvm-dist");
#[cfg(not(any(feature = "runtime-tokio", feature = "runtime-smol", feature = "jvm-dist")))]
compile_error!("Enable runtime-tokio, runtime-smol, or jvm-dist");

static ACTIVE_TASKS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "runtime-tokio")]
static TOKIO_HANDLE: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

struct TaskGuard;
impl Drop for TaskGuard {
    fn drop(&mut self) {
        ACTIVE_TASKS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn active_task_count() -> usize {
    ACTIVE_TASKS.load(Ordering::Relaxed)
}

#[cfg(feature = "runtime-tokio")]
pub fn run<F>(future: F) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("flux-async")
        .build()?;
    let _ = TOKIO_HANDLE.set(runtime.handle().clone());
    runtime.block_on(future)
}

#[cfg(feature = "runtime-smol")]
pub fn run<F>(future: F) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    smol::block_on(future)
}

#[cfg(feature = "jvm-dist")]
pub fn run<F>(future: F) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    crate::jvmcompat::run(future)
}

/// Run a future on the running server's runtime from a thread outside it.
#[cfg(feature = "runtime-tokio")]
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    match TOKIO_HANDLE.get() {
        Some(handle) => handle.block_on(future),
        None => futures_lite::future::block_on(future),
    }
}
#[cfg(not(feature = "runtime-tokio"))]
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    futures_lite::future::block_on(future)
}

/// Channel use from threads outside the runtime. (async-channel's own
/// `*_blocking` do not exist on WebAssembly.)
pub fn send_blocking<T>(sender: &async_channel::Sender<T>, value: T) -> std::result::Result<(), async_channel::SendError<T>> {
    futures_lite::future::block_on(sender.send(value))
}

pub fn recv_blocking<T>(receiver: &async_channel::Receiver<T>) -> std::result::Result<T, async_channel::RecvError> {
    futures_lite::future::block_on(receiver.recv())
}

pub fn spawn_detached<F>(future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    ACTIVE_TASKS.fetch_add(1, Ordering::Relaxed);
    let guarded = async move {
        let _guard = TaskGuard;
        future.await;
    };

    #[cfg(feature = "runtime-tokio")]
    {
        if let Some(handle) = TOKIO_HANDLE.get() {
            handle.spawn(guarded);
        } else {
            ACTIVE_TASKS.fetch_sub(1, Ordering::Relaxed);
            tracing::error!("attempted to spawn a Flux task before the Tokio runtime was initialized");
        }
    }
    #[cfg(feature = "runtime-smol")]
    {
        smol::spawn(guarded).detach();
    }
    #[cfg(feature = "jvm-dist")]
    {
        if let Err(error) = crate::jvmcompat::spawn_detached(guarded) {
            ACTIVE_TASKS.fetch_sub(1, Ordering::Relaxed);
            tracing::error!(%error, "failed to spawn JVM Flux task thread");
        }
    }
}

/// Run a short synchronous blocking section (e.g. waiting for a World actor
/// reply) without stalling unrelated async tasks. On Tokio this hands the
/// worker's other tasks to another thread; outside a runtime (World threads,
/// plugin threads) it simply runs `f`. smol/jvm run `f` inline.
pub fn blocking<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(feature = "runtime-tokio")]
    {
        tokio::task::block_in_place(f)
    }
    #[cfg(not(feature = "runtime-tokio"))]
    {
        f()
    }
}

pub async fn sleep(duration: Duration) {
    #[cfg(feature = "runtime-tokio")]
    tokio::time::sleep(duration).await;
    #[cfg(feature = "runtime-smol")]
    smol::Timer::after(duration).await;
    #[cfg(feature = "jvm-dist")]
    crate::jvmcompat::sleep(duration).await;
}

/// Set by `client::start`: the host program stops Flux through this
/// channel instead of Ctrl-C (Flux must not take over the host's Ctrl-C).
static EMBEDDED_STOP: std::sync::Mutex<Option<async_channel::Receiver<()>>> = std::sync::Mutex::new(None);

pub(crate) fn use_embedded_stop(receiver: async_channel::Receiver<()>) {
    *EMBEDDED_STOP.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(receiver);
}

#[cfg(not(feature = "jvm-dist"))]
pub async fn shutdown_signal() -> Result<()> {
    let embedded = EMBEDDED_STOP.lock().unwrap_or_else(|poison| poison.into_inner()).take();
    if let Some(receiver) = embedded {
        // A closed channel means the host dropped its handle: stop too.
        let _ = receiver.recv().await;
        return Ok(());
    }
    let (sender, receiver) = async_channel::bounded::<()>(1);
    ctrlc::set_handler(move || {
        let _ = sender.try_send(());
    })
    .context("install Ctrl-C handler")?;
    receiver.recv().await.context("Ctrl-C channel closed")
}

#[cfg(feature = "jvm-dist")]
pub async fn shutdown_signal() -> Result<()> {
    crate::jvmcompat::shutdown_signal().await
}

pub fn utc_now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The local time of day, HH:MM:SS (UTC in the JVM build).
pub fn local_clock_time() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

pub fn unix_timestamp_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// WASI has no process ids; the Java host passes its own.
pub fn process_id() -> u32 {
    #[cfg(feature = "jvm-dist")]
    { std::env::var("FLUX_PID").ok().and_then(|id| id.parse().ok()).unwrap_or(1) }
    #[cfg(not(feature = "jvm-dist"))]
    { std::process::id() }
}

pub fn runtime_name() -> &'static str {
    #[cfg(feature = "runtime-tokio")]
    { "tokio" }
    #[cfg(feature = "runtime-smol")]
    { "smol" }
    #[cfg(feature = "jvm-dist")]
    { "jvm" }
}
