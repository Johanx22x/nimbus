// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A sync_file that stays pending until we say so, made with Vulkan on the
//! NVIDIA device. Taken from spike S5b's `hostile_fence.rs`.
//!
//! A queue submission waits on a timeline semaphore value that nothing has
//! signalled yet (wait-before-signal is allowed for timeline semaphores)
//! and signals a binary semaphore, which is exported as a sync_file.
//! `signal()` signals the timeline from the host and so lets the fence
//! complete. Only the queue of this device is stalled, and the driver
//! completes everything when the process dies.
//!
//! There is one device per process and the instance is never destroyed:
//! S5b ran out of devices when it made one per fence, and destroying the
//! instance broke other GPU users in the same process.
//!
//! The self-test can also export a dmabuf from this device, to check that
//! NVIDIA's own dmabufs take the imported fence.

use std::os::fd::{FromRawFd, OwnedFd};

use ash::vk;

pub struct Ctx {
    _entry: ash::Entry,
    instance: ash::Instance,
    pd: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    /// Whether the device can export dmabufs (only the self-test needs it).
    dmabuf_export: bool,
}

fn err(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |r: vk::Result| format!("{what}: {r}")
}

impl Ctx {
    /// Opens the NVIDIA device. The returned context lives for the rest of
    /// the process: it is leaked on purpose, never destroyed.
    pub fn open() -> Result<&'static Ctx, String> {
        // SAFETY: plain Vulkan calls in the documented order; the handles
        // live for the rest of the process.
        unsafe {
            let entry = ash::Entry::load().map_err(|x| format!("vulkan loader: {x}"))?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default().application_info(&app),
                    None,
                )
                .map_err(err("instance"))?;
            let pd = instance
                .enumerate_physical_devices()
                .map_err(err("devices"))?
                .into_iter()
                .find(|&pd| instance.get_physical_device_properties(pd).vendor_id == 0x10de)
                .ok_or("no NVIDIA Vulkan device")?;
            let qf = instance
                .get_physical_device_queue_family_properties(pd)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::TRANSFER))
                .ok_or("no queue")? as u32;
            let available: Vec<_> = instance
                .enumerate_device_extension_properties(pd)
                .map_err(err("extensions"))?
                .iter()
                .map(|e| e.extension_name_as_c_str().map(|c| c.to_owned()))
                .collect::<Result<_, _>>()
                .map_err(|_| "bad extension name")?;
            let has = |n: &std::ffi::CStr| available.iter().any(|a| a.as_c_str() == n);
            let mem_exts = [
                ash::khr::external_memory_fd::NAME,
                ash::ext::external_memory_dma_buf::NAME,
            ];
            let dmabuf_export = mem_exts.iter().all(|n| has(n));
            let mut exts = vec![ash::khr::external_semaphore_fd::NAME.as_ptr()];
            if dmabuf_export {
                exts.extend(mem_exts.iter().map(|n| n.as_ptr()));
            }
            let prio = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(qf)
                .queue_priorities(&prio)];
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
                .map_err(err("device"))?;
            let queue = device.get_device_queue(qf, 0);
            Ok(Box::leak(Box::new(Ctx {
                _entry: entry,
                instance,
                pd,
                device,
                queue,
                dmabuf_export,
            })))
        }
    }

    /// Exports `size` bytes of device memory as a dmabuf. The memory and
    /// its buffer are leaked: the self-test needs them until it exits.
    pub fn export_dmabuf(&self, size: u64) -> Result<OwnedFd, String> {
        if !self.dmabuf_export {
            return Err("the NVIDIA device cannot export dmabufs".into());
        }
        let dmabuf = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        // SAFETY: plain Vulkan calls on our device; the fd we get is ours.
        unsafe {
            let mut ext_buf = vk::ExternalMemoryBufferCreateInfo::default().handle_types(dmabuf);
            let buffer = self
                .device
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(size)
                        .usage(vk::BufferUsageFlags::TRANSFER_DST)
                        .push_next(&mut ext_buf),
                    None,
                )
                .map_err(err("buffer"))?;
            let req = self.device.get_buffer_memory_requirements(buffer);
            let props = self.instance.get_physical_device_memory_properties(self.pd);
            let type_index = (0..props.memory_type_count)
                .find(|&i| {
                    req.memory_type_bits & (1 << i) != 0
                        && props.memory_types[i as usize]
                            .property_flags
                            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .ok_or("no device-local memory type")?;
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(dmabuf);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let memory = self
                .device
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(type_index)
                        .push_next(&mut export)
                        .push_next(&mut dedicated),
                    None,
                )
                .map_err(err("allocate"))?;
            self.device
                .bind_buffer_memory(buffer, memory, 0)
                .map_err(err("bind"))?;
            let fd = ash::khr::external_memory_fd::Device::new(&self.instance, &self.device)
                .get_memory_fd(
                    &vk::MemoryGetFdInfoKHR::default()
                        .memory(memory)
                        .handle_type(dmabuf),
                )
                .map_err(err("export dmabuf"))?;
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }
}

pub struct HostileFence {
    ctx: &'static Ctx,
    timeline: vk::Semaphore,
    binary: vk::Semaphore,
    signalled: bool,
}

impl HostileFence {
    /// Returns the guard and a sync_file that is pending until `signal()`.
    pub fn new(ctx: &'static Ctx) -> Result<(Self, OwnedFd), String> {
        let (device, queue) = (&ctx.device, ctx.queue);
        // SAFETY: plain Vulkan calls on our device; the semaphores are
        // destroyed in Drop, after the queue is idle.
        unsafe {
            let mut tl = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let timeline = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut tl), None)
                .map_err(err("timeline"))?;
            let mut export = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let binary = device
                .create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                    None,
                )
                .map_err(err("binary"))?;
            let mut guard = Self {
                ctx,
                timeline,
                binary,
                signalled: false,
            };
            let waits = [timeline];
            let wait_values = [1u64];
            let signal_values = [0u64];
            let signals = [binary];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            let mut values = vk::TimelineSemaphoreSubmitInfo::default()
                .wait_semaphore_values(&wait_values)
                .signal_semaphore_values(&signal_values);
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages)
                .signal_semaphores(&signals)
                .push_next(&mut values);
            device
                .queue_submit(queue, &[submit], vk::Fence::null())
                .map_err(err("submit"))?;
            let fd = ash::khr::external_semaphore_fd::Device::new(&ctx.instance, device)
                .get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(binary)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
                )
                .map_err(err("export sync_file"))?;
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
