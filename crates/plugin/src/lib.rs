//! MiniLoud plugin: VST3 and CLAP from one library, with our own thin wrappers over the format
//! bindings (`vst3`, `clap-sys`) and an egui editor.

mod clap;
mod vst3;

pub const NAME: &str = "MINILOUD";
pub const VENDOR: &str = "GVASTE";
pub const URL: &str = "";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// VST3 entry point.
#[no_mangle]
pub extern "system" fn GetPluginFactory() -> *mut std::ffi::c_void {
    vst3::factory()
}

/// VST3 module init/exit on Windows.
#[no_mangle]
pub extern "system" fn InitDll() -> bool {
    true
}

#[no_mangle]
pub extern "system" fn ExitDll() -> bool {
    true
}
