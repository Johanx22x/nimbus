// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Raw declarations of the C entry points, written by hand from the
//! system headers (`EGL/egl.h`, `EGL/eglext.h`, `GL/glcorearb.h`,
//! `gbm.h`, `mpv/client.h`, `mpv/render.h`, `mpv/render_gl.h`) of
//! libmpv 0.42 (client API 2.6), Mesa 26.3 and glvnd 1.7. Nothing here is
//! called outside the sibling wrapper modules.
//!
//! Hand-written rather than from a binding crate or bindgen, as in S5a:
//! about sixty entry points, each checked against its header, and no
//! build-time C toolchain or generated code to review. Only entry points
//! that exist in libmpv client API 2.2 (mpv 0.37, the oldest a CI runner
//! links against) are declared.
//!
//! Linking: libmpv, libEGL (glvnd) and libgbm, by name, as the spike did.
//! GL and the EGL extensions are looked up at run time through
//! `eglGetProcAddress`, so libGL/libOpenGL is not linked.

#![allow(unsafe_code, non_camel_case_types, missing_docs)]

use std::ffi::{c_char, c_int, c_void};

pub type Ptr = *mut c_void;
pub type EGLint = i32;
pub type EGLenum = u32;
pub type EGLBoolean = u32;

pub const EGL_NONE: EGLint = 0x3038;
pub const EGL_EXTENSIONS: EGLint = 0x3055;
pub const EGL_VENDOR: EGLint = 0x3053;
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
/// `FD`, `OFFSET`, `PITCH`, `MODIFIER_LO`, `MODIFIER_HI` of planes 0 to 3
/// (`EGL_EXT_image_dma_buf_import` and `..._modifiers`).
pub const EGL_DMA_BUF_PLANE: [[EGLint; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];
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
    pub fn eglGetCurrentContext() -> Ptr;
    pub fn eglQueryString(d: Ptr, name: EGLint) -> *const c_char;
    pub fn eglGetError() -> EGLint;
}

/// EGL extension and GL entry points, looked up through
/// `eglGetProcAddress`.
#[derive(Clone, Copy)]
pub struct EglExt {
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
}

pub const GL_TEXTURE_2D: u32 = 0x0DE1;
pub const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
pub const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
pub const GL_NEAREST: i32 = 0x2600;
pub const GL_FRAMEBUFFER: u32 = 0x8D40;
pub const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
pub const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
pub const GL_RENDERER: u32 = 0x1F01;
pub const GL_NO_ERROR: u32 = 0;
#[cfg(any(test, feature = "readback"))]
pub const GL_PACK_ALIGNMENT: u32 = 0x0D05;
#[cfg(any(test, feature = "readback"))]
pub const GL_RGBA: u32 = 0x1908;
#[cfg(any(test, feature = "readback"))]
pub const GL_UNSIGNED_BYTE: u32 = 0x1401;

/// The GL entry points used. With glvnd they dispatch to whichever
/// context is current on the thread.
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
    pub flush: unsafe extern "C" fn(),
    pub get_error: unsafe extern "C" fn() -> u32,
    pub get_string: unsafe extern "C" fn(u32) -> *const u8,
    pub image_target_texture: unsafe extern "C" fn(u32, Ptr),
    #[cfg(any(test, feature = "readback"))]
    pub read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, Ptr),
    #[cfg(any(test, feature = "readback"))]
    pub pixel_storei: unsafe extern "C" fn(u32, i32),
}

pub const GBM_BO_USE_RENDERING: u32 = 1 << 2;

#[link(name = "gbm")]
unsafe extern "C" {
    pub fn gbm_create_device(fd: c_int) -> Ptr;
    pub fn gbm_device_destroy(dev: Ptr);
    pub fn gbm_bo_create_with_modifiers2(
        dev: Ptr,
        width: u32,
        height: u32,
        format: u32,
        modifiers: *const u64,
        count: u32,
        flags: u32,
    ) -> Ptr;
    pub fn gbm_bo_destroy(bo: Ptr);
    pub fn gbm_bo_get_fd_for_plane(bo: Ptr, plane: c_int) -> c_int;
    pub fn gbm_bo_get_stride_for_plane(bo: Ptr, plane: c_int) -> u32;
    pub fn gbm_bo_get_offset(bo: Ptr, plane: c_int) -> u32;
    pub fn gbm_bo_get_modifier(bo: Ptr) -> u64;
    pub fn gbm_bo_get_plane_count(bo: Ptr) -> c_int;
    pub fn gbm_bo_get_format(bo: Ptr) -> u32;
}

pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_NODE: c_int = 6;
pub const MPV_FORMAT_NODE_ARRAY: c_int = 7;

pub const MPV_ERROR_PROPERTY_UNAVAILABLE: c_int = -10;

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_IDLE: c_int = 11;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;

#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: Ptr,
}

#[repr(C)]
pub struct mpv_event_log_message {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
pub struct mpv_event_end_file {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

/// `mpv_node` with the union reduced to the one member used here: the
/// list pointer of `MPV_FORMAT_NODE_ARRAY`.
///
/// The C union's largest members (`int64_t`, `double`, pointers) are 8
/// bytes with 8-byte alignment on 64-bit targets, so there the union is
/// one 8-byte, 8-aligned field, like the pointer here, and `format`
/// follows at offset 8. On a 32-bit target the pointer would be 4 bytes
/// while the union stays 8: the asserts below stop the build there.
#[repr(C)]
pub struct mpv_node {
    pub list: *mut mpv_node_list,
    pub format: c_int,
}

const _: () = {
    assert!(
        size_of::<usize>() == 8,
        "mpv_node is declared for 64-bit targets only"
    );
    assert!(size_of::<mpv_node>() == 16);
    assert!(align_of::<mpv_node>() == 8);
    assert!(std::mem::offset_of!(mpv_node, format) == 8);
};

#[repr(C)]
pub struct mpv_node_list {
    pub num: c_int,
    pub values: *mut mpv_node,
    pub keys: *mut *mut c_char,
}

pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_ADVANCED_CONTROL: c_int = 10;
pub const MPV_RENDER_PARAM_NEXT_FRAME_INFO: c_int = 11;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const MPV_RENDER_PARAM_DRM_DISPLAY_V2: c_int = 16;

pub const MPV_RENDER_UPDATE_FRAME: u64 = 1;
pub const MPV_RENDER_FRAME_INFO_PRESENT: u64 = 1;
pub const MPV_RENDER_FRAME_INFO_REDRAW: u64 = 1 << 1;

#[repr(C)]
pub struct mpv_render_param {
    pub kind: c_int,
    pub data: Ptr,
}

#[repr(C)]
pub struct mpv_opengl_init_params {
    pub get_proc_address: Option<unsafe extern "C" fn(Ptr, *const c_char) -> Ptr>,
    pub get_proc_address_ctx: Ptr,
}

#[repr(C)]
pub struct mpv_opengl_fbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct mpv_opengl_drm_params_v2 {
    pub fd: c_int,
    pub crtc_id: c_int,
    pub connector_id: c_int,
    pub atomic_request_ptr: Ptr,
    pub render_fd: c_int,
}

#[repr(C)]
pub struct mpv_render_frame_info {
    pub flags: u64,
    pub target_time: i64,
}

#[link(name = "mpv")]
unsafe extern "C" {
    pub fn mpv_client_api_version() -> std::ffi::c_ulong;
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_create() -> Ptr;
    pub fn mpv_initialize(h: Ptr) -> c_int;
    pub fn mpv_terminate_destroy(h: Ptr);
    pub fn mpv_set_option_string(h: Ptr, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_set_option(h: Ptr, name: *const c_char, format: c_int, data: Ptr) -> c_int;
    pub fn mpv_get_property(h: Ptr, name: *const c_char, format: c_int, data: Ptr) -> c_int;
    pub fn mpv_set_property_string(h: Ptr, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_command(h: Ptr, args: *mut *const c_char) -> c_int;
    pub fn mpv_free(data: Ptr);
    #[cfg(test)]
    pub fn mpv_free_node_contents(node: *mut mpv_node);
    pub fn mpv_wait_event(h: Ptr, timeout: f64) -> *mut mpv_event;
    pub fn mpv_wakeup(h: Ptr);
    pub fn mpv_get_time_ns(h: Ptr) -> i64;
    pub fn mpv_request_log_messages(h: Ptr, min_level: *const c_char) -> c_int;
    pub fn mpv_render_context_create(res: *mut Ptr, h: Ptr, params: *mut mpv_render_param)
    -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: Ptr,
        cb: Option<unsafe extern "C" fn(Ptr)>,
        cb_ctx: Ptr,
    );
    pub fn mpv_render_context_update(ctx: Ptr) -> u64;
    pub fn mpv_render_context_get_info(ctx: Ptr, param: mpv_render_param) -> c_int;
    pub fn mpv_render_context_render(ctx: Ptr, params: *mut mpv_render_param) -> c_int;
    pub fn mpv_render_context_report_swap(ctx: Ptr);
    pub fn mpv_render_context_free(ctx: Ptr);
}
