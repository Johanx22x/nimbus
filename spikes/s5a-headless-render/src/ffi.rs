// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The EGL, GL, GBM and libmpv entry points the spikes need, declared by
//! hand from the system headers (`EGL/egl*.h`, `GL/glcorearb.h`, `gbm.h`,
//! `mpv/client.h`, `mpv/render*.h`). Hand-written to keep the spike free
//! of binding crates. Everything here is `unsafe` FFI; the real helper
//! would wrap each group in one small module with safe types.

#![allow(non_camel_case_types, dead_code, clippy::missing_safety_doc)]

use std::ffi::{CString, c_char, c_int, c_void};

pub type EGLint = i32;
pub type EGLenum = u32;
pub type EGLBoolean = u32;
pub type Ptr = *mut c_void;

pub const EGL_NONE: EGLint = 0x3038;
pub const EGL_EXTENSIONS: EGLint = 0x3055;
pub const EGL_VENDOR: EGLint = 0x3053;
pub const EGL_VERSION: EGLint = 0x3054;
pub const EGL_WIDTH: EGLint = 0x3057;
pub const EGL_HEIGHT: EGLint = 0x3056;
pub const EGL_OPENGL_API: EGLenum = 0x30A2;
pub const EGL_CONTEXT_MAJOR_VERSION: EGLint = 0x3098;
pub const EGL_CONTEXT_MINOR_VERSION: EGLint = 0x30FB;
pub const EGL_CONTEXT_OPENGL_PROFILE_MASK: EGLint = 0x30FD;
pub const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: EGLint = 1;
pub const EGL_PLATFORM_DEVICE_EXT: EGLenum = 0x313F;
pub const EGL_DRM_DEVICE_FILE_EXT: EGLint = 0x3233;
pub const EGL_DRM_RENDER_NODE_FILE_EXT: EGLint = 0x3377;
pub const EGL_GL_TEXTURE_2D_KHR: EGLenum = 0x30B1;
pub const EGL_LINUX_DMA_BUF_EXT: EGLenum = 0x3270;
pub const EGL_LINUX_DRM_FOURCC_EXT: EGLint = 0x3271;
pub const EGL_IMAGE_PRESERVED_KHR: EGLint = 0x30D2;
/// FD, OFFSET, PITCH for planes 0..=2 (plane 3 is elsewhere; unused here).
pub const EGL_DMA_BUF_PLANE_FD_OFFSET_PITCH: [[EGLint; 3]; 3] = [
    [0x3272, 0x3273, 0x3274],
    [0x3275, 0x3276, 0x3277],
    [0x3278, 0x3279, 0x327A],
];
/// MODIFIER_LO, MODIFIER_HI for planes 0..=2.
pub const EGL_DMA_BUF_PLANE_MODIFIER: [[EGLint; 2]; 3] =
    [[0x3443, 0x3444], [0x3445, 0x3446], [0x3447, 0x3448]];
pub const EGL_SYNC_NATIVE_FENCE_ANDROID: EGLenum = 0x3144;
pub const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EGLint = 0x3145;
pub const EGL_NO_NATIVE_FENCE_FD_ANDROID: EGLint = -1;

#[link(name = "EGL")]
unsafe extern "C" {
    pub fn eglGetProcAddress(name: *const c_char) -> Ptr;
    pub fn eglInitialize(d: Ptr, major: *mut EGLint, minor: *mut EGLint) -> EGLBoolean;
    pub fn eglTerminate(d: Ptr) -> EGLBoolean;
    pub fn eglBindAPI(api: EGLenum) -> EGLBoolean;
    pub fn eglCreateContext(d: Ptr, cfg: Ptr, share: Ptr, attribs: *const EGLint) -> Ptr;
    pub fn eglDestroyContext(d: Ptr, c: Ptr) -> EGLBoolean;
    pub fn eglMakeCurrent(d: Ptr, draw: Ptr, read: Ptr, ctx: Ptr) -> EGLBoolean;
    pub fn eglQueryString(d: Ptr, name: EGLint) -> *const c_char;
    pub fn eglGetError() -> EGLint;
}

/// Looks up an EGL or GL entry point; panics if it is missing.
pub unsafe fn proc<T: Copy>(name: &str) -> T {
    let c = CString::new(name).unwrap();
    let p = unsafe { eglGetProcAddress(c.as_ptr()) };
    assert!(!p.is_null(), "missing entry point {name}");
    assert_eq!(size_of::<T>(), size_of::<Ptr>());
    unsafe { std::mem::transmute_copy(&p) }
}

/// EGL extension entry points.
pub struct Egl {
    pub query_devices: unsafe extern "C" fn(EGLint, *mut Ptr, *mut EGLint) -> EGLBoolean,
    pub query_device_string: unsafe extern "C" fn(Ptr, EGLint) -> *const c_char,
    pub get_platform_display: unsafe extern "C" fn(EGLenum, Ptr, *const EGLint) -> Ptr,
    pub create_image: unsafe extern "C" fn(Ptr, Ptr, EGLenum, Ptr, *const EGLint) -> Ptr,
    pub destroy_image: unsafe extern "C" fn(Ptr, Ptr) -> EGLBoolean,
    pub export_query:
        unsafe extern "C" fn(Ptr, Ptr, *mut c_int, *mut c_int, *mut u64) -> EGLBoolean,
    pub export: unsafe extern "C" fn(Ptr, Ptr, *mut c_int, *mut EGLint, *mut EGLint) -> EGLBoolean,
    pub create_sync: unsafe extern "C" fn(Ptr, EGLenum, *const EGLint) -> Ptr,
    pub destroy_sync: unsafe extern "C" fn(Ptr, Ptr) -> EGLBoolean,
    pub dup_native_fence: unsafe extern "C" fn(Ptr, Ptr) -> EGLint,
    pub query_modifiers: unsafe extern "C" fn(
        Ptr,
        EGLint,
        EGLint,
        *mut u64,
        *mut EGLBoolean,
        *mut EGLint,
    ) -> EGLBoolean,
    pub image_target_texture: unsafe extern "C" fn(u32, Ptr),
}

impl Egl {
    pub unsafe fn load() -> Self {
        unsafe {
            Self {
                query_devices: proc("eglQueryDevicesEXT"),
                query_device_string: proc("eglQueryDeviceStringEXT"),
                get_platform_display: proc("eglGetPlatformDisplayEXT"),
                create_image: proc("eglCreateImageKHR"),
                destroy_image: proc("eglDestroyImageKHR"),
                export_query: proc("eglExportDMABUFImageQueryMESA"),
                export: proc("eglExportDMABUFImageMESA"),
                create_sync: proc("eglCreateSyncKHR"),
                destroy_sync: proc("eglDestroySyncKHR"),
                dup_native_fence: proc("eglDupNativeFenceFDANDROID"),
                query_modifiers: proc("eglQueryDmaBufModifiersEXT"),
                image_target_texture: proc("glEGLImageTargetTexture2DOES"),
            }
        }
    }
}

pub const GL_TEXTURE_2D: u32 = 0x0DE1;
pub const GL_RGBA8: u32 = 0x8058;
pub const GL_RGB10_A2: u32 = 0x8059;
pub const GL_RGBA: u32 = 0x1908;
pub const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
pub const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
pub const GL_NEAREST: i32 = 0x2600;
pub const GL_FRAMEBUFFER: u32 = 0x8D40;
pub const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
pub const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
pub const GL_VENDOR: u32 = 0x1F00;
pub const GL_RENDERER: u32 = 0x1F01;
pub const GL_VERSION: u32 = 0x1F02;
pub const GL_PACK_ALIGNMENT: u32 = 0x0D05;
pub const GL_TIME_ELAPSED: u32 = 0x88BF;
pub const GL_QUERY_RESULT: u32 = 0x8866;
pub const GL_COLOR_BUFFER_BIT: u32 = 0x4000;

/// The core GL entry points used, loaded through `eglGetProcAddress`.
pub struct Gl {
    pub gen_textures: unsafe extern "C" fn(i32, *mut u32),
    pub delete_textures: unsafe extern "C" fn(i32, *const u32),
    pub bind_texture: unsafe extern "C" fn(u32, u32),
    pub tex_storage_2d: unsafe extern "C" fn(u32, i32, u32, i32, i32),
    pub tex_parameteri: unsafe extern "C" fn(u32, u32, i32),
    pub gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    pub delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    pub bind_framebuffer: unsafe extern "C" fn(u32, u32),
    pub framebuffer_texture_2d: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    pub check_framebuffer_status: unsafe extern "C" fn(u32) -> u32,
    pub read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, Ptr),
    pub pixel_storei: unsafe extern "C" fn(u32, i32),
    pub finish: unsafe extern "C" fn(),
    pub flush: unsafe extern "C" fn(),
    pub get_error: unsafe extern "C" fn() -> u32,
    pub get_string: unsafe extern "C" fn(u32) -> *const c_char,
    pub gen_queries: unsafe extern "C" fn(i32, *mut u32),
    pub begin_query: unsafe extern "C" fn(u32, u32),
    pub end_query: unsafe extern "C" fn(u32),
    pub get_query_object_ui64v: unsafe extern "C" fn(u32, u32, *mut u64),
    pub viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    pub clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
    pub clear: unsafe extern "C" fn(u32),
}

impl Gl {
    pub unsafe fn load() -> Self {
        unsafe {
            Self {
                gen_textures: proc("glGenTextures"),
                delete_textures: proc("glDeleteTextures"),
                bind_texture: proc("glBindTexture"),
                tex_storage_2d: proc("glTexStorage2D"),
                tex_parameteri: proc("glTexParameteri"),
                gen_framebuffers: proc("glGenFramebuffers"),
                delete_framebuffers: proc("glDeleteFramebuffers"),
                bind_framebuffer: proc("glBindFramebuffer"),
                framebuffer_texture_2d: proc("glFramebufferTexture2D"),
                check_framebuffer_status: proc("glCheckFramebufferStatus"),
                read_pixels: proc("glReadPixels"),
                pixel_storei: proc("glPixelStorei"),
                finish: proc("glFinish"),
                flush: proc("glFlush"),
                get_error: proc("glGetError"),
                get_string: proc("glGetString"),
                gen_queries: proc("glGenQueries"),
                begin_query: proc("glBeginQuery"),
                end_query: proc("glEndQuery"),
                get_query_object_ui64v: proc("glGetQueryObjectui64v"),
                viewport: proc("glViewport"),
                clear_color: proc("glClearColor"),
                clear: proc("glClear"),
            }
        }
    }
}

pub const GBM_BO_USE_RENDERING: u32 = 1 << 2;
pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;

#[link(name = "gbm")]
unsafe extern "C" {
    pub fn gbm_create_device(fd: c_int) -> Ptr;
    pub fn gbm_device_destroy(dev: Ptr);
    pub fn gbm_device_get_backend_name(dev: Ptr) -> *const c_char;
    pub fn gbm_bo_create(dev: Ptr, w: u32, h: u32, format: u32, flags: u32) -> Ptr;
    pub fn gbm_bo_destroy(bo: Ptr);
    pub fn gbm_bo_get_fd_for_plane(bo: Ptr, plane: c_int) -> c_int;
    pub fn gbm_bo_get_stride_for_plane(bo: Ptr, plane: c_int) -> u32;
    pub fn gbm_bo_get_offset(bo: Ptr, plane: c_int) -> u32;
    pub fn gbm_bo_get_modifier(bo: Ptr) -> u64;
    pub fn gbm_bo_get_plane_count(bo: Ptr) -> c_int;
    pub fn gbm_bo_get_format(bo: Ptr) -> u32;
}

#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: Ptr,
}

#[repr(C)]
pub struct MpvEventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
pub struct MpvRenderParam {
    pub kind: c_int,
    pub data: Ptr,
}

#[repr(C)]
pub struct MpvOpenglInitParams {
    pub get_proc_address: unsafe extern "C" fn(Ptr, *const c_char) -> Ptr,
    pub get_proc_address_ctx: Ptr,
}

#[repr(C)]
pub struct MpvOpenglFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct MpvOpenglDrmParamsV2 {
    pub fd: c_int,
    pub crtc_id: c_int,
    pub connector_id: c_int,
    pub atomic_request_ptr: Ptr,
    pub render_fd: c_int,
}

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;

pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const MPV_RENDER_PARAM_DRM_DISPLAY_V2: c_int = 16;
pub const MPV_RENDER_UPDATE_FRAME: u64 = 1;

#[link(name = "mpv")]
unsafe extern "C" {
    pub fn mpv_create() -> Ptr;
    pub fn mpv_initialize(h: Ptr) -> c_int;
    pub fn mpv_terminate_destroy(h: Ptr);
    pub fn mpv_set_option_string(h: Ptr, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_get_property_string(h: Ptr, name: *const c_char) -> *mut c_char;
    pub fn mpv_command(h: Ptr, args: *const *const c_char) -> c_int;
    pub fn mpv_free(data: Ptr);
    pub fn mpv_wait_event(h: Ptr, timeout: f64) -> *mut MpvEvent;
    pub fn mpv_request_log_messages(h: Ptr, min_level: *const c_char) -> c_int;
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_client_api_version() -> std::ffi::c_ulong;
    pub fn mpv_render_context_create(res: *mut Ptr, h: Ptr, params: *mut MpvRenderParam) -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: Ptr,
        cb: Option<unsafe extern "C" fn(Ptr)>,
        cb_ctx: Ptr,
    );
    pub fn mpv_render_context_update(ctx: Ptr) -> u64;
    pub fn mpv_render_context_render(ctx: Ptr, params: *mut MpvRenderParam) -> c_int;
    pub fn mpv_render_context_report_swap(ctx: Ptr);
    pub fn mpv_render_context_free(ctx: Ptr);
}

/// A C string from mpv or EGL, or "" for null.
pub unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_string_lossy()
            .into_owned()
    }
}

pub fn mpv_err(code: c_int) -> String {
    unsafe { cstr(mpv_error_string(code)) }
}
