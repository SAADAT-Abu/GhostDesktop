//! Minimal off-screen EGL/OpenGL ES renderer that turns exported framebuffers into BGRA pixels.
//!
//! Graphics cards store framebuffers in private tiled layouts, so the CPU cannot read them
//! directly; the driver has to convert them. The libraries are loaded at runtime, which keeps
//! GhostDesk usable on computers without them.
//!
//! @author kongweiguang

use std::{
    ffi::{CStr, CString, c_char, c_void},
    os::fd::AsRawFd,
    path::Path,
    ptr,
};

use ghostdesk_application::AppError;
use libloading::Library;

use super::device::ExportedFramebuffer;

type Handle = *mut c_void;
type GetProcAddress = unsafe extern "C" fn(*const c_char) -> Handle;

const EGL_NONE: i32 = 0x3038;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;
const EGL_DRM_DEVICE_FILE_EXT: i32 = 0x3233;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
/// `FD, OFFSET, PITCH, MODIFIER_LO, MODIFIER_HI` for each of the four possible layers.
const EGL_LAYER_ATTRIBUTES: [[i32; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE_EXTERNAL_OES: u32 = 0x8D65;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_LINEAR: i32 = 0x2601;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FLOAT: u32 = 0x1406;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_BLEND: u32 = 0x0BE2;
const GL_ONE: u32 = 1;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
const GL_TRIANGLE_STRIP: u32 = 5;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;

/// The first framebuffer row is the top of the picture. It is drawn to the bottom row of the
/// target, which is the first row `glReadPixels` returns, so no flip is needed.
const VERTEX_SHADER: &str = "
attribute vec2 corner;
uniform vec4 dst;
uniform vec4 src;
varying vec2 position;
void main() {
    position = src.xy + corner * src.zw;
    gl_Position = vec4((dst.xy + corner * dst.zw) * 2.0 - 1.0, 0.0, 1.0);
}";

/// Swaps red and blue, because the encoder pipeline expects BGRA.
const FRAGMENT_SHADER: &str = "#extension GL_OES_EGL_image_external : require
precision highp float;
uniform samplerExternalOES picture;
varying vec2 position;
void main() {
    gl_FragColor = texture2D(picture, position).bgra;
}";

const CORNERS: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];

macro_rules! gl_functions {
    ($($field:ident : $symbol:literal => fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Functions {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Functions {
            /// # Safety
            /// `resolve` must come from `eglGetProcAddress` of a loaded EGL library that outlives
            /// the returned table.
            unsafe fn load(resolve: GetProcAddress) -> Result<Self, AppError> {
                Ok(Self {
                    $($field: {
                        let name = CString::new($symbol).map_err(|err| gl_error($symbol, err))?;
                        // SAFETY: `name` is a valid C string and `resolve` is eglGetProcAddress.
                        let address = unsafe { resolve(name.as_ptr()) };
                        if address.is_null() {
                            return Err(gl_error("find a driver function", $symbol));
                        }
                        // SAFETY: the driver returned the address of the function with this name,
                        // whose C signature is the one declared in the table below.
                        unsafe {
                            std::mem::transmute::<
                                Handle,
                                unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                            >(address)
                        }
                    },)*
                })
            }
        }
    };
}

gl_functions! {
    query_devices: "eglQueryDevicesEXT" => fn(i32, *mut Handle, *mut i32) -> u32;
    query_device_string: "eglQueryDeviceStringEXT" => fn(Handle, i32) -> *const c_char;
    get_platform_display: "eglGetPlatformDisplayEXT" => fn(u32, Handle, *const i32) -> Handle;
    initialize: "eglInitialize" => fn(Handle, *mut i32, *mut i32) -> u32;
    terminate: "eglTerminate" => fn(Handle) -> u32;
    query_string: "eglQueryString" => fn(Handle, i32) -> *const c_char;
    bind_api: "eglBindAPI" => fn(u32) -> u32;
    create_context: "eglCreateContext" => fn(Handle, Handle, Handle, *const i32) -> Handle;
    destroy_context: "eglDestroyContext" => fn(Handle, Handle) -> u32;
    make_current: "eglMakeCurrent" => fn(Handle, Handle, Handle, Handle) -> u32;
    egl_error: "eglGetError" => fn() -> i32;
    create_image: "eglCreateImageKHR" => fn(Handle, Handle, u32, Handle, *const i32) -> Handle;
    destroy_image: "eglDestroyImageKHR" => fn(Handle, Handle) -> u32;
    image_target_texture: "glEGLImageTargetTexture2DOES" => fn(u32, Handle);
    gen_textures: "glGenTextures" => fn(i32, *mut u32);
    delete_textures: "glDeleteTextures" => fn(i32, *const u32);
    bind_texture: "glBindTexture" => fn(u32, u32);
    tex_parameter: "glTexParameteri" => fn(u32, u32, i32);
    tex_image: "glTexImage2D" => fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    gen_framebuffers: "glGenFramebuffers" => fn(i32, *mut u32);
    bind_framebuffer: "glBindFramebuffer" => fn(u32, u32);
    framebuffer_texture: "glFramebufferTexture2D" => fn(u32, u32, u32, u32, i32);
    framebuffer_status: "glCheckFramebufferStatus" => fn(u32) -> u32;
    create_shader: "glCreateShader" => fn(u32) -> u32;
    shader_source: "glShaderSource" => fn(u32, i32, *const *const c_char, *const i32);
    compile_shader: "glCompileShader" => fn(u32);
    get_shader: "glGetShaderiv" => fn(u32, u32, *mut i32);
    create_program: "glCreateProgram" => fn() -> u32;
    attach_shader: "glAttachShader" => fn(u32, u32);
    link_program: "glLinkProgram" => fn(u32);
    get_program: "glGetProgramiv" => fn(u32, u32, *mut i32);
    use_program: "glUseProgram" => fn(u32);
    attribute_location: "glGetAttribLocation" => fn(u32, *const c_char) -> i32;
    uniform_location: "glGetUniformLocation" => fn(u32, *const c_char) -> i32;
    enable_attribute: "glEnableVertexAttribArray" => fn(u32);
    attribute_pointer: "glVertexAttribPointer" => fn(u32, i32, u32, u8, i32, *const c_void);
    uniform4: "glUniform4f" => fn(i32, f32, f32, f32, f32);
    viewport: "glViewport" => fn(i32, i32, i32, i32);
    enable: "glEnable" => fn(u32);
    blend_func: "glBlendFunc" => fn(u32, u32);
    clear_color: "glClearColor" => fn(f32, f32, f32, f32);
    clear: "glClear" => fn(u32);
    draw_arrays: "glDrawArrays" => fn(u32, i32, i32);
    pixel_store: "glPixelStorei" => fn(u32, i32);
    read_pixels: "glReadPixels" => fn(i32, i32, i32, i32, u32, u32, *mut c_void);
    gl_error: "glGetError" => fn() -> u32;
}

fn gl_error(action: &str, detail: impl std::fmt::Display) -> AppError {
    AppError::Media(format!(
        "The graphics driver could not {action} for screen capture: {detail}"
    ))
}

/// One framebuffer to draw, with normalized rectangles from [`super::plan`].
pub struct DrawLayer {
    pub framebuffer: ExportedFramebuffer,
    pub dst: [f32; 4],
    pub src: [f32; 4],
}

pub struct GlReader {
    gl: Functions,
    display: Handle,
    context: Handle,
    dst_uniform: i32,
    src_uniform: i32,
    corner_attribute: u32,
    target_texture: u32,
    target_size: (u32, u32),
    /// Declared last: the function table must not outlive the library.
    _library: Library,
}

// SAFETY: the context is bound to a thread only inside `read`, which releases it again before it
// returns, and `&mut self` keeps two threads from using it at the same time.
unsafe impl Send for GlReader {}

impl GlReader {
    /// Creates a renderer on the graphics card with this device path.
    pub fn new(card_path: &Path) -> Result<Self, AppError> {
        // SAFETY: loading the system EGL library runs only its regular initializers.
        let library = unsafe { Library::new("libEGL.so.1") }
            .map_err(|err| gl_error("load libEGL.so.1", err))?;
        // SAFETY: `eglGetProcAddress` has exactly this signature in every EGL version.
        let resolve: GetProcAddress = unsafe {
            *library
                .get::<GetProcAddress>(b"eglGetProcAddress\0")
                .map_err(|err| gl_error("load EGL", err))?
        };
        // SAFETY: `library` is stored next to the table and dropped after it.
        let gl = unsafe { Functions::load(resolve) }?;
        let display = open_display(&gl, card_path)?;

        // SAFETY: `display` is initialized; without a config the context is only valid for
        // off-screen use, which `open_display` checked for.
        let context = unsafe {
            (gl.bind_api)(EGL_OPENGL_ES_API);
            let attributes = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
            (gl.create_context)(
                display,
                ptr::null_mut(),
                ptr::null_mut(),
                attributes.as_ptr(),
            )
        };
        if context.is_null() {
            // SAFETY: plain error query and cleanup of the display opened above.
            let code = unsafe {
                let code = (gl.egl_error)();
                (gl.terminate)(display);
                code
            };
            return Err(gl_error("create a context", format!("EGL error {code:#x}")));
        }
        let mut reader = Self {
            gl,
            display,
            context,
            dst_uniform: -1,
            src_uniform: -1,
            corner_attribute: 0,
            target_texture: 0,
            target_size: (0, 0),
            _library: library,
        };
        reader.with_context(Self::prepare)?;
        Ok(reader)
    }

    fn with_context<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let none = ptr::null_mut();
        // SAFETY: both handles are alive; surfaceless contexts are supported (checked on creation).
        if unsafe { (self.gl.make_current)(self.display, none, none, self.context) } == 0 {
            // SAFETY: plain error query.
            let code = unsafe { (self.gl.egl_error)() };
            return Err(gl_error(
                "activate a context",
                format!("EGL error {code:#x}"),
            ));
        }
        let result = work(self);
        // SAFETY: releases the context from this thread, so another one can use it next.
        unsafe { (self.gl.make_current)(self.display, none, none, none) };
        result
    }

    fn compile(&self, kind: u32, source: &str) -> Result<u32, AppError> {
        let text = CString::new(source).map_err(|err| gl_error("compile a shader", err))?;
        // SAFETY: called with a current context; the pointers live across the calls.
        unsafe {
            let shader = (self.gl.create_shader)(kind);
            (self.gl.shader_source)(shader, 1, &text.as_ptr(), ptr::null());
            (self.gl.compile_shader)(shader);
            let mut ok = 0;
            (self.gl.get_shader)(shader, GL_COMPILE_STATUS, &mut ok);
            if ok == 0 {
                return Err(gl_error("compile a shader", kind));
            }
            Ok(shader)
        }
    }

    fn prepare(&mut self) -> Result<(), AppError> {
        let vertex = self.compile(GL_VERTEX_SHADER, VERTEX_SHADER)?;
        let fragment = self.compile(GL_FRAGMENT_SHADER, FRAGMENT_SHADER)?;
        // SAFETY: called with a current context; every pointer refers to a live local.
        unsafe {
            let gl = &self.gl;
            let program = (gl.create_program)();
            (gl.attach_shader)(program, vertex);
            (gl.attach_shader)(program, fragment);
            (gl.link_program)(program);
            let mut ok = 0;
            (gl.get_program)(program, GL_LINK_STATUS, &mut ok);
            if ok == 0 {
                return Err(gl_error("link a shader", "no details"));
            }
            (gl.use_program)(program);
            self.dst_uniform = (gl.uniform_location)(program, c"dst".as_ptr());
            self.src_uniform = (gl.uniform_location)(program, c"src".as_ptr());
            let corner = (gl.attribute_location)(program, c"corner".as_ptr());
            self.corner_attribute =
                u32::try_from(corner).map_err(|err| gl_error("prepare a shader", err))?;
            (gl.enable_attribute)(self.corner_attribute);
            (gl.enable)(GL_BLEND);
            (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (gl.pixel_store)(GL_PACK_ALIGNMENT, 4);
            (gl.clear_color)(0.0, 0.0, 0.0, 1.0);
            (gl.gen_textures)(1, &mut self.target_texture);
            let mut framebuffer = 0;
            (gl.gen_framebuffers)(1, &mut framebuffer);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, framebuffer);
        }
        Ok(())
    }

    fn resize(&mut self, size: (u32, u32)) -> Result<(), AppError> {
        if self.target_size == size {
            return Ok(());
        }
        let (width, height) = gl_size(size)?;
        // SAFETY: called with a current context; no pixel data is uploaded.
        let status = unsafe {
            let gl = &self.gl;
            (gl.bind_texture)(GL_TEXTURE_2D, self.target_texture);
            (gl.tex_parameter)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_image)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA as i32,
                width,
                height,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                ptr::null(),
            );
            (gl.framebuffer_texture)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                self.target_texture,
                0,
            );
            (gl.viewport)(0, 0, width, height);
            (gl.framebuffer_status)(GL_FRAMEBUFFER)
        };
        if status != GL_FRAMEBUFFER_COMPLETE {
            return Err(gl_error("prepare the picture", format!("{status:#x}")));
        }
        self.target_size = size;
        Ok(())
    }

    fn import(&self, framebuffer: &ExportedFramebuffer) -> Result<Handle, AppError> {
        let (width, height) = gl_size(framebuffer.size)?;
        let mut attributes = vec![
            EGL_WIDTH,
            width,
            EGL_HEIGHT,
            height,
            EGL_LINUX_DRM_FOURCC_EXT,
            framebuffer.fourcc as i32,
        ];
        for (layer, names) in framebuffer.layers.iter().zip(EGL_LAYER_ATTRIBUTES) {
            attributes.extend([
                names[0],
                layer.fd.as_raw_fd(),
                names[1],
                layer.offset as i32,
                names[2],
                layer.pitch as i32,
            ]);
            if let Some(modifier) = framebuffer.modifier {
                attributes.extend([names[3], modifier as i32, names[4], (modifier >> 32) as i32]);
            }
        }
        attributes.push(EGL_NONE);
        // SAFETY: the list is terminated; EGL duplicates the file descriptors it needs.
        let image = unsafe {
            (self.gl.create_image)(
                self.display,
                ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                ptr::null_mut(),
                attributes.as_ptr(),
            )
        };
        if image.is_null() {
            // SAFETY: plain error query.
            let code = unsafe { (self.gl.egl_error)() };
            return Err(gl_error(
                "open a framebuffer",
                format!(
                    "EGL error {code:#x}, format {:#x}, layout {:?}",
                    framebuffer.fourcc, framebuffer.modifier
                ),
            ));
        }
        Ok(image)
    }

    /// Draws the layers from bottom to top and reads the result as tightly packed BGRA rows.
    pub fn read(
        &mut self,
        size: (u32, u32),
        layers: &[DrawLayer],
        out: &mut [u8],
    ) -> Result<(), AppError> {
        let expected = size.0 as usize * size.1 as usize * 4;
        if out.len() != expected {
            return Err(gl_error(
                "copy the picture",
                format!("buffer has {} bytes instead of {expected}", out.len()),
            ));
        }
        self.with_context(|reader| {
            reader.resize(size)?;
            // SAFETY: called with a current context.
            unsafe { (reader.gl.clear)(GL_COLOR_BUFFER_BIT) };
            for layer in layers {
                reader.draw(layer)?;
            }
            let (width, height) = gl_size(size)?;
            // SAFETY: `out` has room for `width * height` RGBA pixels (checked above).
            let code = unsafe {
                (reader.gl.read_pixels)(
                    0,
                    0,
                    width,
                    height,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    out.as_mut_ptr().cast(),
                );
                (reader.gl.gl_error)()
            };
            if code != 0 {
                return Err(gl_error("copy the picture", format!("GL error {code:#x}")));
            }
            Ok(())
        })
    }

    fn draw(&self, layer: &DrawLayer) -> Result<(), AppError> {
        let image = self.import(&layer.framebuffer)?;
        let gl = &self.gl;
        let [dst_x, dst_y, dst_w, dst_h] = layer.dst;
        let [src_x, src_y, src_w, src_h] = layer.src;
        // SAFETY: called with a current context; `CORNERS` is static and `image` stays alive until
        // the draw call was issued, after which the driver holds its own reference.
        unsafe {
            let mut texture = 0;
            (gl.gen_textures)(1, &mut texture);
            (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, texture);
            (gl.tex_parameter)(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameter)(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.image_target_texture)(GL_TEXTURE_EXTERNAL_OES, image);
            (gl.uniform4)(self.dst_uniform, dst_x, dst_y, dst_w, dst_h);
            (gl.uniform4)(self.src_uniform, src_x, src_y, src_w, src_h);
            (gl.attribute_pointer)(
                self.corner_attribute,
                2,
                GL_FLOAT,
                0,
                0,
                CORNERS.as_ptr().cast(),
            );
            (gl.draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            (gl.delete_textures)(1, &texture);
            (gl.destroy_image)(self.display, image);
        }
        Ok(())
    }
}

impl Drop for GlReader {
    fn drop(&mut self) {
        // SAFETY: destroys the handles created in `new` exactly once; the display is private to
        // this process and no other reader uses the same context.
        unsafe { (self.gl.destroy_context)(self.display, self.context) };
    }
}

fn gl_size(size: (u32, u32)) -> Result<(i32, i32), AppError> {
    match (i32::try_from(size.0), i32::try_from(size.1)) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 => Ok((width, height)),
        _ => Err(gl_error("use this picture size", format!("{size:?}"))),
    }
}

/// Opens the driver display that belongs to `card_path`, so a computer with two graphics cards
/// converts the picture on the card that shows it.
fn open_display(gl: &Functions, card_path: &Path) -> Result<Handle, AppError> {
    let mut devices = [ptr::null_mut(); 16];
    let mut count = 0;
    // SAFETY: the array has room for the 16 devices requested.
    if unsafe { (gl.query_devices)(16, devices.as_mut_ptr(), &mut count) } == 0 {
        return Err(gl_error("list graphics cards", "the query failed"));
    }
    let count = usize::try_from(count).unwrap_or(0).min(devices.len());
    let device = devices[..count].iter().copied().find(|device| {
        // SAFETY: `device` came from the driver; the result is null or a static C string.
        let path = unsafe { (gl.query_device_string)(*device, EGL_DRM_DEVICE_FILE_EXT) };
        !path.is_null()
            // SAFETY: not null, and valid as long as the library is loaded.
            && unsafe { CStr::from_ptr(path) }.to_bytes()
                == card_path.as_os_str().as_encoded_bytes()
    });
    let Some(device) = device else {
        return Err(gl_error("find the graphics card", card_path.display()));
    };
    // SAFETY: `device` belongs to the device platform.
    let display =
        unsafe { (gl.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, device, ptr::null()) };
    let (mut major, mut minor) = (0, 0);
    // SAFETY: `display` is checked for null first; the version pointers are live locals.
    if display.is_null() || unsafe { (gl.initialize)(display, &mut major, &mut minor) } == 0 {
        // SAFETY: plain error query.
        let code = unsafe { (gl.egl_error)() };
        return Err(gl_error("start", format!("EGL error {code:#x}")));
    }
    // SAFETY: `display` is initialized; the result is null or a static C string.
    let extensions = unsafe {
        let raw = (gl.query_string)(display, EGL_EXTENSIONS);
        if raw.is_null() {
            String::new()
        } else {
            CStr::from_ptr(raw).to_string_lossy().into_owned()
        }
    };
    for needed in [
        "EGL_EXT_image_dma_buf_import",
        "EGL_KHR_no_config_context",
        "EGL_KHR_surfaceless_context",
    ] {
        if !extensions.split_whitespace().any(|name| name == needed) {
            return Err(gl_error("provide a required feature", needed));
        }
    }
    Ok(display)
}
