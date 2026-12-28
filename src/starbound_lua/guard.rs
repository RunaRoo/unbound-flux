//! One guard for every script callback. A Rust panic while a script calls the
//! host becomes an ordinary Lua error of that script, as an exception inside a
//! Vanilla callback does; it must not end the World the script runs in.

use anyhow::{anyhow, Result};
use std::{
    cell::Cell,
    collections::BTreeSet,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Mutex, OnceLock},
};

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Run one host callback.
pub fn callback<T>(name: &str, call: impl FnOnce() -> Result<T>) -> Result<T> {
    DEPTH.with(|depth| depth.set(depth.get() + 1));
    let outcome = catch_unwind(AssertUnwindSafe(call));
    DEPTH.with(|depth| depth.set(depth.get() - 1));
    outcome.unwrap_or_else(|payload| {
        let message = payload.downcast_ref::<String>().cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_else(|| "unknown failure".to_owned());
        tracing::error!(callback = name, %message, "Flux bug: a script callback panicked; reported to the script as an error");
        Err(anyhow!("internal error in {name}: {message}"))
    })
}

/// For the panic hook: whether this panic deserves a crash report. Inside a
/// callback only the first one per place does; a script may repeat it forever.
pub fn wants_crash_report(location: &str) -> bool {
    static SEEN: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    if DEPTH.with(Cell::get) == 0 { return true; }
    SEEN.get_or_init(Default::default).lock()
        .map(|mut seen| seen.insert(location.to_owned()))
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_an_error_of_the_script() {
        let error = callback("root.test", || -> Result<()> { panic!("broken") }).unwrap_err();
        assert_eq!(error.to_string(), "internal error in root.test: broken");
        assert_eq!(callback("root.test", || Ok(3)).unwrap(), 3);
        // Outside a callback every panic is reported.
        assert!(wants_crash_report("a") && wants_crash_report("a"));
        callback("root.test", || {
            assert!(wants_crash_report("guard-test"));
            assert!(!wants_crash_report("guard-test"));
            Ok(())
        }).unwrap();
    }
}
