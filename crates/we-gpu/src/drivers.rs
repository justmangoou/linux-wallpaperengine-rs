//! Keeps the Vulkan loader from loading drivers for GPUs that will not be used.
//!
//! `vkCreateInstance` loads every installed driver (ICD), and each one maps tens of megabytes of library code that stays
//! resident for the life of the process (on a machine with an NVIDIA card and an AMD iGPU, Mesa's RADV and LLVM cost 32 MB
//! of RSS). The first run enumerates everything as usual and remembers which GPU vendor won; later runs tell the loader
//! (`VK_LOADER_DRIVERS_SELECT`, loader 1.3.234+) to load only that vendor's driver. The remembered choice is tied to the
//! `--gpu`/`WE_GPU` hint and to the PCI devices present, so adding or removing a GPU starts over, and if the
//! restricted start-up fails the program forgets it and re-executes itself unrestricted.
//!
//! Off when `VK_LOADER_DRIVERS_SELECT`, `VK_DRIVER_FILES` or `VK_ICD_FILENAMES` is set, or `WE_NO_GPU_FILTER` is.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Loader file-name globs of the drivers of a PCI vendor.
fn globs(vendor: u32) -> Option<&'static str> {
    match vendor {
        0x10de => Some("nvidia*"),
        0x1002 => Some("radeon*,amd*"),
        0x8086 => Some("intel*"),
        _ => None,
    }
}

fn cache_file() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("linux-wallpaperengine-rs").join("gpu"))
}

/// The PCI display devices present (`vendor:device` of every DRM card), so a change of hardware is noticed.
fn signature() -> String {
    let mut ids: Vec<String> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("card") && n[4..].bytes().all(|b| b.is_ascii_digit())
        })
        .filter_map(|e| {
            let d = e.path().join("device");
            let read = |f: &str| std::fs::read_to_string(d.join(f)).ok().map(|s| s.trim().to_string());
            Some(format!("{}:{}", read("vendor")?, read("device")?))
        })
        .collect();
    ids.sort();
    ids.join(",")
}

/// Before the first Vulkan call: apply the remembered choice for this hint, if there is one.
pub(crate) fn restrict(hint: &str) {
    let user_set = ["VK_LOADER_DRIVERS_SELECT", "VK_DRIVER_FILES", "VK_ICD_FILENAMES", "WE_NO_GPU_FILTER"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    let sig = signature();
    if user_set || sig.is_empty() {
        return;
    }
    let Some(text) = cache_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return };
    let mut it = text.trim_end().splitn(3, '|');
    let (Some(s), Some(h), Some(vendor)) = (it.next(), it.next(), it.next()) else { return };
    if s != sig || h != hint {
        return;
    }
    if let Some(g) = vendor.parse().ok().and_then(globs) {
        // SAFETY: called at the start of `Context::new`, before any Vulkan loader thread exists; the program is
        // single-threaded at this point (audio and media threads start later).
        unsafe { std::env::set_var("VK_LOADER_DRIVERS_SELECT", g) };
        ACTIVE.store(true, Ordering::Relaxed);
    }
}

/// A device was chosen (by the full enumeration): remember its vendor for next time.
pub(crate) fn learn(hint: &str, vendor: u32) {
    if ACTIVE.load(Ordering::Relaxed) || globs(vendor).is_none() {
        return;
    }
    let sig = signature();
    if let (Some(f), false) = (cache_file(), sig.is_empty()) {
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(f, format!("{sig}|{hint}|{vendor}\n"));
    }
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// The restricted start-up failed: forget the choice and run the same command again without it. Only returns when
/// the program could not be restarted.
pub(crate) fn restart_unrestricted() {
    if let Some(f) = cache_file() {
        let _ = std::fs::remove_file(f);
    }
    std::env::set_var("WE_NO_GPU_FILTER", "1");
    std::env::remove_var("VK_LOADER_DRIVERS_SELECT");
    ACTIVE.store(false, Ordering::Relaxed);
    if let Ok(exe) = std::env::current_exe() {
        use std::os::unix::process::CommandExt;
        let _ = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendors_map_to_driver_file_globs() {
        assert_eq!(globs(0x10de), Some("nvidia*"));
        assert_eq!(globs(0x1002), Some("radeon*,amd*"));
        // software and unknown drivers are never singled out
        assert_eq!(globs(0x10005), None);
    }

    #[test]
    fn the_signature_is_stable_and_sorted() {
        let a = signature();
        assert_eq!(a, signature());
        let ids: Vec<&str> = a.split(',').collect();
        assert!(ids.windows(2).all(|w| w[0] <= w[1]));
    }
}
