pub mod inspectors;
pub mod heap;
pub mod callback;
pub mod error_code;

use crate::{config::{CrashConfig, LoggingConfig}, core::metrics::MetricsSnapshot};
use anyhow::{Context, Result};
use chrono::Local;
use error_code::{classify_fatal, FluxErrorCode};
use std::{
    backtrace::Backtrace,
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{BufWriter, IsTerminal, Write},
    panic::PanicHookInfo,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
};
#[cfg(not(feature = "nonblocking-file-logging"))]
use std::sync::MutexGuard;
#[cfg(feature = "nonblocking-file-logging")]
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    fmt::{self, writer::MakeWriter},
    layer::SubscriberExt,
    util::SubscriberInitExt,
    EnvFilter, Layer,
};
use zip::{write::FileOptions, CompressionMethod, ZipWriter};

static CRASH_SETTINGS: OnceLock<RwLock<CrashConfig>> = OnceLock::new();
static GLOBAL_LOGS: OnceLock<LogBuffer> = OnceLock::new();
static GLOBAL_METRICS: OnceLock<RwLock<Option<MetricsSnapshot>>> = OnceLock::new();
static PANIC_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();
static WRITING_CRASH: AtomicBool = AtomicBool::new(false);

pub use callback::enter as callback_scope;

#[derive(Clone)]
pub struct LogBuffer {
    inner: Arc<Mutex<VecDeque<String>>>,
    capacity: usize,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(capacity.min(4096)))),
            capacity: capacity.max(1),
        }
    }

    fn push(&self, line: String) {
        let mut lines = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while lines.len() >= self.capacity {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    pub fn recent(&self, limit: usize) -> Vec<String> {
        let lines = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let skip = lines.len().saturating_sub(limit);
        lines.iter().skip(skip).cloned().collect()
    }
}

pub struct BufferWriter {
    target: LogBuffer,
    bytes: Vec<u8>,
}

impl Write for BufferWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

impl Drop for BufferWriter {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.bytes);
        for line in text.lines() {
            if !line.trim().is_empty() {
                self.target.push(line.to_owned());
            }
        }
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BufferWriter { target: self.clone(), bytes: Vec::new() }
    }
}

struct DailyFileWriter {
    directory: PathBuf,
    current_date: String,
    segment: u32,
    bytes_written: u64,
    max_file_bytes: u64,
    writer: Option<BufWriter<File>>,
}

impl DailyFileWriter {
    fn new(directory: impl Into<PathBuf>, max_file_bytes: u64) -> Result<Self> {
        let directory = directory.into();
        fs::create_dir_all(&directory)
            .with_context(|| format!("create log directory {}", directory.display()))?;
        Ok(Self {
            directory,
            current_date: String::new(),
            segment: 0,
            bytes_written: 0,
            max_file_bytes,
            writer: None,
        })
    }

    fn path_for(&self, date: &str, segment: u32) -> PathBuf {
        if segment == 0 {
            self.directory.join(format!("{date}.log"))
        } else {
            self.directory.join(format!("{date}.{segment}.log"))
        }
    }

    fn open_segment(&mut self, date: &str, segment: u32) -> std::io::Result<()> {
        if let Some(writer) = self.writer.as_mut() {
            writer.flush()?;
        }
        let path = self.path_for(date, segment);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        self.bytes_written = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        self.writer = Some(BufWriter::new(file));
        self.current_date = date.to_owned();
        self.segment = segment;
        Ok(())
    }

    fn ensure_current(&mut self, incoming: usize) -> std::io::Result<()> {
        let date = Local::now().format("%Y-%m-%d").to_string();
        if self.writer.is_none() || self.current_date != date {
            self.open_segment(&date, 0)?;
        }
        let incoming = incoming as u64;
        if self.max_file_bytes > 0
            && self.bytes_written > 0
            && self.bytes_written.saturating_add(incoming) > self.max_file_bytes
        {
            let mut next = self.segment.saturating_add(1);
            while self.path_for(&date, next).exists() {
                next = next.saturating_add(1);
            }
            self.open_segment(&date, next)?;
        }
        Ok(())
    }
}

impl Write for DailyFileWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.ensure_current(bytes.len())?;
        let written = self
            .writer
            .as_mut()
            .expect("daily log writer initialized")
            .write(bytes)?;
        self.bytes_written = self.bytes_written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(writer) = self.writer.as_mut() {
            writer.flush()
        } else {
            Ok(())
        }
    }
}

/// Synchronous `MakeWriter` fallback used by builds that intentionally omit
/// `tracing-appender`. This preserves Flux file logging semantics without
/// requiring the appender's Unix/Windows-only symlink dependency. Native
/// runtime personalities still use the non-blocking appender by default.
#[cfg(not(feature = "nonblocking-file-logging"))]
#[derive(Clone)]
struct SharedDailyFileWriter {
    inner: Arc<Mutex<DailyFileWriter>>,
}

#[cfg(not(feature = "nonblocking-file-logging"))]
impl SharedDailyFileWriter {
    fn new(writer: DailyFileWriter) -> Self {
        Self { inner: Arc::new(Mutex::new(writer)) }
    }
}

#[cfg(not(feature = "nonblocking-file-logging"))]
struct SharedDailyFileGuard<'a> {
    guard: MutexGuard<'a, DailyFileWriter>,
}

#[cfg(not(feature = "nonblocking-file-logging"))]
impl Write for SharedDailyFileGuard<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.guard.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.guard.flush()
    }
}

#[cfg(not(feature = "nonblocking-file-logging"))]
impl<'a> MakeWriter<'a> for SharedDailyFileWriter {
    type Writer = SharedDailyFileGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        SharedDailyFileGuard {
            guard: self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
        }
    }
}

pub struct Diagnostics {
    handle: DiagnosticsHandle,
    #[cfg(feature = "nonblocking-file-logging")]
    _file_guard: Option<WorkerGuard>,
}

#[derive(Clone)]
pub struct DiagnosticsHandle {
    logs: LogBuffer,
}

impl DiagnosticsHandle {
    pub fn logs(&self) -> LogBuffer { self.logs.clone() }

    pub fn update_metrics(&self, snapshot: MetricsSnapshot) {
        let global = GLOBAL_METRICS.get_or_init(|| RwLock::new(None));
        *global.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot);
    }
}

impl Diagnostics {
    pub fn handle(&self) -> DiagnosticsHandle { self.handle.clone() }
}

pub fn install_panic_hook() {
    if crate::client::is_embedded() {
        // Inside a host program (Magma) the host's crash handler owns panics.
        return;
    }
    PANIC_HOOK_INSTALLED.get_or_init(|| {
        std::panic::set_hook(Box::new(|info| {
            let place = info.location().map(ToString::to_string).unwrap_or_default();
            if !crate::starbound_lua::guard::wants_crash_report(&place) { return; }
            let backtrace = Backtrace::force_capture();
            let details = panic_details(info);
            let report = write_crash_report(
                "panic",
                FluxErrorCode::Panic,
                &details,
                &backtrace.to_string(),
            );
            match report {
                Ok(path) => eprintln!("Flux panic [{code}]: {details}\nCrash report: {path}", code = FluxErrorCode::Panic, path = path.display()),
                Err(error) => eprintln!("Flux panic [{code}]: {details}\nCrash report failed: {error:#}", code = FluxErrorCode::Panic),
            }
        }));
    });
}

#[cfg(windows)]
fn enable_windows_virtual_terminal_processing() -> bool {
    use core::ffi::c_void;

    type Handle = *mut c_void;
    const STD_OUTPUT_HANDLE: u32 = (-11_i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    const INVALID_HANDLE_VALUE: Handle = (-1_isize) as Handle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> Handle;
        fn GetConsoleMode(console_handle: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(console_handle: Handle, mode: u32) -> i32;
    }

    // SAFETY: these calls only query/update the process stdout console mode.
    // Handles are checked before use and `mode` points to valid stack storage.
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut mode = 0_u32;
        if GetConsoleMode(handle, &mut mode) == 0 {
            return false;
        }
        if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
            return true;
        }
        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_windows_virtual_terminal_processing() -> bool { true }

fn console_ansi_enabled(mode: &str) -> Result<bool> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "auto" => {
            if std::env::var_os("NO_COLOR").is_some()
                || std::env::var("TERM").is_ok_and(|value| value.eq_ignore_ascii_case("dumb"))
            {
                return Ok(false);
            }
            if std::env::var("CLICOLOR_FORCE").is_ok_and(|value| value != "0") {
                if std::io::stdout().is_terminal() {
                    let _ = enable_windows_virtual_terminal_processing();
                }
                return Ok(true);
            }
            if !std::io::stdout().is_terminal() {
                return Ok(false);
            }
            // Windows classic/conhost accepts ANSI only after the VT output bit
            // is enabled.  Without this, tracing's escape sequences are printed
            // literally as `←[2m`, which is what the stock Windows screenshot
            // exposed.  On Unix this helper is a no-op returning true.
            Ok(enable_windows_virtual_terminal_processing())
        }
        "always" | "on" | "true" => {
            if std::io::stdout().is_terminal() {
                let _ = enable_windows_virtual_terminal_processing();
            }
            Ok(true)
        }
        "never" | "off" | "false" => Ok(false),
        other => anyhow::bail!("logging.console_color must be auto, always, or never; got '{other}'"),
    }
}

/// Log lines for stdout. A person reads a terminal: time, level and message;
/// the log file has the rest of each line.
fn console_layer<S>(ansi: bool) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    let layer = fmt::layer().with_ansi(ansi).with_writer(crate::command::ConsoleOutput::default);
    if std::io::stdout().is_terminal() {
        layer.with_target(false).with_timer(ClockTime).boxed()
    } else {
        layer.with_target(true).with_thread_names(true).with_thread_ids(true).boxed()
    }
}

/// The local time of day, for lines on a terminal.
struct ClockTime;

impl fmt::time::FormatTime for ClockTime {
    fn format_time(&self, writer: &mut fmt::format::Writer<'_>) -> std::fmt::Result {
        write!(writer, "{}", crate::runtime::local_clock_time())
    }
}

pub fn initialize(logging: &LoggingConfig, crash: &CrashConfig, tui_enabled: bool) -> Result<Diagnostics> {
    install_panic_hook();
    let _ = CRASH_SETTINGS.set(RwLock::new(crash.clone()));
    if let Some(settings) = CRASH_SETTINGS.get() {
        *settings.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = crash.clone();
    }
    callback::configure(logging.callback_history);

    let logs = LogBuffer::new(logging.recent_lines);
    let _ = GLOBAL_LOGS.set(logs.clone());
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(logging.level.clone()));
    let console_ansi = console_ansi_enabled(&logging.console_color)?;

    let console_layer = if logging.console && !tui_enabled {
        Some(console_layer(console_ansi))
    } else {
        None
    };

    let buffer_layer = fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_thread_names(true)
        .with_thread_ids(true)
        .with_writer(logs.clone());

    #[cfg(feature = "nonblocking-file-logging")]
    {
        let (file_layer, file_guard) = if logging.file {
            let writer = DailyFileWriter::new(&logging.directory, logging.max_file_bytes)?;
            let (non_blocking, guard) = tracing_appender::non_blocking(writer);
            (
                Some(fmt::layer()
                    .with_ansi(false)
                    .with_target(true)
                    .with_thread_names(true)
                    .with_thread_ids(true)
                    .with_file(logging.source_location)
                    .with_line_number(logging.source_location)
                    .with_writer(non_blocking)),
                Some(guard),
            )
        } else {
            (None, None)
        };

        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(console_layer)
            .with(buffer_layer)
            .try_init()
            .or_else(|error| if crate::client::is_embedded() {
                // The host program already owns the global logger; Flux's
                // events go to it.
                Ok(())
            } else {
                Err(error)
            })
            .context("initialize Flux logger")?;

        tracing::debug!(
            level = %logging.level,
            callback_history = logging.callback_history,
            max_file_bytes = logging.max_file_bytes,
            console_color = %logging.console_color,
            console_ansi,
            source_location = logging.source_location,
            file_writer = "nonblocking",
            "Flux diagnostics initialized"
        );

        Ok(Diagnostics {
            handle: DiagnosticsHandle { logs },
            _file_guard: file_guard,
        })
    }

    #[cfg(not(feature = "nonblocking-file-logging"))]
    {
        let file_layer = if logging.file {
            let writer = SharedDailyFileWriter::new(DailyFileWriter::new(
                &logging.directory,
                logging.max_file_bytes,
            )?);
            Some(fmt::layer()
                .with_ansi(false)
                .with_target(true)
                .with_thread_names(true)
                .with_thread_ids(true)
                .with_file(logging.source_location)
                .with_line_number(logging.source_location)
                .with_writer(writer))
        } else {
            None
        };

        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(console_layer)
            .with(buffer_layer)
            .try_init()
            .or_else(|error| if crate::client::is_embedded() {
                // The host program already owns the global logger; Flux's
                // events go to it.
                Ok(())
            } else {
                Err(error)
            })
            .context("initialize Flux logger")?;

        tracing::debug!(
            level = %logging.level,
            callback_history = logging.callback_history,
            max_file_bytes = logging.max_file_bytes,
            console_color = %logging.console_color,
            console_ansi,
            source_location = logging.source_location,
            file_writer = "synchronous",
            "Flux diagnostics initialized"
        );

        Ok(Diagnostics {
            handle: DiagnosticsHandle { logs },
        })
    }
}

pub fn fatal_error_code(error: &anyhow::Error) -> FluxErrorCode {
    classify_fatal(error)
}

pub fn report_fatal_error(error: &anyhow::Error) -> Option<PathBuf> {
    let backtrace = Backtrace::force_capture();
    write_crash_report(
        "fatal_error",
        fatal_error_code(error),
        &format!("{error:#}"),
        &backtrace.to_string(),
    )
    .ok()
}

fn panic_details(info: &PanicHookInfo<'_>) -> String {
    let payload = if let Some(message) = info.payload().downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = info.payload().downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".into()
    };
    if let Some(location) = info.location() {
        format!("{payload} at {}:{}:{}", location.file(), location.line(), location.column())
    } else {
        payload
    }
}

fn current_crash_config() -> CrashConfig {
    CRASH_SETTINGS
        .get_or_init(|| RwLock::new(CrashConfig::default()))
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn write_crash_report(
    kind: &str,
    code: FluxErrorCode,
    details: &str,
    stacktrace: &str,
) -> Result<PathBuf> {
    if WRITING_CRASH.swap(true, Ordering::SeqCst) {
        anyhow::bail!("a crash report is already being written");
    }
    let result = write_crash_report_inner(kind, code, details, stacktrace);
    WRITING_CRASH.store(false, Ordering::SeqCst);
    result
}

fn write_crash_report_inner(
    kind: &str,
    code: FluxErrorCode,
    details: &str,
    stacktrace: &str,
) -> Result<PathBuf> {
    let config = current_crash_config();
    if !config.enabled {
        anyhow::bail!("crash reporting is disabled");
    }

    let directory = PathBuf::from(&config.directory);
    fs::create_dir_all(&directory)
        .with_context(|| format!("create crash directory {}", directory.display()))?;
    let timestamp = Local::now().format("%Y-%m-%d.%H-%M-%S%.3f").to_string();
    let report_path = unique_crash_path(&directory, &timestamp);
    let report_name = report_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("flux.crash")
        .to_owned();

    let metrics = GLOBAL_METRICS
        .get_or_init(|| RwLock::new(None))
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let recent_logs = GLOBAL_LOGS
        .get()
        .map(|logs| logs.recent(config.recent_log_lines))
        .unwrap_or_default();
    let last_callback = callback::last();
    let active_callbacks = callback::active();
    let recent_callbacks = callback::recent(config.recent_callbacks);

    let mut report = String::new();
    report.push_str("================================================================\n");
    report.push_str("                    UNBOUND: FLUX CRASH\n");
    report.push_str("================================================================\n");
    report.push_str(&format!("Error code: {code}\n"));
    report.push_str(&format!("Kind: {kind}\n"));
    report.push_str(&format!("Timestamp: {}\n", Local::now().to_rfc3339()));
    report.push_str(&format!("Version: {}\n", crate::version::describe()));
    report.push_str(&format!("Process: {}\n", crate::runtime::process_id()));
    report.push_str(&format!("OS: {}\n", std::env::consts::OS));
    report.push_str(&format!("Architecture: {}\n", std::env::consts::ARCH));
    report.push_str(&format!("Thread: {}\n", std::thread::current().name().unwrap_or("unnamed")));
    report.push_str(&format!("Rust backtrace mode: {}\n", std::env::var("RUST_BACKTRACE").unwrap_or_else(|_| "unset (Flux forced capture)".into())));
    report.push_str("\n======================== REASON ========================\n");
    report.push_str(details);
    report.push('\n');

    report.push_str("\n===================== LAST CALLBACK ====================\n");
    match last_callback {
        Some(callback) => report.push_str(&format!("{}\n", callback.summary())),
        None => report.push_str("No instrumented callback has run.\n"),
    }

    report.push_str("\n==================== ACTIVE CALLBACKS ==================\n");
    if active_callbacks.is_empty() {
        report.push_str("None.\n");
    } else {
        for callback in active_callbacks {
            report.push_str(&callback.summary());
            report.push('\n');
        }
    }

    if let Some(metrics) = metrics {
        report.push_str("\n======================== METRICS =======================\n");
        report.push_str(&format!("{metrics:#?}\n"));
    }

    report.push_str("\n=================== RECENT CALLBACKS ===================\n");
    for callback in recent_callbacks {
        report.push_str(&callback.summary());
        report.push('\n');
    }

    report.push_str("\n====================== RECENT LOGS =====================\n");
    for line in &recent_logs {
        report.push_str(line);
        report.push('\n');
    }

    report.push_str("\n====================== STACK TRACE =====================\n");
    report.push_str(stacktrace);
    report.push('\n');
    report.push_str("================================================================\n");

    fs::write(&report_path, report.as_bytes())
        .with_context(|| format!("write {}", report_path.display()))?;

    if config.zip {
        let zip_path = directory.join(format!("crash_bundle.{timestamp}.zip"));
        create_zip(&zip_path, &[(report_name, report.into_bytes())])?;
    }

    Ok(report_path)
}

fn unique_crash_path(directory: &Path, timestamp: &str) -> PathBuf {
    let first = directory.join(format!("{timestamp}.crash"));
    if !first.exists() {
        return first;
    }
    for suffix in 1u32.. {
        let candidate = directory.join(format!("{timestamp}.{suffix}.crash"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("u32 crash-report suffix space exhausted")
}

fn create_zip(path: &Path, files: &[(String, Vec<u8>)]) -> Result<()> {
    let output = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut zip = ZipWriter::new(output);
    for (name, bytes) in files {
        let options = FileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(name.as_str(), options)?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    Ok(())
}
