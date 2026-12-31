//! H.264 decoding with Cisco's OpenH264, loaded at run time (Linux and Windows).
//!
//! Cisco pays the H.264 patent fees for its OpenH264 binary, but only for copies that users
//! download from Cisco themselves. So LumaCast doesn't ship it.
//! * Linux: Flatpak installs it as an extension; the AppImage fetches it on its first start
//!   (packaging/appimage/AppRun) and passes the path in `LUMACAST_OPENH264`.
//! * Windows: on the first start LumaCast fetches
//! `openh264-2.5.1-win64.dll.bz2` from ciscobinary.openh264.org, checks its SHA-256, and keeps
//! the DLL in `%LOCALAPPDATA%\Lumacast\openh264`. Plain HTTP is enough because of the checksum,
//! and it also works on Windows 7, whose built-in TLS is too old for many servers.
//! * Newer versions come from Cisco through Components in the About box (src/components.rs);
//!   that copy, named in `openh264/current`, is used first on every system.
//!
//! OpenH264 Video Codec provided by Cisco Systems, Inc.

use std::ffi::{c_int, c_long, c_uchar, c_uint, c_void};
#[cfg(windows)]
use std::io::{Read, Write};
#[cfg(windows)]
use std::net::TcpStream;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::Mutex;
#[cfg(windows)]
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
#[cfg(windows)]
use anyhow::Context;
#[cfg(windows)]
use sha2::{Digest, Sha256};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tracing::{info, warn};

#[cfg(windows)]
const HOST: &str = "ciscobinary.openh264.org";
#[cfg(windows)]
const FILE: &str = "openh264-2.5.1-win64.dll.bz2";
/// SHA-256 of Cisco's `openh264-2.5.1-win64.dll.bz2`. The DLL inside matches the MD5 that Cisco
/// publishes in `openh264-2.5.1-win64.dll.signed.md5.txt` (12121eee8a509dc3b5871b2c042a0075).
#[cfg(windows)]
const SHA256: &str = "95b3ff9dc0b23a15b88dc7dec94439187c673718e8e6505cb3e1878ca87dac0f";
#[cfg(windows)]
const DLL: &str = "openh264-2.5.1-win64.dll";

#[cfg(windows)]
pub const CREDIT: &str = "OpenH264 Video Codec provided by Cisco Systems, Inc.";

#[cfg(windows)]
fn folder() -> PathBuf {
    crate::components::openh264_dir().unwrap_or_else(|| std::env::temp_dir().join("Lumacast").join("openh264"))
}

/// The copy updated from Cisco if there is one, else the one fetched on the first start.
#[cfg(windows)]
fn dll_path() -> PathBuf {
    crate::components::openh264_current().unwrap_or_else(|| folder().join(DLL))
}

#[cfg(windows)]
static DOWNLOAD: Mutex<()> = Mutex::new(());

/// Downloads Cisco's decoder unless it is already there. Called on start, in the background.
#[cfg(windows)]
pub fn ensure_installed() -> Result<()> {
    let _one_at_a_time = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    let path = dll_path();
    if path.exists() {
        return Ok(());
    }
    info!("downloading Cisco's OpenH264 video decoder from {HOST}");
    let compressed = http_get(HOST, &format!("/{FILE}")).context("downloading OpenH264 from Cisco")?;
    let sum = Sha256::digest(&compressed).iter().map(|b| format!("{b:02x}")).collect::<String>();
    if sum != SHA256 {
        bail!("the OpenH264 download from Cisco has an unexpected checksum");
    }
    let mut dll = Vec::new();
    bzip2_rs::DecoderReader::new(compressed.as_slice()).read_to_end(&mut dll).context("unpacking OpenH264")?;
    std::fs::create_dir_all(folder())?;
    let tmp = path.with_extension("download");
    std::fs::write(&tmp, &dll)?;
    std::fs::rename(&tmp, &path)?;
    let _ = std::fs::write(folder().join("NOTICE.txt"), format!("{CREDIT}\r\nhttps://www.openh264.org/BINARY_LICENSE.txt\r\n"));
    info!(bytes = dll.len(), "OpenH264 installed");
    Ok(())
}

/// A minimal HTTP/1.1 GET (Connection: close), enough for Cisco's static file server.
#[cfg(windows)]
fn http_get(host: &str, path: &str) -> Result<Vec<u8>> {
    use std::net::ToSocketAddrs;
    let addr = (host, 80).to_socket_addrs()?.next().ok_or_else(|| anyhow!("{host} not found"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(15))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: LumaCast\r\nConnection: close\r\n\r\n")?;
    let mut response = Vec::new();
    stream.take(16 * 1024 * 1024).read_to_end(&mut response)?;
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("bad HTTP reply"))?;
    let head = String::from_utf8_lossy(&response[..end]).to_string();
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        bail!("HTTP {status} from {host}");
    }
    let body = &response[end + 4..];
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        return dechunk(body);
    }
    Ok(body.to_vec())
}

#[cfg(windows)]
fn dechunk(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = data.windows(2).position(|w| w == b"\r\n").ok_or_else(|| anyhow!("bad chunk"))?;
        let size = usize::from_str_radix(String::from_utf8_lossy(&data[..line]).split(';').next().unwrap_or("").trim(), 16)?;
        data = &data[line + 2..];
        if size == 0 {
            return Ok(out);
        }
        out.extend_from_slice(data.get(..size).ok_or_else(|| anyhow!("short chunk"))?);
        data = data.get(size + 2..).unwrap_or(&[]);
    }
}

// ---------------------------------------------------------------- loading the library

/// Cisco's library, loaded at run time (never linked: LumaCast must run without it).
struct Library(*mut c_void);

/// Releases the library after the decoder made from it is gone (`VideoDecoder` drops its
/// decoder first, then this), so each cast and each version check unloads what it loaded.
impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: a module from LoadLibraryW, released once.
        let _ = unsafe { windows::Win32::Foundation::FreeLibrary(windows::Win32::Foundation::HMODULE(self.0)) };
        #[cfg(target_os = "linux")]
        // SAFETY: a handle from dlopen, released once.
        unsafe {
            libc::dlclose(self.0);
        }
    }
}

impl Library {
    #[cfg(windows)]
    fn open_openh264() -> Result<Self> {
        use windows::core::HSTRING;
        use windows::Win32::System::LibraryLoader::LoadLibraryW;
        let path = dll_path();
        if !path.exists() {
            // Maybe the first start was offline: try once more now.
            ensure_installed().context(
                "Cisco's OpenH264 video decoder is missing; connect to the internet and start LumaCast again",
            )?;
        }
        // SAFETY: loading a DLL by full path.
        let module = unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }.context("loading OpenH264")?;
        Ok(Self(module.0))
    }

    /// Flatpak: the org.freedesktop.Platform.openh264 extension. AppImage: downloaded by AppRun
    /// into a folder on the library path. Elsewhere: the system's own copy, if any.
    #[cfg(target_os = "linux")]
    fn open_openh264() -> Result<Self> {
        let own = crate::components::openh264_current().map(|p| p.to_string_lossy().to_string());
        let candidates = own.iter().map(String::as_str).chain(["/app/lib/openh264/extra/libopenh264.so.7", "libopenh264.so.7"]);
        for name in candidates {
            let c = std::ffi::CString::new(name).expect("no NUL");
            // SAFETY: dlopen with a NUL-terminated name.
            let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                info!(library = name, "Cisco's OpenH264 loaded");
                return Ok(Self(handle));
            }
        }
        if std::env::var_os("FLATPAK_ID").is_some() {
            bail!(
                "The H.264 video decoder from Cisco (OpenH264) is missing. Install it with: \
                 flatpak install flathub org.freedesktop.Platform.openh264//2.5.1"
            );
        }
        bail!(
            "The H.264 video decoder from Cisco (OpenH264) is missing. LumaCast downloads it when it \
             starts; connect to the internet and start LumaCast again"
        )
    }

    /// One particular file (the check of a new version).
    fn open_path(path: &std::path::Path) -> Result<Self> {
        #[cfg(windows)]
        {
            use windows::core::HSTRING;
            use windows::Win32::System::LibraryLoader::LoadLibraryW;
            // SAFETY: loading a DLL by full path.
            let module = unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }.context("loading OpenH264")?;
            Ok(Self(module.0))
        }
        #[cfg(target_os = "linux")]
        {
            let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())?;
            // SAFETY: dlopen with a NUL-terminated name.
            let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                bail!("couldn't load {}", path.display());
            }
            Ok(Self(handle))
        }
    }

    fn symbol(&self, name: &std::ffi::CStr) -> Result<*const c_void> {
        #[cfg(windows)]
        // SAFETY: the module is loaded; the name is NUL-terminated.
        let f = unsafe {
            windows::Win32::System::LibraryLoader::GetProcAddress(
                windows::Win32::Foundation::HMODULE(self.0),
                windows::core::PCSTR(name.as_ptr().cast()),
            )
        }
        .map(|f| f as *const c_void);
        #[cfg(target_os = "linux")]
        // SAFETY: the handle is open; the name is NUL-terminated.
        let f = Some(unsafe { libc::dlsym(self.0, name.as_ptr()) } as *const c_void).filter(|p| !p.is_null());
        f.ok_or_else(|| anyhow!("OpenH264 has no {}", name.to_string_lossy()))
    }
}

// ---------------------------------------------------------------- decoder (codec_api.h, C interface)

#[repr(C)]
struct VideoProperty {
    size: c_uint,
    bitstream_type: c_int, // VIDEO_BITSTREAM_AVC = 0
}

#[repr(C)]
struct DecodingParam {
    file_name_restructed: *mut i8,
    cpu_load: c_uint,
    target_dq_layer: c_uchar,
    error_concealment: c_int, // ERROR_CON_IDC
    parse_only: bool,
    video_property: VideoProperty,
}

#[repr(C)]
struct SysMemBuffer {
    width: c_int,
    height: c_int,
    format: c_int,
    stride: [c_int; 2],
}

#[repr(C)]
struct BufferInfo {
    buffer_status: c_int,
    in_timestamp: u64,
    out_timestamp: u64,
    system_buffer: SysMemBuffer,
    dst: [*mut c_uchar; 3],
}

type Decoder = *const *const Vtbl;

#[repr(C)]
struct Vtbl {
    initialize: unsafe extern "C" fn(Decoder, *const DecodingParam) -> c_long,
    uninitialize: unsafe extern "C" fn(Decoder) -> c_long,
    decode_frame: *const c_void,
    decode_frame_no_delay: unsafe extern "C" fn(Decoder, *const c_uchar, c_int, *mut *mut c_uchar, *mut BufferInfo) -> c_int,
}

type CreateFn = unsafe extern "C" fn(*mut Decoder) -> c_long;
type DestroyFn = unsafe extern "C" fn(Decoder);

pub struct VideoDecoder {
    decoder: Decoder,
    destroy: DestroyFn,
    _lib: Library,
    display: (u32, u32),
    fed: u64,
    decoded: u64,
    ready: Option<Planes>,
}

// The decoder is only used from one thread at a time: made by the engine, then moved to the video thread.
unsafe impl Send for VideoDecoder {}

/// The version of the OpenH264 that video would use now, if there is one.
pub fn library_version() -> Option<String> {
    #[repr(C)]
    struct Version {
        major: c_uint,
        minor: c_uint,
        revision: c_uint,
        reserved: c_uint,
    }
    let lib = Library::open_openh264().ok()?;
    // SAFETY: WelsGetCodecVersionEx fills a struct of four unsigned ints (codec_api.h).
    unsafe {
        let get: unsafe extern "C" fn(*mut Version) = std::mem::transmute(lib.symbol(c"WelsGetCodecVersionEx").ok()?);
        let mut v = Version { major: 0, minor: 0, revision: 0, reserved: 0 };
        get(&mut v);
        Some(format!("{}.{}.{}", v.major, v.minor, v.revision))
    }
}

/// `lumacast --check-openh264 <library>`: decodes a small test picture with that library.
/// Run as its own process, so a library that doesn't fit can't crash the running LumaCast.
pub fn check_library(path: &std::path::Path) -> Result<()> {
    let mut decoder = VideoDecoder::with_library(Library::open_path(path)?, 64, 64)?;
    decoder.decode(include_bytes!("test-picture.h264"));
    if decoder.picture().is_none() {
        bail!("OpenH264 decoded no picture");
    }
    Ok(())
}

impl VideoDecoder {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        Self::with_library(Library::open_openh264()?, width, height)
    }

    fn with_library(lib: Library, width: u32, height: u32) -> Result<Self> {
        // SAFETY: Cisco's library (checked by SHA-256 when LumaCast downloaded it); the two
        // exported C functions have the signatures fixed by codec_api.h.
        unsafe {
            let create: CreateFn = std::mem::transmute(lib.symbol(c"WelsCreateDecoder")?);
            let destroy: DestroyFn = std::mem::transmute(lib.symbol(c"WelsDestroyDecoder")?);
            let mut decoder: Decoder = std::ptr::null();
            if create(&mut decoder) != 0 || decoder.is_null() {
                bail!("OpenH264 couldn't create a decoder");
            }
            let param = DecodingParam {
                file_name_restructed: std::ptr::null_mut(),
                cpu_load: 0,
                target_dq_layer: u8::MAX,
                error_concealment: 2, // ERROR_CON_SLICE_COPY: hide lost packets
                parse_only: false,
                video_property: VideoProperty { size: std::mem::size_of::<VideoProperty>() as c_uint, bitstream_type: 0 },
            };
            if ((**decoder).initialize)(decoder, &param) != 0 {
                destroy(decoder);
                bail!("OpenH264 couldn't start");
            }
            info!(width, height, "H.264 decoder ready (Cisco OpenH264)");
            Ok(Self { decoder, destroy, _lib: lib, display: (width, height), fed: 0, decoded: 0, ready: None })
        }
    }

    /// Decodes one H.264 frame. The result can then be fetched with [`Self::picture`]; leaving
    /// it out when the window can't show it saves most of the work per frame.
    pub fn decode(&mut self, h264: &[u8]) -> Decoded {
        self.fed += 1;
        if self.fed == 1 {
            info!(bytes = h264.len(), "first H.264 frame received");
        }
        self.ready = None;
        let mut planes: [*mut c_uchar; 3] = [std::ptr::null_mut(); 3];
        // SAFETY: zeroed BufferInfo is a valid "nothing yet" value for the C struct.
        let mut info: BufferInfo = unsafe { std::mem::zeroed() };
        // SAFETY: valid decoder; the input slice outlives the call; output planes are owned by
        // the decoder and stay valid until the next decode call.
        let state = unsafe {
            ((**self.decoder).decode_frame_no_delay)(self.decoder, h264.as_ptr(), h264.len() as c_int, planes.as_mut_ptr(), &mut info)
        };
        if state != 0 && self.decoded == 0 && self.fed % 60 == 1 {
            warn!(state, "OpenH264 is waiting for a complete picture");
        }
        let picture = info.buffer_status == 1 && planes.iter().all(|p| !p.is_null());
        if picture {
            self.decoded += 1;
            let b = &info.system_buffer;
            let size = |v: c_int| v.max(0) as usize;
            self.ready = Some(Planes { planes, size: (size(b.width), size(b.height)), stride: (size(b.stride[0]), size(b.stride[1])) });
            if self.decoded == 1 {
                info!(fed = self.fed, size = ?(b.width, b.height), "first picture decoded");
            }
        }
        // DECODING_STATE: a missing reference (2), a broken stream (4), a missing layer (8), no
        // parameter sets (0x10) or a hidden error (0x20). All stay visible until a key frame.
        Decoded { picture, damaged: state & 0x3E != 0 }
    }

    /// The last decoded frame as a picture, if the last [`Self::decode`] gave one.
    pub fn picture(&self) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        let Planes { planes, size: (w, h), stride: (ys, uvs) } = self.ready.as_ref()?;
        // SAFETY: OpenH264 returned three I420 planes of these strides and sizes; `ready` is
        // cleared before the next decode call, so they are still valid.
        let (y, u, v) = unsafe {
            (
                std::slice::from_raw_parts(planes[0], ys * h),
                std::slice::from_raw_parts(planes[1], uvs * h.div_ceil(2)),
                std::slice::from_raw_parts(planes[2], uvs * h.div_ceil(2)),
            )
        };
        i420_to_rgba(y, u, v, *ys, *uvs, (*w as u32, *h as u32), self.display)
    }
}

/// What came of one H.264 frame.
pub struct Decoded {
    pub picture: bool,
    /// The picture shows (or will show) errors until the next key frame.
    pub damaged: bool,
}

/// The decoder's last output; its memory belongs to OpenH264.
struct Planes {
    planes: [*mut c_uchar; 3],
    size: (usize, usize),
    stride: (usize, usize),
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        // SAFETY: valid decoder, released once.
        unsafe {
            ((**self.decoder).uninitialize)(self.decoder);
            (self.destroy)(self.decoder);
        }
    }
}

/// BT.601 limited-range I420 to RGBA, cropped to `display`.
pub fn i420_to_rgba(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    y_stride: usize,
    uv_stride: usize,
    frame: (u32, u32),
    display: (u32, u32),
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let width = display.0.min(frame.0) as usize;
    let height = display.1.min(frame.1) as usize;
    if width == 0 || height == 0 || y_stride < width || uv_stride < width.div_ceil(2) {
        return None;
    }
    let rows_ok = (0..height).all(|row| {
        y_plane.len() >= row * y_stride + width
            && u_plane.len() >= (row / 2) * uv_stride + width.div_ceil(2)
            && v_plane.len() >= (row / 2) * uv_stride + width.div_ceil(2)
    });
    if !rows_ok {
        return None;
    }
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width as u32, height as u32);
    let pixels = out.make_mut_bytes();
    for (row, out_row) in pixels.chunks_exact_mut(width * 4).enumerate() {
        lumacast_pixels::i420_row_to_rgba(
            &y_plane[row * y_stride..row * y_stride + width],
            &u_plane[(row / 2) * uv_stride..],
            &v_plane[(row / 2) * uv_stride..],
            out_row,
        );
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i420_crops_to_display() {
        // 4x2 display inside a 4x4 frame: Y=235 (white), neutral chroma.
        let y = vec![235u8; 4 * 4];
        let uv = vec![128u8; 2 * 2];
        let rgba = i420_to_rgba(&y, &uv, &uv, 4, 2, (4, 4), (4, 2)).unwrap();
        assert_eq!((rgba.width(), rgba.height()), (4, 2));
        assert!(rgba.as_slice().iter().all(|p| p.r == 255 && p.g == 255 && p.b == 255));
    }

    #[test]
    fn i420_covers_every_row() {
        // 6x7 picture: odd sizes too.
        let y = vec![235u8; 6 * 7];
        let uv = vec![128u8; 3 * 4];
        let rgba = i420_to_rgba(&y, &uv, &uv, 6, 3, (6, 7), (6, 7)).unwrap();
        assert!(rgba.as_slice().iter().all(|p| p.r == 255 && p.a == 255));
    }

    #[cfg(windows)]
    #[test]
    fn chunked_bodies_are_joined() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
    }
}
