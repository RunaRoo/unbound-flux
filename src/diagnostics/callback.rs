use chrono::Local;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Mutex, OnceLock, RwLock,
    },
    time::Instant,
};

static STATE: OnceLock<CallbackState> = OnceLock::new();

struct CallbackState {
    sequence: AtomicU64,
    capacity: AtomicUsize,
    active: Mutex<BTreeMap<u64, CallbackSnapshot>>,
    history: Mutex<VecDeque<CallbackSnapshot>>,
    last: RwLock<Option<CallbackSnapshot>>,
}

impl Default for CallbackState {
    fn default() -> Self {
        Self {
            sequence: AtomicU64::new(1),
            capacity: AtomicUsize::new(512),
            active: Mutex::new(BTreeMap::new()),
            history: Mutex::new(VecDeque::with_capacity(512)),
            last: RwLock::new(None),
        }
    }
}

fn state() -> &'static CallbackState {
    STATE.get_or_init(CallbackState::default)
}

#[derive(Debug, Clone)]
pub struct CallbackSnapshot {
    pub id: u64,
    pub domain: String,
    pub name: String,
    pub subject: String,
    pub entered_at: String,
    pub thread: String,
    pub status: String,
    pub elapsed_micros: Option<u64>,
    pub detail: Option<String>,
}

impl CallbackSnapshot {
    pub fn summary(&self) -> String {
        let elapsed = self
            .elapsed_micros
            .map(|value| format!("{value}us"))
            .unwrap_or_else(|| "active".to_owned());
        let detail = self
            .detail
            .as_deref()
            .map(|value| format!(" detail={value}"))
            .unwrap_or_default();
        format!(
            "#{} {}::{} subject={} status={} elapsed={} thread={}{}",
            self.id,
            self.domain,
            self.name,
            self.subject,
            self.status,
            elapsed,
            self.thread,
            detail,
        )
    }
}

pub fn configure(history_capacity: usize) {
    state()
        .capacity
        .store(history_capacity.max(1), Ordering::Relaxed);
}

pub fn enter(
    domain: impl Into<String>,
    name: impl Into<String>,
    subject: impl Into<String>,
) -> CallbackGuard {
    let state = state();
    let id = state.sequence.fetch_add(1, Ordering::Relaxed);
    let domain = domain.into();
    let name = name.into();
    let subject = subject.into();
    let snapshot = CallbackSnapshot {
        id,
        domain: domain.clone(),
        name: name.clone(),
        subject: subject.clone(),
        entered_at: Local::now().to_rfc3339(),
        thread: std::thread::current().name().unwrap_or("unnamed").to_owned(),
        status: "active".to_owned(),
        elapsed_micros: None,
        detail: None,
    };
    state
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(id, snapshot.clone());
    *state
        .last
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot);
    tracing::trace!(
        target: "flux_callback",
        callback_id = id,
        domain = %domain,
        callback = %name,
        subject = %subject,
        "callback enter"
    );
    CallbackGuard {
        id,
        domain,
        name,
        subject,
        started: Instant::now(),
        completed: false,
    }
}

pub struct CallbackGuard {
    id: u64,
    domain: String,
    name: String,
    subject: String,
    started: Instant,
    completed: bool,
}

impl CallbackGuard {
    pub fn finish(&mut self, status: &str, detail: Option<String>) {
        if self.completed {
            return;
        }
        self.completed = true;
        complete(
            self.id,
            &self.domain,
            &self.name,
            &self.subject,
            self.started,
            status,
            detail,
        );
    }

    pub fn finish_ok(&mut self) {
        self.finish("ok", None);
    }

    pub fn finish_error(&mut self, detail: impl Into<String>) {
        self.finish("error", Some(detail.into()));
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        if !self.completed {
            let status = if std::thread::panicking() {
                "panic"
            } else {
                "completed"
            };
            complete(
                self.id,
                &self.domain,
                &self.name,
                &self.subject,
                self.started,
                status,
                None,
            );
            self.completed = true;
        }
    }
}

fn complete(
    id: u64,
    domain: &str,
    name: &str,
    subject: &str,
    started: Instant,
    status: &str,
    detail: Option<String>,
) {
    let state = state();
    let entered_at = state
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&id)
        .map(|snapshot| snapshot.entered_at)
        .unwrap_or_else(|| Local::now().to_rfc3339());
    let elapsed_micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let snapshot = CallbackSnapshot {
        id,
        domain: domain.to_owned(),
        name: name.to_owned(),
        subject: subject.to_owned(),
        entered_at,
        thread: std::thread::current().name().unwrap_or("unnamed").to_owned(),
        status: status.to_owned(),
        elapsed_micros: Some(elapsed_micros),
        detail: detail.clone(),
    };
    *state
        .last
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot.clone());
    let mut history = state
        .history
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let capacity = state.capacity.load(Ordering::Relaxed).max(1);
    while history.len() >= capacity {
        history.pop_front();
    }
    history.push_back(snapshot);
    tracing::trace!(
        target: "flux_callback",
        callback_id = id,
        domain = %domain,
        callback = %name,
        subject = %subject,
        status = %status,
        elapsed_micros,
        detail = detail.as_deref().unwrap_or(""),
        "callback exit"
    );
}

pub fn last() -> Option<CallbackSnapshot> {
    state()
        .last
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

pub fn active() -> Vec<CallbackSnapshot> {
    state()
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .cloned()
        .collect()
}

pub fn recent(limit: usize) -> Vec<CallbackSnapshot> {
    let history = state()
        .history
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let skip = history.len().saturating_sub(limit);
    history.iter().skip(skip).cloned().collect()
}
