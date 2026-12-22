use crate::{Error, Result};
use ash::{ext, vk, Entry};
use gpu_allocator::vulkan::{Allocator, AllocatorCreateDesc};
use gpu_allocator::AllocationSizes;
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Settings for [`Context::new`].
#[derive(Default, Clone)]
pub struct ContextOptions {
    /// Enable VK_LAYER_KHRONOS_validation when installed.
    pub validation: bool,
    /// Case-insensitive substring of the device name to pick (e.g. "nvidia", "radv", "llvmpipe").
    /// Falls back to the `WE_GPU` env var, then to the best discrete GPU.
    pub device_hint: Option<String>,
    /// Enable the window-system extensions (VK_KHR_surface + wayland_surface, VK_KHR_swapchain).
    pub present: bool,
    /// Load only the driver of the GPU used on earlier runs (see `drivers.rs`); for the command line program, whose
    /// start-up memory matters.
    pub restrict_drivers: bool,
}

#[derive(Default)]
struct ValidationCounters {
    errors: AtomicU32,
    log: Mutex<Vec<String>>,
}

/// A Vulkan instance, device and graphics queue, with optional validation-layer counting.
pub struct Context {
    pub entry: Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub device_name: String,
    /// Device features that were enabled (they depend on the GPU).
    pub anisotropy: bool,
    pub depth_clamp: bool,
    pub allocator: Mutex<Option<Allocator>>,
    debug: Option<(ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    counters: Arc<ValidationCounters>,
}

static LABEL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Tag following validation messages with `label` (e.g. the shader being compiled into a pipeline).
pub fn set_debug_label(label: &str) {
    if let Ok(mut l) = LABEL.lock() {
        l.clear();
        l.push_str(label);
    }
}

unsafe extern "system" fn debug_cb(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _ty: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    let c = &*(user as *const ValidationCounters);
    let msg = if (*data).p_message.is_null() { String::new() } else { CStr::from_ptr((*data).p_message).to_string_lossy().into_owned() };
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) {
        c.errors.fetch_add(1, Ordering::Relaxed);
    } else if !severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING) {
        return vk::FALSE;
    }
    let msg = match LABEL.lock() {
        Ok(l) if !l.is_empty() => format!("{msg}\n  [while: {}]", *l),
        _ => msg,
    };
    if let Ok(mut l) = c.log.lock() {
        l.push(msg);
    }
    vk::FALSE
}

impl Context {
    /// Create the instance and pick a device: the one matching `device_hint` if given, otherwise the best discrete GPU.
    pub fn new(opts: &ContextOptions) -> Result<Self> {
        if !opts.restrict_drivers {
            return Self::bring_up(opts);
        }
        super::drivers::restrict(&Self::hint(opts));
        match Self::bring_up(opts) {
            Err(e) if super::drivers::active() => {
                eprintln!("starting with the remembered GPU driver failed ({e}); retrying with all drivers");
                super::drivers::restart_unrestricted();
                Err(e)
            }
            r => r,
        }
    }

    fn hint(opts: &ContextOptions) -> String {
        opts.device_hint.clone().or_else(|| std::env::var("WE_GPU").ok()).map(|s| s.to_lowercase()).unwrap_or_default()
    }

    fn bring_up(opts: &ContextOptions) -> Result<Self> {
        let entry = unsafe { Entry::load()? };
        let layer = c"VK_LAYER_KHRONOS_validation";

        let have_layer = opts.validation
            && unsafe { entry.enumerate_instance_layer_properties()? }.iter().any(|l| l.layer_name_as_c_str().is_ok_and(|n| n == layer));
        let have_utils = unsafe { entry.enumerate_instance_extension_properties(None)? }
            .iter()
            .any(|e| e.extension_name_as_c_str().is_ok_and(|n| n == ext::debug_utils::NAME));
        let validate = have_layer && have_utils;

        let app =
            vk::ApplicationInfo::default().application_name(c"linux-wallpaperengine-rs").api_version(vk::make_api_version(0, 1, 3, 0));
        let layers: Vec<*const i8> = if validate { vec![layer.as_ptr()] } else { vec![] };
        let mut exts: Vec<*const i8> = if validate { vec![ext::debug_utils::NAME.as_ptr()] } else { vec![] };
        if opts.present {
            exts.push(ash::khr::surface::NAME.as_ptr());
            exts.push(ash::khr::wayland_surface::NAME.as_ptr());
        }
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&exts),
                None,
            )?
        };

        let counters = Arc::new(ValidationCounters::default());
        let debug = if validate {
            let u = ext::debug_utils::Instance::new(&entry, &instance);
            let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING)
                .message_type(
                    vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                        | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                        | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                )
                .pfn_user_callback(Some(debug_cb))
                .user_data(Arc::as_ptr(&counters) as *mut c_void);
            let m = unsafe { u.create_debug_utils_messenger(&info, None)? };
            Some((u, m))
        } else {
            None
        };

        // ---- physical device ----
        let hint = opts.device_hint.clone().or_else(|| std::env::var("WE_GPU").ok()).map(|s| s.to_lowercase());
        let mut best: Option<(i32, vk::PhysicalDevice, String, u32)> = None;
        for pd in unsafe { instance.enumerate_physical_devices()? } {
            let props = unsafe { instance.get_physical_device_properties(pd) };
            let name = props.device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
            let Some(qf) = unsafe { instance.get_physical_device_queue_family_properties(pd) }
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            else {
                continue;
            };
            let mut score = match props.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 100,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 50,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 20,
                _ => 0,
            };
            if hint.as_ref().is_some_and(|h| name.to_lowercase().contains(h)) {
                score += 1000;
            }
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, pd, name, qf as u32));
            }
        }
        let (_, physical, device_name, queue_family) = best.ok_or_else(|| Error::Other("no Vulkan device with a graphics queue".into()))?;
        if opts.restrict_drivers {
            super::drivers::learn(&Self::hint(opts), unsafe { instance.get_physical_device_properties(physical) }.vendor_id);
        }

        let prio = [1.0f32];
        let qinfo = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
        // maintenance4 (core in 1.3) lets a fragment shader read fewer components of a varying than the vertex shader writes,
        // which some workshop shaders do (`vec4` out, `vec2` in).
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true).maintenance4(true);
        let supported = unsafe { instance.get_physical_device_features(physical) };
        let features = vk::PhysicalDeviceFeatures::default()
            .texture_compression_bc(supported.texture_compression_bc == vk::TRUE)
            .sampler_anisotropy(supported.sampler_anisotropy == vk::TRUE)
            .depth_clamp(supported.depth_clamp == vk::TRUE);
        let dev_exts: Vec<*const i8> = if opts.present { vec![ash::khr::swapchain::NAME.as_ptr()] } else { vec![] };
        let device = unsafe {
            instance.create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&qinfo)
                    .enabled_extension_names(&dev_exts)
                    .enabled_features(&features)
                    .push_next(&mut f13),
                None,
            )?
        };
        let queue = unsafe { device.get_device_queue(queue_family, 0) };

        let allocator = new_allocator(&instance, &device, physical)?;

        Ok(Self {
            entry,
            instance,
            physical,
            device,
            queue,
            queue_family,
            device_name,
            anisotropy: features.sampler_anisotropy == vk::TRUE,
            depth_clamp: features.depth_clamp == vk::TRUE,
            allocator: Mutex::new(Some(allocator)),
            debug,
            counters,
        })
    }

    /// Give the allocator's memory blocks back to the driver, if nothing is allocated from them. The allocator keeps one
    /// empty block of each memory type for reuse (hundreds of MiB), which would otherwise stay taken while every output
    /// is paused.
    pub fn release_unused_memory(&self) -> Result<()> {
        let mut allocator = self.allocator.lock().unwrap();
        let unused = allocator.as_ref().is_some_and(|a| {
            let report = a.generate_report();
            report.total_allocated_bytes == 0 && report.total_capacity_bytes > 0
        });
        if unused {
            // replacing the allocator drops the old one, which frees its blocks
            *allocator = Some(new_allocator(&self.instance, &self.device, self.physical)?);
        }
        Ok(())
    }

    /// Validation errors reported so far (always 0 when the layer is off).
    pub fn validation_errors(&self) -> u32 {
        self.counters.errors.load(Ordering::Relaxed)
    }

    /// The validation messages reported so far.
    pub fn validation_log(&self) -> Vec<String> {
        self.counters.log.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// Whether the validation layer is active.
    pub fn validation_enabled(&self) -> bool {
        self.debug.is_some()
    }
}

fn new_allocator(instance: &ash::Instance, device: &ash::Device, physical: vk::PhysicalDevice) -> Result<Allocator> {
    Ok(Allocator::new(&AllocatorCreateDesc {
        instance: instance.clone(),
        device: device.clone(),
        physical_device: physical,
        debug_settings: Default::default(),
        buffer_device_address: false,
        allocation_sizes: AllocationSizes::default(),
    })?)
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            // allocator must go before the device
            drop(self.allocator.lock().unwrap().take());
            self.device.destroy_device(None);
            if let Some((u, m)) = self.debug.take() {
                u.destroy_debug_utils_messenger(m, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}
