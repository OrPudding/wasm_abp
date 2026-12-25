use crate::ffi_support::{clear_last_error, guarded, set_last_error};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
fn text(ptr: *const c_char) -> Result<String, String> {
    if ptr.is_null() {
        return Err("Null command argument".into());
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(str::to_owned)
        .map_err(|e| e.to_string())
}
#[no_mangle]
pub extern "C" fn wasm_command_start(config: *const c_char) -> i64 {
    clear_last_error();
    match guarded(|| {
        let launch = serde_json::from_str(&text(config)?).map_err(|e| e.to_string())?;
        crate::command::start(launch)
    }) {
        Ok(handle) => handle,
        Err(error) => {
            set_last_error(error);
            -1
        }
    }
}
#[no_mangle]
pub extern "C" fn wasm_command_send(handle: i64, message: *const c_char) -> i32 {
    clear_last_error();
    match guarded(|| crate::command::send(handle, text(message)?)) {
        Ok(()) => 0,
        Err(error) => {
            set_last_error(error);
            -1
        }
    }
}
#[no_mangle]
pub extern "C" fn wasm_command_poll(handle: i64) -> *mut c_char {
    clear_last_error();
    match guarded(|| crate::command::poll(handle)) {
        Ok(events) => CString::new(events.to_string()).unwrap().into_raw(),
        Err(error) => {
            set_last_error(error);
            std::ptr::null_mut()
        }
    }
}
#[no_mangle]
pub extern "C" fn wasm_command_stop(handle: i64) -> i32 {
    clear_last_error();
    match guarded(|| crate::command::stop(handle)) {
        Ok(()) => 0,
        Err(error) => {
            set_last_error(error);
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn wasm_cache_prune(retained: *const c_char) -> i64 {
    clear_last_error();
    match guarded(|| {
        let sources: Option<std::collections::HashSet<String>> =
            serde_json::from_str(&text(retained)?).map_err(|e| e.to_string())?;
        crate::compiled_cache::prune(sources.as_ref())
    }) {
        Ok(bytes) => bytes as i64,
        Err(error) => {
            set_last_error(error);
            -1
        }
    }
}
