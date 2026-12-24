// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A sync_file that stays pending until we say so: what a hostile helper
//! would put on a dmabuf it shares, to keep the compositor from ever
//! reading it.
//!
//! Vulkan, because it is the one API here with a well-defined way to get
//! one: a queue submission waits on a timeline semaphore value that
//! nothing has signalled yet (wait-before-signal is allowed for timeline
//! semaphores) and signals a binary semaphore, which is exported as a
//! sync_file. `signal()` signals the timeline from the host and so lets
//! the fence complete. Only the queue of this device is stalled, and the
//! driver completes everything when the process dies. Fences are meant to
//! be used one after another: the queue runs submissions in order.
//!
//! Test hook only, never used on the normal path.

use std::os::fd::{FromRawFd, OwnedFd};

use ash::vk;

/// One Vulkan device for every fence of this thread. Creating one per
/// fence ran out after about 60 devices (VK_ERROR_INITIALIZATION_FAILED),
/// and destroying the instance broke the helper's EGL display, so it is
/// made once and never destroyed.
struct Ctx {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
}

thread_local! {
    static CTX: std::cell::OnceCell<Result<std::rc::Rc<Ctx>, String>> =
        const { std::cell::OnceCell::new() };
}

fn err(what: &str) -> impl Fn(vk::Result) -> String {
    let what = what.to_string();
    move |r: vk::Result| format!("{what}: {r}")
}

fn make_ctx() -> Result<std::rc::Rc<Ctx>, String> {
    let e = err;
    // SAFETY: plain Vulkan calls in the documented order; the handles live
    // for the rest of the process.
    unsafe {
        let entry = ash::Entry::load().map_err(|x| format!("vulkan loader: {x}"))?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
        let instance = entry
            .create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )
            .map_err(e("instance"))?;
        let pd = instance
            .enumerate_physical_devices()
            .map_err(e("devices"))?
            .into_iter()
            .find(|&pd| instance.get_physical_device_properties(pd).vendor_id == 0x10de)
            .ok_or("no NVIDIA Vulkan device")?;
        let qf = instance
            .get_physical_device_queue_family_properties(pd)
            .iter()
            .position(|q| q.queue_flags.contains(vk::QueueFlags::TRANSFER))
            .ok_or("no queue")? as u32;
        let prio = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(qf)
            .queue_priorities(&prio)];
        let exts = [ash::khr::external_semaphore_fd::NAME.as_ptr()];
        let mut f12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
        let device = instance
            .create_device(
                pd,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&exts)
                    .push_next(&mut f12),
                None,
            )
            .map_err(e("device"))?;
        let queue = device.get_device_queue(qf, 0);
        Ok(std::rc::Rc::new(Ctx {
            _entry: entry,
            instance,
            device,
            queue,
        }))
    }
}

pub struct HostileFence {
    ctx: std::rc::Rc<Ctx>,
    timeline: vk::Semaphore,
    binary: vk::Semaphore,
    signalled: bool,
}

impl HostileFence {
    /// Returns the guard and a sync_file that is pending until `signal()`.
    pub fn new() -> Result<(Self, OwnedFd), String> {
        let e = err;
        let ctx = CTX.with(|c| c.get_or_init(make_ctx).clone())?;
        let (device, queue) = (&ctx.device, ctx.queue);
        // SAFETY: plain Vulkan calls on the shared device; the semaphores
        // are destroyed in Drop, after the queue is idle.
        unsafe {
            let mut tl = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let timeline = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut tl), None)
                .map_err(e("timeline"))?;
            let mut export = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let binary = device
                .create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                    None,
                )
                .map_err(e("binary"))?;
            let mut guard = Self {
                ctx: ctx.clone(),
                timeline,
                binary,
                signalled: false,
            };
            let waits = [timeline];
            let wait_values = [1u64, 0];
            let signals = [binary];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            let mut values = vk::TimelineSemaphoreSubmitInfo::default()
                .wait_semaphore_values(&wait_values[..1])
                .signal_semaphore_values(&wait_values[1..]);
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages)
                .signal_semaphores(&signals)
                .push_next(&mut values);
            device
                .queue_submit(queue, &[submit], vk::Fence::null())
                .map_err(e("submit"))?;
            let fd_api = ash::khr::external_semaphore_fd::Device::new(&ctx.instance, device);
            let fd = fd_api
                .get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(binary)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
                )
                .map_err(e("export sync_file"))?;
            if fd < 0 {
                guard.signal();
                return Err("export gave no sync_file (already signalled)".into());
            }
            Ok((guard, OwnedFd::from_raw_fd(fd)))
        }
    }

    /// Lets the fence complete.
    pub fn signal(&mut self) {
        if self.signalled {
            return;
        }
        self.signalled = true;
        // SAFETY: the timeline semaphore created in new().
        unsafe {
            let _ = self.ctx.device.signal_semaphore(
                &vk::SemaphoreSignalInfo::default()
                    .semaphore(self.timeline)
                    .value(1),
            );
        }
    }
}

impl Drop for HostileFence {
    fn drop(&mut self) {
        self.signal();
        // SAFETY: the queue is drained before anything is destroyed.
        unsafe {
            let _ = self.ctx.device.queue_wait_idle(self.ctx.queue);
            self.ctx.device.destroy_semaphore(self.binary, None);
            self.ctx.device.destroy_semaphore(self.timeline, None);
        }
    }
}
