use crate::{core::metrics::MetricsRegistry, diagnostics::LogBuffer};
use anyhow::{bail, Context, Result};
use async_channel::Sender;
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Text},
    widgets::{Block, Borders, Paragraph, Row, Table, Wrap},
    Terminal,
};
use std::{
    io::{self, IsTerminal, Stdout},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub struct TuiHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TuiHandle {
    pub fn start(metrics: MetricsRegistry, logs: LogBuffer, shutdown: Sender<()>) -> Result<Self> {
        if !io::stdout().is_terminal() {
            bail!("--tui requires an interactive terminal");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let failure_shutdown = shutdown.clone();
        let thread = thread::Builder::new()
            .name("flux-tui".into())
            .spawn(move || {
                if let Err(error) = run_tui(metrics, logs, shutdown, thread_stop) {
                    tracing::error!(%error, "TUI stopped with an error");
                    let _ = failure_shutdown.try_send(());
                }
            })
            .context("spawn Flux TUI thread")?;
        Ok(Self { stop, thread: Some(thread) })
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        if !io::stdout().is_terminal() {
            bail!("--tui requires an interactive terminal");
        }

        enable_raw_mode().context("enable terminal raw mode")?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(error).context("enter alternate screen");
        }

        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, LeaveAlternateScreen, Show);
                let _ = disable_raw_mode();
                Err(error).context("create TUI terminal")
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen, Show);
        let _ = self.terminal.show_cursor();
    }
}

fn run_tui(
    metrics: MetricsRegistry,
    logs: LogBuffer,
    shutdown: Sender<()>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let mut terminal = TerminalGuard::enter()?;

    while !stop.load(Ordering::Acquire) {
        let snapshot = metrics.snapshot();
        let recent_logs = logs.recent(200);
        terminal.terminal.draw(|frame| {
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(12),
                    Constraint::Min(8),
                    Constraint::Length(1),
                ])
                .split(frame.area());

            let title = Paragraph::new(Line::from(format!(
                "Unbound: Flux {}  |  {}  |  uptime {}",
                crate::version::VERSION,
                if snapshot.native_running { "RUNNING" } else { "STOPPED" },
                format_duration(snapshot.uptime_secs),
            )))
            .style(Style::default().add_modifier(Modifier::BOLD))
            .block(Block::default().borders(Borders::ALL).title(" Server "));
            frame.render_widget(title, root[0]);

            let rows = vec![
                Row::new(vec!["Players".to_string(), snapshot.players.to_string(), "Active worlds".to_string(), snapshot.active_worlds.to_string()]),
                Row::new(vec!["System worlds".to_string(), snapshot.active_system_worlds.to_string(), "World threads".to_string(), (snapshot.active_worlds + snapshot.active_system_worlds).to_string()]),
                Row::new(vec!["Average world TPS".to_string(), format!("{:.1}", snapshot.average_world_tps), "Minimum world TPS".to_string(), format!("{:.1}", snapshot.minimum_world_tps)]),
                Row::new(vec!["Estimated avg ping".to_string(), format!("{} ms", snapshot.average_ping_millis), "Estimated max ping".to_string(), format!("{} ms", snapshot.max_ping_millis)]),
                Row::new(vec!["TCP connections".to_string(), snapshot.active_tcp_connections.to_string(), "Bridge connections".to_string(), snapshot.bridge_connections.to_string()]),
                Row::new(vec!["Async tasks".to_string(), snapshot.tracked_async_tasks.to_string(), "Plugins".to_string(), snapshot.plugins.to_string()]),
                Row::new(vec!["Accepted".to_string(), snapshot.accepted_connections.to_string(), "Rejected".to_string(), snapshot.rejected_connections.to_string()]),
                Row::new(vec!["RX total".to_string(), format_bytes(snapshot.received_bytes), "TX total".to_string(), format_bytes(snapshot.sent_bytes)]),
                Row::new(vec!["RX rate".to_string(), format!("{}/s", format_bytes(snapshot.received_bytes_per_sec)), "TX rate".to_string(), format!("{}/s", format_bytes(snapshot.sent_bytes_per_sec))]),
                Row::new(vec!["Runtime".to_string(), runtime_name().to_string(), "Native state".to_string(), if snapshot.native_running { "running".to_string() } else { "stopped".to_string() }]),
            ];
            let table = Table::new(
                rows,
                [Constraint::Length(20), Constraint::Length(18), Constraint::Length(22), Constraint::Min(14)],
            )
            .block(Block::default().borders(Borders::ALL).title(" Live metrics "));
            frame.render_widget(table, root[1]);

            let visible_height = root[2].height.saturating_sub(2) as usize;
            let start = recent_logs.len().saturating_sub(visible_height);
            let text = Text::from(
                recent_logs[start..]
                    .iter()
                    .cloned()
                    .map(Line::from)
                    .collect::<Vec<_>>(),
            );
            let logs_widget = Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .block(Block::default().borders(Borders::ALL).title(" Recent logs "));
            frame.render_widget(logs_widget, root[2]);

            frame.render_widget(Paragraph::new("q / Esc: graceful shutdown"), root[3]);
        })?;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                    let _ = shutdown.try_send(());
                    break;
                }
            }
        }
    }

    Ok(())
}

fn runtime_name() -> &'static str {
    #[cfg(feature = "runtime-tokio")]
    { "tokio" }
    #[cfg(feature = "runtime-smol")]
    { "smol" }
}

fn format_duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    if days > 0 {
        format!("{days}d {hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{} {}", bytes, UNITS[unit]) } else { format!("{value:.1} {}", UNITS[unit]) }
}
