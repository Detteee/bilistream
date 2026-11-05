// Hide console window on Windows in release mode
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tune_allocator();
    if let Some(code) = bilistream::runtime::restart::early_entry()? {
        std::process::exit(code);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(bilistream::runtime::cli_main())
}

/// Keep big buffers (a font face, a decoded cover, a parsed JSON) on `mmap`, so
/// freeing one gives the pages back to the OS. glibc raises its mmap threshold
/// after every free by default, which is how a 26 MB font face used once stays
/// resident for the rest of the process.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn tune_allocator() {
    // SAFETY: `mallopt` only adjusts allocator tunables. The commands are the
    // glibc defaults' names (`M_MMAP_THRESHOLD` = -3, `M_TRIM_THRESHOLD` = -1)
    // with byte values; failure just leaves the default in place.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 512 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 256 * 1024);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn tune_allocator() {}
