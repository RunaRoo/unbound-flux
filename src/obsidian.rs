use std::ffi::{c_char, c_void};

const LUNATIC_ABI_VERSION: u32 = 1;
const LUNATIC_ENGINE_KIND: &[u8] = b"unbound-flux-client-engine\0";

struct LunaticEngine {
    abi_version: u32,
}

#[unsafe(no_mangle)]
pub extern "C" fn lunatic_abi_version() -> u32 {
    LUNATIC_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn lunatic_engine_kind() -> *const c_char {
    LUNATIC_ENGINE_KIND.as_ptr().cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn lunatic_engine_create() -> *mut c_void {
    Box::into_raw(Box::new(LunaticEngine {
        abi_version: LUNATIC_ABI_VERSION,
    }))
    .cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunatic_engine_destroy(handle: *mut c_void) {
    if !handle.is_null() {
        let engine = unsafe { Box::from_raw(handle.cast::<LunaticEngine>()) };
        debug_assert_eq!(engine.abi_version, LUNATIC_ABI_VERSION);
        drop(engine);
    }
}
