//! Cameras through DirectShow. The OBS Virtual Camera is a DirectShow filter: apps that read
//! cameras through Media Foundation (the Windows Camera app, and so Rust's usual camera crates)
//! often do not see it, while DirectShow apps (OBS itself, Zoom, Discord, OpenCV) do.
//!
//! The graph is camera -> Sample Grabber -> Null Renderer, with a callback that receives every
//! frame. Uncompressed pictures (NV12, I420, YUY2, RGB) are taken as the camera sends them and
//! converted here; compressed ones are decoded by DirectShow to RGB24.

use std::ffi::c_void;
use std::sync::mpsc::SyncSender;
use std::sync::Mutex;

use windows::core::{implement, interface, IUnknown, IUnknown_Vtbl, Interface, BOOL, BSTR, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::DirectShow::{IAMStreamConfig, IBaseFilter, ICaptureGraphBuilder2, ICreateDevEnum, IGraphBuilder, IMediaControl, IMediaFilter};
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, CLSID_SystemDeviceEnum, CLSID_VideoInputDeviceCategory, FORMAT_VideoInfo,
    MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32, MEDIATYPE_Video, PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IEnumMoniker, IMoniker, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

use crate::capture::Frame;

const CLSID_SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

// qedit.h, which the windows crate's metadata leaves out
#[interface("0579154A-2B53-4994-B0D0-E773148EFF85")]
unsafe trait ISampleGrabberCB: IUnknown {
    fn SampleCB(&self, time: f64, sample: *mut c_void) -> HRESULT;
    fn BufferCB(&self, time: f64, buf: *mut u8, len: i32) -> HRESULT;
}

#[interface("6B652FFF-11FE-4fce-92AD-0266B5D7C78F")]
unsafe trait ISampleGrabber: IUnknown {
    fn SetOneShot(&self, one_shot: BOOL) -> HRESULT;
    fn SetMediaType(&self, mt: *const AM_MEDIA_TYPE) -> HRESULT;
    fn GetConnectedMediaType(&self, mt: *mut AM_MEDIA_TYPE) -> HRESULT;
    fn SetBufferSamples(&self, buffer: BOOL) -> HRESULT;
    fn GetCurrentBuffer(&self, size: *mut i32, buf: *mut i32) -> HRESULT;
    fn GetCurrentSample(&self, sample: *mut *mut c_void) -> HRESULT;
    fn SetCallback(&self, cb: *mut c_void, which: i32) -> HRESULT;
}

fn com() {
    // a thread may already be in a COM apartment (the GUI thread); either way is fine here
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Join COM's multithreaded apartment on this thread (keeps it alive while the thread lives).
pub fn init() {
    com();
}

fn devices() -> windows::core::Result<Vec<IMoniker>> {
    com();
    unsafe {
        let de: ICreateDevEnum = CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)?;
        let mut en: Option<IEnumMoniker> = None;
        de.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut en, 0)?;
        let mut out = Vec::new();
        let Some(en) = en else { return Ok(out) }; // S_FALSE: no cameras
        loop {
            let mut m = [None];
            let mut got = 0u32;
            if en.Next(&mut m, Some(&mut got)) != S_OK || got == 0 {
                break;
            }
            if let Some(m) = m[0].take() {
                out.push(m);
            }
        }
        Ok(out)
    }
}

fn friendly_name(m: &IMoniker) -> String {
    unsafe {
        let Ok(bag) = m.BindToStorage::<_, _, IPropertyBag>(None, None) else { return "?".into() };
        let mut v = VARIANT::default();
        if bag.Read(windows::core::w!("FriendlyName"), &mut v, None).is_err() {
            return "?".into();
        }
        BSTR::try_from(&v).map(|b| b.to_string()).unwrap_or_else(|_| "?".into())
    }
}

/// The names of the cameras DirectShow lists, in its order.
pub fn list() -> Vec<String> {
    devices().map(|d| d.iter().map(friendly_name).collect()).unwrap_or_default()
}

unsafe fn free_mt(mt: *mut AM_MEDIA_TYPE) {
    unsafe {
        let m = &mut *mt;
        if m.cbFormat != 0 && !m.pbFormat.is_null() {
            CoTaskMemFree(Some(m.pbFormat as *const c_void));
        }
        m.pbFormat = std::ptr::null_mut();
        m.cbFormat = 0;
        if let Some(u) = m.pUnk.take() {
            drop(u);
        }
    }
}

/// The camera's format closest to `want_lines` tall at 30 fps or more; set before connecting.
fn choose_format(cfg: &IAMStreamConfig, want_lines: i32) {
    unsafe {
        let (mut n, mut size) = (0i32, 0i32);
        if cfg.GetNumberOfCapabilities(&mut n, &mut size).is_err() {
            return;
        }
        let mut caps = vec![0u8; size.max(0) as usize + 64];
        let mut best: Option<(i64, *mut AM_MEDIA_TYPE)> = None;
        for i in 0..n {
            let mut mt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
            if cfg.GetStreamCaps(i, &mut mt, caps.as_mut_ptr()).is_err() || mt.is_null() {
                continue;
            }
            let m = &*mt;
            let mut keep = false;
            if m.formattype == FORMAT_VideoInfo && m.cbFormat as usize >= std::mem::size_of::<VIDEOINFOHEADER>() {
                let vih = &*(m.pbFormat as *const VIDEOINFOHEADER);
                let h = vih.bmiHeader.biHeight.abs();
                let fps = if vih.AvgTimePerFrame > 0 { 1e7 / vih.AvgTimePerFrame as f64 } else { 30.0 };
                let score = if fps >= 29.0 { 0 } else { 1_000_000 } + (h - want_lines).abs() as i64;
                if best.as_ref().is_none_or(|(s, _)| score < *s) {
                    if let Some((_, old)) = best.take() {
                        free_mt(old);
                        CoTaskMemFree(Some(old as *const c_void));
                    }
                    best = Some((score, mt));
                    keep = true;
                }
            }
            if !keep {
                free_mt(mt);
                CoTaskMemFree(Some(mt as *const c_void));
            }
        }
        if let Some((_, mt)) = best {
            let _ = cfg.SetFormat(mt);
            free_mt(mt);
            CoTaskMemFree(Some(mt as *const c_void));
        }
    }
}


const fn fourcc(c: u32) -> GUID {
    GUID::from_values(c, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71])
}
const SUB_NV12: GUID = fourcc(0x3231_564E);
const SUB_I420: GUID = fourcc(0x3032_3449);
const SUB_IYUV: GUID = fourcc(0x5655_5949);
const SUB_YUY2: GUID = fourcc(0x3259_5559);

/// The pixel layouts converted here; anything else (MJPEG and the like) is decoded by DirectShow
/// to RGB24.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Pix {
    Rgb24,
    Rgb32,
    Nv12,
    I420,
    Yuy2,
}

impl Pix {
    fn of(sub: &GUID) -> Option<Pix> {
        match *sub {
            s if s == MEDIASUBTYPE_RGB24 => Some(Pix::Rgb24),
            s if s == MEDIASUBTYPE_RGB32 => Some(Pix::Rgb32),
            s if s == SUB_NV12 => Some(Pix::Nv12),
            s if s == SUB_I420 || s == SUB_IYUV => Some(Pix::I420),
            s if s == SUB_YUY2 => Some(Pix::Yuy2),
            _ => None,
        }
    }
    /// Bytes in one frame.
    fn size(self, w: usize, h: usize) -> usize {
        match self {
            Pix::Rgb24 => ((w * 3 + 3) & !3) * h,
            Pix::Rgb32 => w * 4 * h,
            Pix::Nv12 | Pix::I420 => w * h + 2 * (w.div_ceil(2) * h.div_ceil(2)),
            Pix::Yuy2 => w.div_ceil(2) * 4 * h,
        }
    }
}

/// Limited-range YUV to RGB, in 8.8 fixed point: BT.709 for HD pictures, BT.601 for smaller.
struct Yuv {
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Yuv {
    fn for_height(h: usize) -> Yuv {
        if h >= 720 { Yuv { rv: 459, gu: 55, gv: 136, bu: 541 } } else { Yuv { rv: 409, gu: 100, gv: 208, bu: 516 } }
    }
    #[inline]
    fn px(&self, y: u8, u: u8, v: u8, d: &mut [u8]) {
        let c = 298 * (y as i32 - 16);
        let (u, v) = (u as i32 - 128, v as i32 - 128);
        d[0] = ((c + self.rv * v + 128) >> 8).clamp(0, 255) as u8;
        d[1] = ((c - self.gu * u - self.gv * v + 128) >> 8).clamp(0, 255) as u8;
        d[2] = ((c + self.bu * u + 128) >> 8).clamp(0, 255) as u8;
    }
}

/// One frame in the camera's layout to top-down RGB.
fn to_rgb(pix: Pix, w: usize, h: usize, bottom_up: bool, src: &[u8]) -> Vec<u8> {
    let mut rgb = vec![0u8; w * h * 3];
    let yuv = Yuv::for_height(h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    for y in 0..h {
        let d = &mut rgb[y * w * 3..(y + 1) * w * 3];
        match pix {
            Pix::Rgb24 | Pix::Rgb32 => {
                let bpp = if pix == Pix::Rgb24 { 3 } else { 4 };
                let stride = (w * bpp + 3) & !3;
                let sy = if bottom_up { h - 1 - y } else { y };
                let s = &src[sy * stride..sy * stride + w * bpp];
                for x in 0..w {
                    // BGR(A) -> RGB
                    d[x * 3] = s[x * bpp + 2];
                    d[x * 3 + 1] = s[x * bpp + 1];
                    d[x * 3 + 2] = s[x * bpp];
                }
            }
            Pix::Nv12 => {
                let row = &src[y * w..(y + 1) * w];
                let uv = &src[w * h + (y / 2) * cw * 2..];
                for x in 0..w {
                    yuv.px(row[x], uv[(x / 2) * 2], uv[(x / 2) * 2 + 1], &mut d[x * 3..x * 3 + 3]);
                }
            }
            Pix::I420 => {
                let row = &src[y * w..(y + 1) * w];
                let u = &src[w * h + (y / 2) * cw..];
                let v = &src[w * h + cw * ch + (y / 2) * cw..];
                for x in 0..w {
                    yuv.px(row[x], u[x / 2], v[x / 2], &mut d[x * 3..x * 3 + 3]);
                }
            }
            Pix::Yuy2 => {
                let row = &src[y * cw * 4..(y + 1) * cw * 4];
                for x in 0..w {
                    let p = &row[(x / 2) * 4..(x / 2) * 4 + 4];
                    yuv.px(p[(x & 1) * 2], p[1], p[3], &mut d[x * 3..x * 3 + 3]);
                }
            }
        }
    }
    rgb
}

#[implement(ISampleGrabberCB)]
struct Callback {
    pix: Pix,
    w: usize,
    h: usize,
    bottom_up: bool,
    tx: Mutex<SyncSender<Frame>>,
}

impl ISampleGrabberCB_Impl for Callback_Impl {
    unsafe fn SampleCB(&self, _time: f64, _sample: *mut c_void) -> HRESULT {
        S_OK
    }
    unsafe fn BufferCB(&self, _time: f64, buf: *mut u8, len: i32) -> HRESULT {
        let (w, h) = (self.w, self.h);
        let need = self.pix.size(w, h);
        if buf.is_null() || (len.max(0) as usize) < need {
            return S_OK;
        }
        let src = unsafe { std::slice::from_raw_parts(buf, need) };
        let rgb = to_rgb(self.pix, w, h, self.bottom_up, src);
        // a full queue means the reader is behind: drop this frame (the detector copes)
        let _ = self.tx.lock().unwrap().try_send(Frame::from_rgb(w, h, rgb));
        S_OK
    }
}

fn e(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |err| format!("{what}: {err}")
}

/// A running camera graph; frames go to the channel until it is dropped.
pub struct Camera {
    control: IMediaControl,
    _graph: IGraphBuilder,
    _cb: ISampleGrabberCB,
    pub w: usize,
    pub h: usize,
    pub fps: f64,
}

// COM objects of the multithreaded apartment may be used from any thread
unsafe impl Send for Camera {}

/// A connected (not yet running) graph: camera -> Sample Grabber -> Null Renderer.
struct Built {
    graph: IGraphBuilder,
    grab: ISampleGrabber,
    pix: Option<Pix>,
    w: usize,
    h: usize,
    bottom_up: bool,
    fps: f64,
}

/// Connect the camera to a grabber that takes `subtype` (None: whatever the camera sends).
unsafe fn build(m: &IMoniker, want_lines: i32, subtype: Option<GUID>) -> Result<Built, String> {
    unsafe {
        let src: IBaseFilter = m.BindToObject(None, None).map_err(e("opening the camera"))?;
        let graph: IGraphBuilder = CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER).map_err(e("filter graph"))?;
        let builder: ICaptureGraphBuilder2 = CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER).map_err(e("capture graph"))?;
        builder.SetFiltergraph(&graph).map_err(e("capture graph"))?;
        graph.AddFilter(&src, PCWSTR(windows::core::w!("camera").as_ptr())).map_err(e("adding the camera"))?;
        let mut p: *mut c_void = std::ptr::null_mut();
        if builder.FindInterface(Some(&PIN_CATEGORY_CAPTURE), Some(&MEDIATYPE_Video), &src, &IAMStreamConfig::IID, &mut p).is_ok() && !p.is_null() {
            let cfg = IAMStreamConfig::from_raw(p);
            choose_format(&cfg, want_lines);
        }

        let grab_f: IBaseFilter = CoCreateInstance(&CLSID_SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER).map_err(e("Sample Grabber (qedit.dll)"))?;
        let grab: ISampleGrabber = grab_f.cast().map_err(e("Sample Grabber"))?;
        let mut mt = AM_MEDIA_TYPE { majortype: MEDIATYPE_Video, subtype: subtype.unwrap_or_default(), ..Default::default() };
        grab.SetMediaType(&mt).ok().map_err(e("Sample Grabber format"))?;
        graph.AddFilter(&grab_f, PCWSTR(windows::core::w!("grabber").as_ptr())).map_err(e("adding the grabber"))?;
        let null: IBaseFilter = CoCreateInstance(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER).map_err(e("Null Renderer"))?;
        graph.AddFilter(&null, PCWSTR(windows::core::w!("null").as_ptr())).map_err(e("adding the renderer"))?;
        builder
            .RenderStream(Some(&PIN_CATEGORY_CAPTURE), &MEDIATYPE_Video, &src, &grab_f, &null)
            .map_err(e("connecting the camera (is another program using it?)"))?;

        grab.GetConnectedMediaType(&mut mt).ok().map_err(e("reading the format"))?;
        if mt.formattype != FORMAT_VideoInfo || mt.pbFormat.is_null() {
            free_mt(&mut mt);
            return Err("the camera's format is not a plain video format".into());
        }
        let vih = &*(mt.pbFormat as *const VIDEOINFOHEADER);
        let w = vih.bmiHeader.biWidth.unsigned_abs() as usize;
        let h = vih.bmiHeader.biHeight.unsigned_abs() as usize;
        // RGB with a positive height is stored bottom row first; YUV is always top-down
        let bottom_up = vih.bmiHeader.biHeight > 0;
        let fps = if vih.AvgTimePerFrame > 0 { 1e7 / vih.AvgTimePerFrame as f64 } else { 30.0 };
        let pix = Pix::of(&mt.subtype);
        free_mt(&mut mt);
        Ok(Built { graph, grab, pix, w, h, bottom_up, fps })
    }
}

impl Camera {
    /// Open the camera named `name` (the first with that name), aiming for about `want_lines`.
    ///
    /// The grabber takes the camera's own picture when it is uncompressed (NV12, I420, YUY2, RGB)
    /// and converts it here. Asking DirectShow for RGB24 instead puts the AVI Decompressor in
    /// between, which connects but passes on no frames from the OBS Virtual Camera's NV12.
    /// Compressed pictures (MJPEG) are still decoded by DirectShow to RGB24.
    pub fn open(name: &str, want_lines: i32, tx: SyncSender<Frame>) -> Result<Camera, String> {
        let devs = devices().map_err(e("listing cameras"))?;
        let m = devs.iter().find(|m| friendly_name(m) == name).ok_or_else(|| format!("no camera named {name:?}"))?;
        unsafe {
            let b = match build(m, want_lines, None) {
                Ok(b) if b.pix.is_some() => b,
                Ok(b) => {
                    drop(b);
                    build(m, want_lines, Some(MEDIASUBTYPE_RGB24))?
                }
                Err(_) => build(m, want_lines, Some(MEDIASUBTYPE_RGB24))?,
            };
            let Built { graph, grab, pix, w, h, bottom_up, fps } = b;
            let pix = pix.unwrap_or(Pix::Rgb24);
            let bottom_up = bottom_up && matches!(pix, Pix::Rgb24 | Pix::Rgb32);

            let cb: ISampleGrabberCB = Callback { pix, w, h, bottom_up, tx: Mutex::new(tx) }.into();
            grab.SetBufferSamples(BOOL(0)).ok().map_err(e("grabber"))?;
            grab.SetOneShot(BOOL(0)).ok().map_err(e("grabber"))?;
            grab.SetCallback(cb.as_raw(), 1).ok().map_err(e("grabber callback"))?;
            // No reference clock: the Null Renderer then passes each frame on as it arrives
            // instead of holding it until its timestamp (less delay; OpenCV does the same).
            let mf: IMediaFilter = graph.cast().map_err(e("media filter"))?;
            mf.SetSyncSource(None).map_err(e("clearing the graph clock"))?;
            let control: IMediaControl = graph.cast().map_err(e("media control"))?;
            control.Run().map_err(e("starting the camera"))?;
            Ok(Camera { control, _graph: graph, _cb: cb, w, h, fps })
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.control.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv_formats_agree() {
        // a 4x2 picture: white, black, mid grey, and a red-ish pixel pair
        let (w, h) = (4, 2);
        let ys = [235u8, 16, 126, 81, 235, 16, 126, 81];
        let (u, v) = ([128u8, 90], [128u8, 240]);
        let mut nv12 = ys.to_vec();
        nv12.extend([u[0], v[0], u[1], v[1]]);
        let mut i420 = ys.to_vec();
        i420.extend([u[0], u[1], v[0], v[1]]);
        let mut yuy2 = Vec::new();
        for row in 0..2 {
            for c in 0..2 {
                yuy2.extend([ys[row * 4 + c * 2], u[c], ys[row * 4 + c * 2 + 1], v[c]]);
            }
        }
        let a = to_rgb(Pix::Nv12, w, h, false, &nv12);
        assert_eq!(a, to_rgb(Pix::I420, w, h, false, &i420));
        assert_eq!(a, to_rgb(Pix::Yuy2, w, h, false, &yuy2));
        assert_eq!(&a[0..6], &[255, 255, 255, 0, 0, 0]);
        assert!(a[6] > 200 && a[7] < 60 && a[8] < 60, "{:?}", &a[6..9]);
        assert_eq!(Pix::Nv12.size(1280, 720), 1_382_400);
    }
}
