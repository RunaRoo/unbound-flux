//! Native macOS `.app` host for Unbound: Flux.
//!
//! This binary is intentionally separate from `src/main.rs`.  The ordinary
//! server remains a normal CLI process; this AppKit host supervises that binary
//! through stdin/stdout so a server panic cannot tear down the GUI.  No Vanilla
//! foreign code is linked into the GUI executable itself.

#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]
#![cfg_attr(target_os = "macos", allow(unsafe_op_in_unsafe_fn))]

#[cfg(not(target_os = "macos"))]
compile_error!("the `unbound-flux-macos` binary is macOS-only and must be packaged inside Unbound Flux.app");

#[cfg(target_os = "macos")]
mod app {
    use anyhow::{bail, Context, Result};
    use std::{
        collections::VecDeque,
        ffi::{c_char, c_void, CStr, CString},
        fs,
        io::{BufRead, BufReader, Write},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, Command, Stdio},
        ptr,
        sync::{mpsc::{self, Receiver, Sender}, Mutex, OnceLock},
        thread,
        time::{Duration, Instant},
    };

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type Bool = i8;

    const YES: Bool = 1;
    const NO: Bool = 0;
    const NS_WINDOW_STYLE_TITLED: usize = 1 << 0;
    const NS_WINDOW_STYLE_CLOSABLE: usize = 1 << 1;
    const NS_WINDOW_STYLE_MINIATURIZABLE: usize = 1 << 2;
    const NS_BACKING_STORE_BUFFERED: usize = 2;
    const NS_APPLICATION_ACTIVATION_POLICY_REGULAR: isize = 0;
    const WINDOW_WIDTH: f64 = 1040.0;
    const WINDOW_HEIGHT: f64 = 700.0;
    const MAX_LOG_LINES: usize = 1_200;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSPoint { x: f64, y: f64 }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSSize { width: f64, height: f64 }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRect { origin: NSPoint, size: NSSize }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect { origin: NSPoint { x, y }, size: NSSize { width, height } }
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra_bytes: usize) -> Id;
        fn objc_registerClassPair(cls: Id);
        fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> Bool;

        // Declare objc_msgSend exactly once. Rust warns when one foreign symbol
        // is redeclared with incompatible signatures. Objective-C message sends
        // are ABI-polymorphic, so typed adapters below cast this one symbol to
        // the exact signature required at each call site.
        #[link_name = "objc_msgSend"]
        fn objc_msg_send(receiver: Id, selector: Sel) -> Id;
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}


    #[inline]
    unsafe fn msg_id0(receiver: Id, selector: Sel) -> Id {
        objc_msg_send(receiver, selector)
    }

    #[inline]
    unsafe fn msg_void0(receiver: Id, selector: Sel) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(raw);
        send(receiver, selector);
    }

    #[inline]
    unsafe fn msg_cstr0(receiver: Id, selector: Sel) -> *const c_char {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel) -> *const c_char = std::mem::transmute(raw);
        send(receiver, selector)
    }

    #[inline]
    unsafe fn msg_id_id(receiver: Id, selector: Sel, value: Id) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value)
    }

    #[inline]
    unsafe fn msg_void_id(receiver: Id, selector: Sel, value: Id) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(raw);
        send(receiver, selector, value);
    }

    #[inline]
    unsafe fn msg_void_sel(receiver: Id, selector: Sel, value: Sel) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, Sel) = std::mem::transmute(raw);
        send(receiver, selector, value);
    }

    #[inline]
    unsafe fn msg_void_bool(receiver: Id, selector: Sel, value: Bool) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, Bool) = std::mem::transmute(raw);
        send(receiver, selector, value);
    }

    #[inline]
    unsafe fn msg_void_isize(receiver: Id, selector: Sel, value: isize) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, isize) = std::mem::transmute(raw);
        send(receiver, selector, value);
    }

    #[inline]
    unsafe fn msg_void_rect(receiver: Id, selector: Sel, value: NSRect) {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, NSRect) = std::mem::transmute(raw);
        send(receiver, selector, value);
    }

    #[inline]
    unsafe fn msg_id_f64(receiver: Id, selector: Sel, value: f64) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, f64) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value)
    }

    #[inline]
    unsafe fn msg_id_f64_f64(receiver: Id, selector: Sel, first: f64, second: f64) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, f64, f64) -> Id = std::mem::transmute(raw);
        send(receiver, selector, first, second)
    }

    #[inline]
    unsafe fn msg_id_f64x4(receiver: Id, selector: Sel, a: f64, b: f64, c: f64, d: f64) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, f64, f64, f64, f64) -> Id = std::mem::transmute(raw);
        send(receiver, selector, a, b, c, d)
    }

    #[inline]
    unsafe fn msg_id_cstr(receiver: Id, selector: Sel, value: *const c_char) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value)
    }

    #[inline]
    unsafe fn msg_id_rect(receiver: Id, selector: Sel, value: NSRect) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, NSRect) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value)
    }

    #[inline]
    unsafe fn msg_id_rect_bool(receiver: Id, selector: Sel, value: NSRect, flag: Bool) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, NSRect, Bool) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value, flag)
    }

    #[inline]
    unsafe fn msg_id_rect_usize_usize_bool(receiver: Id, selector: Sel, value: NSRect, style: usize, backing: usize, defer: Bool) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, Bool) -> Id = std::mem::transmute(raw);
        send(receiver, selector, value, style, backing, defer)
    }

    #[inline]
    unsafe fn msg_id_f64_id_sel_id_bool(receiver: Id, selector: Sel, interval: f64, target: Id, action: Sel, user_info: Id, repeats: Bool) -> Id {
        let raw: unsafe extern "C" fn(Id, Sel) -> Id = objc_msg_send;

        let send: unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, Bool) -> Id = std::mem::transmute(raw);
        send(receiver, selector, interval, target, action, user_info, repeats)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ServerPhase { Stopped, Loading, Running, Stopping, Crashed }

    impl Default for ServerPhase {
        fn default() -> Self { Self::Stopped }
    }

    #[derive(Debug, Clone, Default)]
    struct DashboardMetrics {
        players: u64,
        active_worlds: u64,
        entities: u64,
        tick_ms: f64,
        p95_tick_ms: f64,
        tick_utilisation_percent: f64,
        p95_tick_utilisation_percent: f64,
        rx_per_sec: u64,
        tx_per_sec: u64,
        rss_kib: u64,
        cpu_percent: f64,
        uptime_secs: u64,
    }

    enum ProcessEvent { Line(String) }

    struct ServerProcess {
        child: Child,
        stdin: ChildStdin,
        events: Receiver<ProcessEvent>,
        pid: u32,
        started: Instant,
        last_status_query: Instant,
        last_process_sample: Instant,
        universe: String,
    }

    struct AppState {
        server_root: PathBuf,
        server_binary: PathBuf,
        universes: Vec<String>,
        phase: ServerPhase,
        process: Option<ServerProcess>,
        metrics: DashboardMetrics,
        logs: VecDeque<String>,
        log_revision: u64,
        status_message: String,
        crash_reason: Option<String>,
        crash_report: Option<PathBuf>,
        pending_delete: Option<(String, Instant)>,
    }

    impl AppState {
        fn new(server_root: PathBuf, server_binary: PathBuf) -> Result<Self> {
            fs::create_dir_all(server_root.join("universes"))
                .with_context(|| format!("create {}", server_root.join("universes").display()))?;
            let mut state = Self {
                server_root,
                server_binary,
                universes: Vec::new(),
                phase: ServerPhase::Stopped,
                process: None,
                metrics: DashboardMetrics::default(),
                logs: VecDeque::new(),
                log_revision: 0,
                status_message: "Select a universe and start the server.".into(),
                crash_reason: None,
                crash_report: None,
                pending_delete: None,
            };
            state.refresh_universes()?;
            if state.universes.is_empty() {
                state.create_universe("universe1")?;
            }
            Ok(state)
        }

        fn push_log(&mut self, line: impl Into<String>) {
            let line = line.into();
            if line.trim().is_empty() { return; }
            while self.logs.len() >= MAX_LOG_LINES { self.logs.pop_front(); }
            self.logs.push_back(line);
            self.log_revision = self.log_revision.wrapping_add(1);
        }

        fn refresh_universes(&mut self) -> Result<()> {
            let root = self.server_root.join("universes");
            let mut names = Vec::new();
            for entry in fs::read_dir(&root).with_context(|| format!("read {}", root.display()))? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() { continue; }
                if let Some(name) = entry.file_name().to_str() {
                    if valid_universe_name(name) { names.push(name.to_owned()); }
                }
            }
            names.sort_by_key(|name| name.to_ascii_lowercase());
            self.universes = names;
            Ok(())
        }

        fn create_universe(&mut self, requested: &str) -> Result<String> {
            let name = if requested.trim().is_empty() {
                next_universe_name(&self.universes)
            } else {
                normalize_universe_name(requested)?
            };
            let root = self.server_root.join("universes").join(&name);
            if root.exists() { bail!("Universe '{name}' already exists"); }
            for subdir in ["config", "storage/universe", "storage/player", "crashes", "worldgen_tuning"] {
                fs::create_dir_all(root.join(subdir))?;
            }
            write_universe_config(&self.server_root, &name)?;
            self.refresh_universes()?;
            self.status_message = format!("Created universe '{name}'.");
            Ok(name)
        }

        fn delete_universe(&mut self, name: &str) -> Result<()> {
            if self.process.is_some() { bail!("Stop the server before deleting a universe"); }
            let name = normalize_universe_name(name)?;
            let path = self.server_root.join("universes").join(&name);
            if !path.is_dir() { bail!("Universe '{name}' does not exist"); }
            fs::remove_dir_all(&path).with_context(|| format!("delete {}", path.display()))?;
            self.refresh_universes()?;
            self.pending_delete = None;
            self.status_message = format!("Deleted universe '{name}'.");
            Ok(())
        }

        fn start_server(&mut self, universe: &str) -> Result<()> {
            if self.process.is_some() { bail!("Server is already running"); }
            let universe = normalize_universe_name(universe)?;
            if !self.universes.iter().any(|value| value == &universe) {
                bail!("Unknown universe '{universe}'");
            }
            write_universe_config(&self.server_root, &universe)?;
            let config = self.server_root.join("universes").join(&universe).join("config/flux.toml");
            let relative_config = config.strip_prefix(&self.server_root).unwrap_or(&config);

            let mut child = Command::new(&self.server_binary)
                .current_dir(&self.server_root)
                .arg("--config")
                .arg(relative_config)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .with_context(|| format!("start {}", self.server_binary.display()))?;
            let stdin = child.stdin.take().context("server child did not expose stdin")?;
            let stdout = child.stdout.take().context("server child did not expose stdout")?;
            let stderr = child.stderr.take().context("server child did not expose stderr")?;
            let (sender, receiver) = mpsc::channel();
            spawn_reader(stdout, sender.clone());
            spawn_reader(stderr, sender);

            let pid = child.id();
            self.process = Some(ServerProcess {
                child,
                stdin,
                events: receiver,
                pid,
                started: Instant::now(),
                last_status_query: Instant::now() - Duration::from_secs(2),
                last_process_sample: Instant::now() - Duration::from_secs(2),
                universe: universe.clone(),
            });
            self.phase = ServerPhase::Loading;
            self.metrics = DashboardMetrics::default();
            self.crash_reason = None;
            self.crash_report = None;
            self.status_message = format!("Loading Server…  universe={universe}");
            self.push_log(format!("[GUI] Loading Server… selected universe '{universe}'"));
            Ok(())
        }

        fn send_command(&mut self, command: &str, echo: bool) -> Result<()> {
            let process = self.process.as_mut().context("Server is not running")?;
            let command = command.trim();
            if command.is_empty() { return Ok(()); }
            process.stdin.write_all(command.as_bytes())?;
            process.stdin.write_all(b"\n")?;
            process.stdin.flush()?;
            if echo { self.push_log(format!("> {command}")); }
            Ok(())
        }

        fn request_stop(&mut self) -> Result<()> {
            if self.process.is_none() { return Ok(()); }
            self.phase = ServerPhase::Stopping;
            self.status_message = "Stopping Server…".into();
            self.send_command("stop", false)
        }

        fn poll(&mut self) {
            let mut received = Vec::new();
            let mut exited = None;
            let mut status_query_due = false;
            let mut process_sample_due = false;
            let mut pid = 0;
            if let Some(process) = self.process.as_mut() {
                while let Ok(event) = process.events.try_recv() {
                    match event { ProcessEvent::Line(line) => received.push(line) }
                }
                match process.child.try_wait() {
                    Ok(Some(status)) => exited = Some(status),
                    Ok(None) => {}
                    Err(error) => {
                        self.crash_reason = Some(format!("failed to query child process: {error}"));
                        exited = process.child.wait().ok();
                    }
                }
                if process.last_status_query.elapsed() >= Duration::from_millis(750) {
                    process.last_status_query = Instant::now();
                    status_query_due = true;
                }
                if process.last_process_sample.elapsed() >= Duration::from_millis(900) {
                    process.last_process_sample = Instant::now();
                    process_sample_due = true;
                    pid = process.pid;
                }
                self.metrics.uptime_secs = process.started.elapsed().as_secs();
            }

            for line in received {
                self.consume_server_line(line);
            }
            if status_query_due {
                let _ = self.send_command("__gui_status", false);
            }
            if process_sample_due {
                if let Some((rss_kib, cpu_percent)) = sample_process(pid) {
                    self.metrics.rss_kib = rss_kib;
                    self.metrics.cpu_percent = cpu_percent;
                }
            }
            if let Some(status) = exited {
                let universe = self.process.as_ref().map(|process| process.universe.clone()).unwrap_or_default();
                self.process = None;
                if status.success() && self.phase == ServerPhase::Stopping {
                    self.phase = ServerPhase::Stopped;
                    self.status_message = format!("Server stopped.  universe={universe}");
                    self.push_log("[GUI] Server stopped cleanly.");
                } else if status.success() {
                    self.phase = ServerPhase::Stopped;
                    self.status_message = "Server process exited.".into();
                    self.push_log("[GUI] Server process exited.");
                } else {
                    self.phase = ServerPhase::Crashed;
                    let reason = self.crash_reason.clone().unwrap_or_else(|| format!("process exited with {status}"));
                    self.crash_reason = Some(reason.clone());
                    if self.crash_report.is_none() {
                        self.crash_report = newest_crash_report(&self.server_root, &universe);
                    }
                    self.status_message = "Server Crashed!".into();
                    self.push_log(format!("[GUI] SERVER CRASHED: {reason}"));
                }
            }
        }

        fn consume_server_line(&mut self, line: String) {
            if line.contains("FLUX_GUI_METRICS") {
                self.metrics.players = field_u64(&line, "players").unwrap_or(self.metrics.players);
                self.metrics.active_worlds = field_u64(&line, "active_worlds").unwrap_or(self.metrics.active_worlds);
                self.metrics.entities = field_u64(&line, "entities").unwrap_or(self.metrics.entities);
                self.metrics.tick_ms = field_f64(&line, "tick_ms").unwrap_or(self.metrics.tick_ms);
                self.metrics.p95_tick_ms = field_f64(&line, "p95_tick_ms").unwrap_or(self.metrics.p95_tick_ms);
                self.metrics.tick_utilisation_percent = field_f64(&line, "tick_utilisation_percent").unwrap_or(self.metrics.tick_utilisation_percent);
                self.metrics.p95_tick_utilisation_percent = field_f64(&line, "p95_tick_utilisation_percent").unwrap_or(self.metrics.p95_tick_utilisation_percent);
                self.metrics.rx_per_sec = field_u64(&line, "rx_per_sec").unwrap_or(self.metrics.rx_per_sec);
                self.metrics.tx_per_sec = field_u64(&line, "tx_per_sec").unwrap_or(self.metrics.tx_per_sec);
                return;
            }
            if line.contains("Server up and running") {
                self.phase = ServerPhase::Running;
                self.status_message = "Server Online".into();
            }
            if let Some(code) = extract_bracket_code(&line, "Flux failed [").or_else(|| extract_bracket_code(&line, "Flux panic [")) {
                self.crash_reason = Some(code);
            }
            if let Some((_, path)) = line.split_once("Crash report:") {
                let path = PathBuf::from(path.trim());
                self.crash_report = Some(if path.is_absolute() { path } else { self.server_root.join(path) });
            }
            self.push_log(line);
        }

        fn shutdown_child_for_app_exit(&mut self) {
            let Some(mut process) = self.process.take() else { return; };
            let _ = process.stdin.write_all(b"stop\n");
            let _ = process.stdin.flush();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if process.child.try_wait().ok().flatten().is_some() { return; }
                thread::sleep(Duration::from_millis(50));
            }
            let _ = process.child.kill();
            let _ = process.child.wait();
        }
    }

    #[derive(Default)]
    struct UiHandles {
        delegate: usize,
        window: usize,
        universe_popup: usize,
        universe_name: usize,
        start_button: usize,
        delete_button: usize,
        status: usize,
        log_view: usize,
        command_field: usize,
        players: usize,
        worlds: usize,
        memory: usize,
        cpu: usize,
        tick: usize,
        network: usize,
        uptime: usize,
        entities: usize,
        crash_title: usize,
        crash_reason: usize,
        crash_path: usize,
        last_log_revision: u64,
    }

    static STATE: OnceLock<Mutex<AppState>> = OnceLock::new();
    static UI: OnceLock<Mutex<UiHandles>> = OnceLock::new();

    pub fn run() -> Result<()> {
        let (server_root, server_binary) = locate_bundle()?;
        let state = AppState::new(server_root, server_binary)?;
        STATE.set(Mutex::new(state)).map_err(|_| anyhow::anyhow!("GUI state already initialized"))?;
        UI.set(Mutex::new(UiHandles::default())).map_err(|_| anyhow::anyhow!("GUI handles already initialized"))?;
        unsafe { run_appkit() }
    }

    fn locate_bundle() -> Result<(PathBuf, PathBuf)> {
        let executable = std::env::current_exe().context("resolve macOS GUI executable")?;
        let macos = executable.parent().context("GUI executable has no parent")?;
        let contents = macos.parent().context("GUI executable is not inside Contents/MacOS")?;
        let app = contents.parent().context("GUI executable is not inside an .app bundle")?;
        if contents.file_name().and_then(|value| value.to_str()) != Some("Contents")
            || app.extension().and_then(|value| value.to_str()) != Some("app")
        {
            bail!("macosapp.rs is an .app-only host; build with scripts/build-macos-app.py and launch 'Unbound Flux.app'");
        }
        let server_root = contents.join("Resources/server");
        let server_binary = server_root.join("bin/unbound-flux");
        if !server_binary.is_file() {
            bail!("bundled server executable is missing: {}", server_binary.display());
        }
        Ok((server_root, server_binary))
    }

    fn spawn_reader<R: std::io::Read + Send + 'static>(reader: R, sender: Sender<ProcessEvent>) {
        thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                match line {
                    Ok(line) => { let _ = sender.send(ProcessEvent::Line(line)); }
                    Err(error) => {
                        let _ = sender.send(ProcessEvent::Line(format!("[GUI reader error] {error}")));
                        break;
                    }
                }
            }
        });
    }

    fn valid_universe_name(name: &str) -> bool { normalize_universe_name(name).is_ok() }

    fn normalize_universe_name(name: &str) -> Result<String> {
        let name = name.trim();
        if name.is_empty() { bail!("Universe name cannot be empty"); }
        if name.len() > 64 { bail!("Universe name cannot exceed 64 bytes"); }
        if name == "." || name == ".." || name.contains('/') || name.contains('\\') || name.contains("..") {
            bail!("Universe name cannot contain path traversal or separators");
        }
        if !name.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, ' ' | '_' | '-' | '.')) {
            bail!("Universe name may contain letters, digits, spaces, '.', '_' and '-' only");
        }
        Ok(name.to_owned())
    }

    fn next_universe_name(existing: &[String]) -> String {
        for index in 1..10_000 {
            let name = format!("universe{index}");
            if !existing.iter().any(|value| value == &name) { return name; }
        }
        "universe-new".into()
    }

    fn write_universe_config(server_root: &Path, universe: &str) -> Result<()> {
        let universe = normalize_universe_name(universe)?;
        let base = server_root.join("config/flux.toml");
        let source = fs::read_to_string(&base).with_context(|| format!("read base config {}", base.display()))?;
        let mut config: toml::Value = toml::from_str(&source).context("parse bundled base config")?;
        let prefix = format!("universes/{universe}");
        let strings = [
            (&["filesystem", "storage_directory"][..], format!("{prefix}/storage")),
            (&["filesystem", "universe_directory"][..], format!("{prefix}/storage/universe")),
            (&["filesystem", "player_directory"][..], format!("{prefix}/storage/player")),
            (&["filesystem", "assets_directory"][..], "assets".into()),
            (&["filesystem", "mods_directory"][..], "mods".into()),
            (&["filesystem", "plugins_directory"][..], "plugins".into()),
            (&["filesystem", "logs_directory"][..], format!("{prefix}/logs")),
            (&["filesystem", "crash_directory"][..], format!("{prefix}/crashes")),
            (&["filesystem", "reports_directory"][..], format!("{prefix}/reports")),
            (&["filesystem", "worldgen_tuning_directory"][..], format!("{prefix}/worldgen_tuning")),
            (&["logging", "directory"][..], format!("{prefix}/logs")),
            (&["logging", "console_color"][..], "never".into()),
            (&["crash", "directory"][..], format!("{prefix}/crashes")),
        ];
        for (path, value) in strings { set_toml_value(&mut config, path, toml::Value::String(value))?; }
        set_toml_value(&mut config, &["logging", "file"], toml::Value::Boolean(false))?;
        set_toml_value(&mut config, &["logging", "console"], toml::Value::Boolean(true))?;
        set_toml_value(&mut config, &["crash", "enabled"], toml::Value::Boolean(true))?;

        let target = server_root.join(&prefix).join("config/flux.toml");
        if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
        fs::write(&target, toml::to_string_pretty(&config)?).with_context(|| format!("write {}", target.display()))?;
        Ok(())
    }

    fn set_toml_value(root: &mut toml::Value, path: &[&str], value: toml::Value) -> Result<()> {
        if path.is_empty() { bail!("empty TOML path"); }
        let mut current = root;
        for segment in &path[..path.len() - 1] {
            if !current.is_table() { *current = toml::Value::Table(toml::map::Map::new()); }
            let table = current.as_table_mut().context("TOML path is not a table")?;
            current = table.entry((*segment).to_owned()).or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        }
        let table = current.as_table_mut().context("TOML parent is not a table")?;
        table.insert(path[path.len() - 1].to_owned(), value);
        Ok(())
    }

    fn field_token<'a>(line: &'a str, key: &str) -> Option<&'a str> {
        let needle = format!("{key}=");
        let start = line.find(&needle)? + needle.len();
        let rest = &line[start..];
        Some(rest.split_whitespace().next()?.trim_matches(|c| c == ',' || c == '"'))
    }
    fn field_u64(line: &str, key: &str) -> Option<u64> { field_token(line, key)?.parse().ok() }
    fn field_f64(line: &str, key: &str) -> Option<f64> { field_token(line, key)?.parse().ok() }

    fn extract_bracket_code(line: &str, prefix: &str) -> Option<String> {
        let start = line.find(prefix)? + prefix.len();
        let end = line[start..].find(']')? + start;
        Some(line[start..end].to_owned())
    }

    fn sample_process(pid: u32) -> Option<(u64, f64)> {
        let output = Command::new("/bin/ps")
            .args(["-o", "rss=,%cpu=", "-p", &pid.to_string()])
            .output().ok()?;
        if !output.status.success() { return None; }
        let line = String::from_utf8_lossy(&output.stdout);
        let mut values = line.split_whitespace();
        let rss = values.next()?.parse().ok()?;
        let cpu = values.next()?.parse().ok()?;
        Some((rss, cpu))
    }

    fn newest_crash_report(server_root: &Path, universe: &str) -> Option<PathBuf> {
        let directory = server_root.join("universes").join(universe).join("crashes");
        fs::read_dir(directory).ok()?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let modified = entry.metadata().ok()?.modified().ok()?;
                Some((modified, entry.path()))
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(_, path)| path)
    }

    fn format_bytes(bytes: u64) -> String {
        const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
        let mut value = bytes as f64;
        let mut unit = 0;
        while value >= 1024.0 && unit + 1 < UNITS.len() { value /= 1024.0; unit += 1; }
        if unit == 0 { format!("{bytes} {}", UNITS[unit]) } else { format!("{value:.1} {}", UNITS[unit]) }
    }

    fn format_uptime(seconds: u64) -> String {
        let hours = seconds / 3600;
        let minutes = (seconds % 3600) / 60;
        let seconds = seconds % 60;
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }

    unsafe fn run_appkit() -> Result<()> {
        let pool = msg_id0(class("NSAutoreleasePool"), selector("new"));
        let delegate_class = register_delegate_class()?;
        let delegate = msg_id0(delegate_class, selector("new"));
        let app = msg_id0(class("NSApplication"), selector("sharedApplication"));
        msg_void_isize(app, selector("setActivationPolicy:"), NS_APPLICATION_ACTIVATION_POLICY_REGULAR);
        msg_void_id(app, selector("setDelegate:"), delegate);
        if let Some(ui) = UI.get() { ui.lock().unwrap().delegate = delegate as usize; }
        msg_void0(app, selector("run"));
        msg_void0(pool, selector("drain"));
        Ok(())
    }

    unsafe fn register_delegate_class() -> Result<Id> {
        let name = CString::new("FluxMacAppDelegate")?;
        let existing = objc_getClass(name.as_ptr());
        if !existing.is_null() { return Ok(existing); }
        let superclass = class("NSObject");
        let cls = objc_allocateClassPair(superclass, name.as_ptr(), 0);
        if cls.is_null() { bail!("objc_allocateClassPair failed"); }
        add_method(cls, "applicationDidFinishLaunching:", application_did_finish_launching as *const c_void, "v@:@")?;
        add_method(cls, "applicationShouldTerminateAfterLastWindowClosed:", should_terminate_after_last_window as *const c_void, "c@:@")?;
        add_method(cls, "applicationWillTerminate:", application_will_terminate as *const c_void, "v@:@")?;
        add_method(cls, "timerFired:", timer_fired as *const c_void, "v@:@")?;
        add_method(cls, "toggleServer:", toggle_server as *const c_void, "v@:@")?;
        add_method(cls, "sendCommand:", send_command as *const c_void, "v@:@")?;
        add_method(cls, "createUniverse:", create_universe as *const c_void, "v@:@")?;
        add_method(cls, "deleteUniverse:", delete_universe as *const c_void, "v@:@")?;
        objc_registerClassPair(cls);
        Ok(cls)
    }

    unsafe fn add_method(cls: Id, name: &str, imp: *const c_void, types: &str) -> Result<()> {
        let types = CString::new(types)?;
        if class_addMethod(cls, selector(name), imp, types.as_ptr()) == NO {
            bail!("failed to install Objective-C method {name}");
        }
        Ok(())
    }

    unsafe extern "C" fn application_did_finish_launching(this: Id, _: Sel, _: Id) {
        if let Err(error) = build_window(this) {
            eprintln!("Flux macOS GUI initialization failed: {error:#}");
            if let Some(state) = STATE.get() {
                state.lock().unwrap().status_message = format!("GUI initialization failed: {error:#}");
            }
        }
    }

    unsafe extern "C" fn should_terminate_after_last_window(_: Id, _: Sel, _: Id) -> Bool { YES }

    unsafe extern "C" fn application_will_terminate(_: Id, _: Sel, _: Id) {
        if let Some(state) = STATE.get() { state.lock().unwrap().shutdown_child_for_app_exit(); }
    }

    unsafe extern "C" fn timer_fired(_: Id, _: Sel, _: Id) {
        if let Some(state) = STATE.get() { state.lock().unwrap().poll(); }
        refresh_ui();
    }

    unsafe extern "C" fn toggle_server(_: Id, _: Sel, _: Id) {
        let selected = selected_universe();
        if let Some(state) = STATE.get() {
            let mut state = state.lock().unwrap();
            let result = if state.process.is_some() { state.request_stop() } else { state.start_server(&selected) };
            if let Err(error) = result {
                state.status_message = format!("Cannot change server state: {error:#}");
                state.push_log(format!("[GUI] {error:#}"));
            }
        }
        refresh_ui();
    }

    unsafe extern "C" fn send_command(_: Id, _: Sel, _: Id) {
        let command = UI.get().map(|ui| nsstring_value(ui.lock().unwrap().command_field as Id)).unwrap_or_default();
        if command.trim().is_empty() { return; }
        if let Some(state) = STATE.get() {
            let mut state = state.lock().unwrap();
            if let Err(error) = state.send_command(&command, true) {
                state.status_message = format!("Command failed: {error:#}");
            }
        }
        if let Some(ui) = UI.get() { set_string_value(ui.lock().unwrap().command_field as Id, ""); }
        refresh_ui();
    }

    unsafe extern "C" fn create_universe(_: Id, _: Sel, _: Id) {
        let requested = UI.get().map(|ui| nsstring_value(ui.lock().unwrap().universe_name as Id)).unwrap_or_default();
        let mut created = None;
        if let Some(state) = STATE.get() {
            let mut state = state.lock().unwrap();
            match state.create_universe(&requested) {
                Ok(name) => created = Some(name),
                Err(error) => state.status_message = format!("Create failed: {error:#}"),
            }
        }
        refresh_universe_popup(created.as_deref());
        if let Some(ui) = UI.get() { set_string_value(ui.lock().unwrap().universe_name as Id, ""); }
        refresh_ui();
    }

    unsafe extern "C" fn delete_universe(_: Id, _: Sel, _: Id) {
        let selected = selected_universe();
        if selected.is_empty() { return; }
        if let Some(state) = STATE.get() {
            let mut state = state.lock().unwrap();
            if state.process.is_some() {
                state.status_message = "Stop the server before deleting a universe.".into();
            } else {
                let confirmed = state.pending_delete.as_ref().is_some_and(|(name, time)| name == &selected && time.elapsed() < Duration::from_secs(6));
                if confirmed {
                    if let Err(error) = state.delete_universe(&selected) {
                        state.status_message = format!("Delete failed: {error:#}");
                    }
                } else {
                    state.pending_delete = Some((selected.clone(), Instant::now()));
                    state.status_message = format!("Delete '{selected}'? Click Delete again within 6 seconds to confirm.");
                }
            }
        }
        refresh_universe_popup(None);
        refresh_ui();
    }

    unsafe fn build_window(delegate: Id) -> Result<()> {
        let window = msg_id_rect_usize_usize_bool(
            msg_id0(class("NSWindow"), selector("alloc")),
            selector("initWithContentRect:styleMask:backing:defer:"),
            rect(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
            NS_WINDOW_STYLE_TITLED | NS_WINDOW_STYLE_CLOSABLE | NS_WINDOW_STYLE_MINIATURIZABLE,
            NS_BACKING_STORE_BUFFERED,
            NO,
        );
        msg_void_id(window, selector("setTitle:"), nsstring("Unbound: Flux Server"));
        msg_void_id(window, selector("setBackgroundColor:"), color_rgb(0.93, 0.935, 0.945));
        msg_void_bool(window, selector("setReleasedWhenClosed:"), NO);
        let content = msg_id0(window, selector("contentView"));

        let title = label("UNBOUND: FLUX", rect(22.0, 655.0, 250.0, 26.0), 20.0, true, color_rgb(0.10, 0.11, 0.13));
        let version = label(&format!("v{}  •  {}", crate::version::VERSION, crate::version::SOURCE), rect(270.0, 657.0, 270.0, 20.0), 11.0, false, color_rgb(0.35, 0.37, 0.41));
        add_subview(content, title); add_subview(content, version);

        let universe_caption = label("Universe", rect(22.0, 615.0, 90.0, 18.0), 12.0, true, color_rgb(0.17, 0.18, 0.21));
        add_subview(content, universe_caption);
        let popup = msg_id_rect_bool(msg_id0(class("NSPopUpButton"), selector("alloc")), selector("initWithFrame:pullsDown:"), rect(22.0, 582.0, 178.0, 28.0), NO);
        add_subview(content, popup);
        let start = button("Start Server", rect(208.0, 582.0, 112.0, 28.0), delegate, "toggleServer:");
        add_subview(content, start);
        let new_name = text_field(rect(22.0, 543.0, 178.0, 26.0), "New universe name");
        add_subview(content, new_name);
        let create = button("Create", rect(208.0, 543.0, 74.0, 26.0), delegate, "createUniverse:");
        let delete = button("Delete", rect(288.0, 543.0, 74.0, 26.0), delegate, "deleteUniverse:");
        add_subview(content, create); add_subview(content, delete);

        let stats_title = label("SERVER STATS", rect(22.0, 500.0, 150.0, 20.0), 12.0, true, color_rgb(0.25, 0.27, 0.31));
        add_subview(content, stats_title);
        let players = stat_row(content, "Players", rect(22.0, 464.0, 280.0, 24.0), color_rgb(0.10, 0.45, 0.83));
        let worlds = stat_row(content, "Active Worlds", rect(22.0, 432.0, 280.0, 24.0), color_rgb(0.45, 0.25, 0.76));
        let memory = stat_row(content, "RAM", rect(22.0, 400.0, 280.0, 24.0), color_rgb(0.86, 0.43, 0.12));
        let cpu = stat_row(content, "CPU Load", rect(22.0, 368.0, 280.0, 24.0), color_rgb(0.12, 0.60, 0.34));
        let tick = stat_row(content, "Tick", rect(22.0, 336.0, 280.0, 24.0), color_rgb(0.04, 0.55, 0.65));
        let entities = stat_row(content, "Entities", rect(22.0, 304.0, 280.0, 24.0), color_rgb(0.73, 0.31, 0.56));
        let network = stat_row(content, "Network", rect(22.0, 272.0, 280.0, 24.0), color_rgb(0.19, 0.48, 0.71));
        let uptime = stat_row(content, "Uptime", rect(22.0, 240.0, 280.0, 24.0), color_rgb(0.48, 0.50, 0.54));

        let status = label("Select a universe and start the server.", rect(22.0, 196.0, 330.0, 34.0), 12.0, true, color_rgb(0.35, 0.37, 0.41));
        add_subview(content, status);
        let crash_title = label("SERVER CRASHED!", rect(22.0, 155.0, 300.0, 24.0), 17.0, true, color_rgb(0.79, 0.08, 0.10));
        let crash_reason = label("", rect(22.0, 128.0, 330.0, 22.0), 11.0, true, color_rgb(0.62, 0.09, 0.11));
        let crash_path = label("", rect(22.0, 88.0, 330.0, 38.0), 10.0, false, color_rgb(0.42, 0.12, 0.13));
        msg_void_bool(crash_title, selector("setHidden:"), YES);
        msg_void_bool(crash_reason, selector("setHidden:"), YES);
        msg_void_bool(crash_path, selector("setHidden:"), YES);
        add_subview(content, crash_title); add_subview(content, crash_reason); add_subview(content, crash_path);

        let log_title = label("LOG & COMMAND", rect(380.0, 615.0, 190.0, 20.0), 12.0, true, color_rgb(0.25, 0.27, 0.31));
        add_subview(content, log_title);
        let (scroll, log_view) = log_view(rect(380.0, 110.0, 638.0, 495.0));
        add_subview(content, scroll);
        let command = text_field(rect(380.0, 65.0, 535.0, 28.0), "Server command — e.g. status, list players, say hello");
        msg_void_id(command, selector("setTarget:"), delegate);
        msg_void_sel(command, selector("setAction:"), selector("sendCommand:"));
        add_subview(content, command);
        let send = button("Send", rect(925.0, 65.0, 93.0, 28.0), delegate, "sendCommand:");
        add_subview(content, send);
        let hint = label("Logs stay in memory only; crash reports are still written inside the selected universe.", rect(380.0, 34.0, 638.0, 18.0), 10.0, false, color_rgb(0.42, 0.44, 0.48));
        add_subview(content, hint);

        if let Some(ui) = UI.get() {
            let mut ui = ui.lock().unwrap();
            ui.window = window as usize;
            ui.universe_popup = popup as usize;
            ui.universe_name = new_name as usize;
            ui.start_button = start as usize;
            ui.delete_button = delete as usize;
            ui.status = status as usize;
            ui.log_view = log_view as usize;
            ui.command_field = command as usize;
            ui.players = players as usize;
            ui.worlds = worlds as usize;
            ui.memory = memory as usize;
            ui.cpu = cpu as usize;
            ui.tick = tick as usize;
            ui.network = network as usize;
            ui.uptime = uptime as usize;
            ui.entities = entities as usize;
            ui.crash_title = crash_title as usize;
            ui.crash_reason = crash_reason as usize;
            ui.crash_path = crash_path as usize;
        }

        refresh_universe_popup(None);
        refresh_ui();
        let timer = msg_id_f64_id_sel_id_bool(class("NSTimer"), selector("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"), 0.25, delegate, selector("timerFired:"), ptr::null_mut(), YES);
        let _ = timer;
        msg_void_id(window, selector("makeKeyAndOrderFront:"), ptr::null_mut());
        let app = msg_id0(class("NSApplication"), selector("sharedApplication"));
        msg_void_bool(app, selector("activateIgnoringOtherApps:"), YES);
        Ok(())
    }

    unsafe fn refresh_ui() {
        let Some(state_lock) = STATE.get() else { return; };
        let Some(ui_lock) = UI.get() else { return; };
        let state = state_lock.lock().unwrap();
        let mut ui = ui_lock.lock().unwrap();
        if ui.window == 0 { return; }
        set_string_value(ui.players as Id, &state.metrics.players.to_string());
        set_string_value(ui.worlds as Id, &state.metrics.active_worlds.to_string());
        set_string_value(ui.memory as Id, &format!("{:.1} MiB", state.metrics.rss_kib as f64 / 1024.0));
        set_string_value(ui.cpu as Id, &format!("{:.1}%", state.metrics.cpu_percent));
        set_string_value(ui.tick as Id, &format!("{:.3} ms  •  {:.1}%  p95 {:.3} ms", state.metrics.tick_ms, state.metrics.tick_utilisation_percent, state.metrics.p95_tick_ms));
        set_string_value(ui.entities as Id, &state.metrics.entities.to_string());
        set_string_value(ui.network as Id, &format!("↓ {}/s  ↑ {}/s", format_bytes(state.metrics.rx_per_sec), format_bytes(state.metrics.tx_per_sec)));
        set_string_value(ui.uptime as Id, &format_uptime(state.metrics.uptime_secs));
        set_string_value(ui.status as Id, &state.status_message);
        let status_color = match state.phase {
            ServerPhase::Running => color_rgb(0.08, 0.52, 0.24),
            ServerPhase::Loading | ServerPhase::Stopping => color_rgb(0.82, 0.42, 0.08),
            ServerPhase::Crashed => color_rgb(0.78, 0.08, 0.10),
            ServerPhase::Stopped => color_rgb(0.35, 0.37, 0.41),
        };
        msg_void_id(ui.status as Id, selector("setTextColor:"), status_color);
        set_button_title(ui.start_button as Id, match state.phase {
            ServerPhase::Running | ServerPhase::Loading => "Stop Server",
            ServerPhase::Stopping => "Stopping…",
            ServerPhase::Crashed => "Restart Server",
            ServerPhase::Stopped => "Start Server",
        });
        let crashed = state.phase == ServerPhase::Crashed;
        for handle in [ui.crash_title, ui.crash_reason, ui.crash_path] {
            msg_void_bool(handle as Id, selector("setHidden:"), if crashed { NO } else { YES });
        }
        if crashed {
            set_string_value(ui.crash_reason as Id, &format!("Reason: {}", state.crash_reason.as_deref().unwrap_or("unknown fatal exit")));
            set_string_value(ui.crash_path as Id, &format!("Stacktrace: {}", state.crash_report.as_ref().map(|path| path.display().to_string()).unwrap_or_else(|| "crash report path unavailable".into())));
        }
        if ui.last_log_revision != state.log_revision {
            let text = state.logs.iter().cloned().collect::<Vec<_>>().join("\n");
            msg_void_id(ui.log_view as Id, selector("setString:"), nsstring(&text));
            msg_void_id(ui.log_view as Id, selector("scrollToEndOfDocument:"), ptr::null_mut());
            ui.last_log_revision = state.log_revision;
        }
    }

    unsafe fn refresh_universe_popup(select_name: Option<&str>) {
        let Some(state_lock) = STATE.get() else { return; };
        let Some(ui_lock) = UI.get() else { return; };
        let state = state_lock.lock().unwrap();
        let ui = ui_lock.lock().unwrap();
        if ui.universe_popup == 0 { return; }
        let popup = ui.universe_popup as Id;
        msg_void0(popup, selector("removeAllItems"));
        for name in &state.universes { msg_void_id(popup, selector("addItemWithTitle:"), nsstring(name)); }
        if let Some(name) = select_name {
            msg_void_id(popup, selector("selectItemWithTitle:"), nsstring(name));
        }
    }

    unsafe fn selected_universe() -> String {
        UI.get().map(|ui| {
            let popup = ui.lock().unwrap().universe_popup as Id;
            if popup.is_null() { String::new() } else {
                let item = msg_id0(popup, selector("selectedItem"));
                if item.is_null() { String::new() } else { nsstring_to_string(msg_id0(item, selector("title"))) }
            }
        }).unwrap_or_default()
    }

    unsafe fn class(name: &str) -> Id {
        let value = CString::new(name).expect("Objective-C class name");
        objc_getClass(value.as_ptr())
    }

    unsafe fn selector(name: &str) -> Sel {
        let value = CString::new(name).expect("Objective-C selector");
        sel_registerName(value.as_ptr())
    }

    unsafe fn nsstring(value: &str) -> Id {
        let value = CString::new(value.replace('\0', " ")).expect("NSString value");
        msg_id_cstr(class("NSString"), selector("stringWithUTF8String:"), value.as_ptr())
    }

    unsafe fn nsstring_to_string(value: Id) -> String {
        if value.is_null() { return String::new(); }
        let pointer = msg_cstr0(value, selector("UTF8String"));
        if pointer.is_null() { String::new() } else { CStr::from_ptr(pointer).to_string_lossy().into_owned() }
    }

    unsafe fn nsstring_value(control: Id) -> String { nsstring_to_string(msg_id0(control, selector("stringValue"))) }

    unsafe fn color_rgb(r: f64, g: f64, b: f64) -> Id {
        msg_id_f64x4(class("NSColor"), selector("colorWithCalibratedRed:green:blue:alpha:"), r, g, b, 1.0)
    }

    unsafe fn font(size: f64, bold: bool) -> Id {
        if bold { msg_id_f64(class("NSFont"), selector("boldSystemFontOfSize:"), size) }
        else { msg_id_f64(class("NSFont"), selector("systemFontOfSize:"), size) }
    }

    unsafe fn mono_font(size: f64) -> Id {
        msg_id_f64_f64(class("NSFont"), selector("monospacedSystemFontOfSize:weight:"), size, 0.0)
    }

    unsafe fn label(text: &str, frame: NSRect, size: f64, bold: bool, color: Id) -> Id {
        let value = msg_id_id(class("NSTextField"), selector("labelWithString:"), nsstring(text));
        msg_void_rect(value, selector("setFrame:"), frame);
        msg_void_id(value, selector("setFont:"), font(size, bold));
        msg_void_id(value, selector("setTextColor:"), color);
        value
    }

    unsafe fn stat_row(parent: Id, name: &str, frame: NSRect, value_color: Id) -> Id {
        let caption = label(name, rect(frame.origin.x, frame.origin.y, 120.0, frame.size.height), 11.5, false, color_rgb(0.30, 0.32, 0.36));
        let value = label("0", rect(frame.origin.x + 120.0, frame.origin.y, frame.size.width - 120.0, frame.size.height), 12.0, true, value_color);
        add_subview(parent, caption); add_subview(parent, value);
        value
    }

    unsafe fn button(title: &str, frame: NSRect, target: Id, action: &str) -> Id {
        let value = msg_id0(class("NSButton"), selector("new"));
        msg_void_rect(value, selector("setFrame:"), frame);
        set_button_title(value, title);
        msg_void_id(value, selector("setTarget:"), target);
        msg_void_sel(value, selector("setAction:"), selector(action));
        msg_void_isize(value, selector("setBezelStyle:"), 1);
        value
    }

    unsafe fn set_button_title(button: Id, title: &str) { msg_void_id(button, selector("setTitle:"), nsstring(title)); }

    unsafe fn text_field(frame: NSRect, placeholder: &str) -> Id {
        let value = msg_id_rect(msg_id0(class("NSTextField"), selector("alloc")), selector("initWithFrame:"), frame);
        msg_void_id(value, selector("setPlaceholderString:"), nsstring(placeholder));
        msg_void_id(value, selector("setFont:"), font(11.5, false));
        value
    }

    unsafe fn log_view(frame: NSRect) -> (Id, Id) {
        let scroll = msg_id_rect(msg_id0(class("NSScrollView"), selector("alloc")), selector("initWithFrame:"), frame);
        msg_void_bool(scroll, selector("setHasVerticalScroller:"), YES);
        msg_void_bool(scroll, selector("setHasHorizontalScroller:"), NO);
        msg_void_isize(scroll, selector("setBorderType:"), 1);
        let text = msg_id_rect(msg_id0(class("NSTextView"), selector("alloc")), selector("initWithFrame:"), rect(0.0, 0.0, frame.size.width, frame.size.height));
        msg_void_bool(text, selector("setEditable:"), NO);
        msg_void_bool(text, selector("setSelectable:"), YES);
        msg_void_bool(text, selector("setRichText:"), NO);
        msg_void_bool(text, selector("setDrawsBackground:"), YES);
        msg_void_id(text, selector("setBackgroundColor:"), color_rgb(0.985, 0.985, 0.99));
        msg_void_id(text, selector("setTextColor:"), color_rgb(0.09, 0.10, 0.12));
        msg_void_id(text, selector("setFont:"), mono_font(10.5));
        msg_void_id(scroll, selector("setDocumentView:"), text);
        (scroll, text)
    }

    unsafe fn add_subview(parent: Id, child: Id) { msg_void_id(parent, selector("addSubview:"), child); }

    unsafe fn set_string_value(control: Id, value: &str) {
        if !control.is_null() { msg_void_id(control, selector("setStringValue:"), nsstring(value)); }
    }
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(error) = app::run() {
        eprintln!("Unbound Flux macOS host failed: {error:#}");
        std::process::exit(1);
    }
}
