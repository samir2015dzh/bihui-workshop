//! 取图：剪贴板里的图片、整个屏幕的截图、摄像头拍照。
//!
//! 都只在本机内存里，不存盘、不上传。自动测试设环境变量 `BH_FAKE_CAPTURE` 走假设备，
//! 不碰真屏幕和真摄像头：`1` 正常出假画面，`none` 没有摄像头，`denied` 权限被拒，`busy` 被占用，填图片路径就一直给这张图（练习点哪写哪用）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 一张 RGBA 图。
#[derive(Clone)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

fn fake() -> Option<String> {
    std::env::var("BH_FAKE_CAPTURE")
        .ok()
        .filter(|v| !v.is_empty())
}

/// 假画面：浅灰纸上一个斜放的白框和几道黑线，`t` 让它每帧动一点。
pub fn fake_frame(w: u32, h: u32, t: u32) -> Frame {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    let s = (t % 40) as f32;
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let inside = (fx - 0.5).abs() < 0.32 && (fy - 0.5 + (fx - 0.5) * 0.1).abs() < 0.36;
            let line = inside
                && ((y as f32 + s) as u32 % 37 < 3 || (x as f32 - fy * 30.0) as u32 % 61 < 2);
            let v = if line {
                30
            } else if inside {
                245
            } else {
                120
            };
            rgba.extend_from_slice(&[v, v, (v as u16 * 9 / 10) as u8, 255]);
        }
    }
    Frame { w, h, rgba }
}

/// 剪贴板里的图片。
pub fn clipboard_image() -> Result<Frame, String> {
    const EMPTY: &str = "剪贴板里没有图片。可以先用截图工具截一张，或在别的程序里复制图片。";
    if fake().is_some() {
        return Ok(fake_frame(800, 600, 3));
    }
    #[cfg(windows)]
    {
        let bmp: Vec<u8> = clipboard_win::get_clipboard(clipboard_win::formats::Bitmap)
            .map_err(|_| EMPTY.to_string())?;
        let img = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
            .map_err(|_| EMPTY.to_string())?
            .to_rgba8();
        Ok(Frame {
            w: img.width(),
            h: img.height(),
            rgba: img.into_raw(),
        })
    }
    #[cfg(not(windows))]
    Err(EMPTY.into())
}

/// 整个屏幕（多块屏幕拼在一起）的截图。
pub fn screen() -> Result<Frame, String> {
    if fake().is_some() {
        return Ok(fake_frame(1600, 900, 0));
    }
    #[cfg(windows)]
    {
        win::screen()
    }
    #[cfg(not(windows))]
    Err("这个系统还不支持截屏".into())
}

/// 摄像头的名字。
pub fn cameras() -> Result<Vec<String>, String> {
    match fake().as_deref() {
        Some("none") => return Ok(Vec::new()),
        Some(_) => return Ok(vec!["测试摄像头".into()]),
        None => {}
    }
    #[cfg(windows)]
    {
        win::cameras()
    }
    #[cfg(not(windows))]
    Ok(Vec::new())
}

pub const NO_CAMERA: &str = "没有找到摄像头。请插上摄像头，或改用「选择文件」「粘贴图片」。";
pub const DENIED: &str = "摄像头权限被拒绝。请到 Windows「设置 → 隐私和安全性 → 摄像头」，打开「摄像头访问」和「允许桌面应用访问摄像头」，再点一次。";
pub const LOST: &str = "摄像头断开了，没有新画面。请检查连线，重新打开再拍。";
pub const BUSY: &str = "摄像头正被别的程序使用（比如视频会议）。请先关掉那个程序再试。";

/// 开着的摄像头：后台线程一直取画面，界面要的时候拿最新一帧。丢掉就关。
pub struct Camera {
    rx: Receiver<Result<Frame, String>>,
    stop: Arc<AtomicBool>,
    last: Option<Frame>,
    /// 后台取画面的线程。关摄像头时等它一小会儿，让它把设备真正放掉，
    /// 不然马上再开同一个摄像头会报「正被别的程序使用」。
    worker: Option<JoinHandle<()>>,
}

/// 假摄像头的后台线程：一直给画面，叫停或界面那头不要了（通道断了）就退出。
fn fake_worker(tx: SyncSender<Result<Frame, String>>, stop: Arc<AtomicBool>, still: Option<Frame>) {
    let mut t = 0;
    while !stop.load(Ordering::Relaxed) {
        let f = still.clone().unwrap_or_else(|| fake_frame(640, 480, t));
        // 满了就丢这一帧；断了说明 Camera 已经没了，线程也该走了
        if let Err(TrySendError::Disconnected(_)) = tx.try_send(Ok(f)) {
            break;
        }
        t += 1;
        std::thread::sleep(Duration::from_millis(66));
    }
}

/// 等后台线程退出，最多等 `ms` 毫秒：卡在系统调用里的线程不能让界面一直跟着卡，
/// 超时就不等了（标志已经设好，它出来后自己会走）。
fn join_briefly(worker: Option<JoinHandle<()>>, ms: u64) {
    let Some(h) = worker else { return };
    let end = Instant::now() + Duration::from_millis(ms);
    while !h.is_finished() {
        if Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = h.join();
}

impl Camera {
    /// 打开第 `index` 个摄像头，等到第一帧或者出错（最多 8 秒）。
    pub fn start(index: usize) -> Result<Camera, String> {
        let (tx, rx) = sync_channel::<Result<Frame, String>>(2);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = match fake() {
            Some(f) if f == "none" => return Err(NO_CAMERA.into()),
            Some(f) if f == "denied" => return Err(DENIED.into()),
            Some(f) if f == "busy" => return Err(BUSY.into()),
            Some(f) => {
                // 假摄像头也可以是一张图（`BH_FAKE_CAPTURE=图片路径`），一直给同一帧
                let still = image::open(&f).ok().map(|i| {
                    let i = i.to_rgba8();
                    Frame { w: i.width(), h: i.height(), rgba: i.into_raw() }
                });
                std::thread::spawn(move || fake_worker(tx, flag, still))
            }
            None => {
                #[cfg(windows)]
                {
                    std::thread::spawn(move || win::camera_loop(index, tx, flag))
                }
                #[cfg(not(windows))]
                {
                    let _ = (index, tx, flag);
                    return Err(NO_CAMERA.into());
                }
            }
        };
        let first = match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(f)) => f,
            got => {
                // 等不到第一帧或者出错：叫后台线程停下、放掉设备。以前这里直接返回，
                // 线程还在后台一直转，摄像头一直被占着，再点也打不开
                stop.store(true, Ordering::Relaxed);
                drop(rx);
                join_briefly(Some(worker), 300);
                return Err(match got {
                    Ok(Err(e)) => e,
                    _ => "摄像头一直没有画面，请换一个摄像头或重新插拔再试。".to_string(),
                });
            }
        };
        Ok(Camera {
            rx,
            stop,
            last: Some(first),
            worker: Some(worker),
        })
    }

    /// 最新的一帧。取画面的线程不在了（断流、设备被拔）就报错，不拿旧画面当现在的。
    pub fn latest(&mut self) -> Result<Option<Frame>, String> {
        let mut got = None;
        loop {
            match self.rx.try_recv() {
                Ok(Ok(f)) => got = Some(f),
                Ok(Err(e)) => {
                    self.last = None;
                    return Err(e);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.last = None;
                    return Err(LOST.into());
                }
            }
        }
        if let Some(f) = got {
            self.last = Some(f.clone());
            return Ok(Some(f));
        }
        Ok(None)
    }

    /// 拍一张：就是现在这一帧。摄像头已经断了就没有。
    pub fn snap(&mut self) -> Option<Frame> {
        let _ = self.latest();
        self.last.clone()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // 读一帧最多几十毫秒，等它把设备关掉再返回，马上重开才不会撞上「被占用」
        join_briefly(self.worker.take(), 500);
    }
}

/// 一帧画面按「首行偏移 + 行距」去读，`h` 行、每行 `w` 个像素（4 字节）是不是都落在
/// 长 `len` 字节的缓冲区里。摄像头中途换分辨率、驱动给的缓冲区短了时，按旧尺寸硬读会读出界。
pub fn rows_fit(first_row: isize, pitch: isize, w: usize, h: usize, len: usize) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let row = w * 4;
    // 行距比一行还短，两行会叠在一起，肯定不是这个尺寸的画面
    if pitch.unsigned_abs() < row {
        return false;
    }
    let Some(last) = pitch
        .checked_mul(h as isize - 1)
        .and_then(|d| first_row.checked_add(d))
    else {
        return false;
    };
    let (lo, hi) = (first_row.min(last), first_row.max(last));
    lo >= 0 && (hi as usize).checked_add(row).is_some_and(|end| end <= len)
}

#[cfg(windows)]
mod win {
    use super::{rows_fit, Frame, BUSY, DENIED, LOST, NO_CAMERA};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{SyncSender, TrySendError};
    use std::sync::Arc;
    use std::time::Duration;
    use windows::core::{Interface, PWSTR};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    pub fn screen() -> Result<Frame, String> {
        unsafe {
            let (x, y) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            let (w, h) = (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            if w <= 0 || h <= 0 {
                return Err("取不到屏幕大小".into());
            }
            let sdc = GetDC(None);
            let mdc = CreateCompatibleDC(Some(sdc));
            let bmp = CreateCompatibleBitmap(sdc, w, h);
            let old = SelectObject(mdc, bmp.into());
            let r = BitBlt(mdc, 0, 0, w, h, Some(sdc), x, y, SRCCOPY | CAPTUREBLT);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    // 负数表示从上往下
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w * h * 4) as usize];
            let lines = GetDIBits(
                mdc,
                bmp,
                0,
                h as u32,
                Some(px.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mdc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
            ReleaseDC(None, sdc);
            r.map_err(|e| format!("截屏失败：{e}"))?;
            if lines != h {
                return Err("截屏失败".into());
            }
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            Ok(Frame {
                w: w as u32,
                h: h as u32,
                rgba: px,
            })
        }
    }

    /// 把 Media Foundation 的错误换成人话。
    fn why(e: &windows::core::Error) -> String {
        match e.code().0 as u32 {
            0x8007_0005 => DENIED.into(),
            // 设备被占用、硬件起不来
            0xC00D_3704 | 0x8007_0020 | 0xC00D_3EA3 | 0xC00D_36B4 | 0x8007_00AA => BUSY.into(),
            _ => format!("打不开摄像头：{e}"),
        }
    }

    unsafe fn devices() -> windows::core::Result<Vec<IMFActivate>> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.ok_or_else(windows::core::Error::empty)?;
            attrs.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFEnumDeviceSources(&attrs, &mut list, &mut n)?;
            let mut out = Vec::new();
            for i in 0..n as usize {
                if let Some(a) = (*list.add(i)).take() {
                    out.push(a);
                }
            }
            if !list.is_null() {
                CoTaskMemFree(Some(list as *const _));
            }
            Ok(out)
        }
    }

    struct Com;
    impl Com {
        fn new() -> Com {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
            }
            Com
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        }
    }

    pub fn cameras() -> Result<Vec<String>, String> {
        let _com = Com::new();
        unsafe {
            let list = devices().map_err(|e| why(&e))?;
            Ok(list
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let mut p = PWSTR::null();
                    let mut n = 0u32;
                    if a.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut p, &mut n)
                        .is_ok()
                        && !p.is_null()
                    {
                        let s = p.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    } else {
                        format!("摄像头 {}", i + 1)
                    }
                })
                .collect())
        }
    }

    pub fn camera_loop(index: usize, tx: SyncSender<Result<Frame, String>>, stop: Arc<AtomicBool>) {
        let _com = Com::new();
        let r = unsafe { run(index, &tx, &stop) };
        if let Err(e) = r {
            // 通道满了就等界面取走再送；叫停了或者界面那头没了就不送了，免得线程卡在这里退不出去
            let mut msg = Err(e);
            loop {
                match tx.try_send(msg) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => break,
                    Err(TrySendError::Full(m)) => {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        msg = m;
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }

    /// 打开过的设备不管从哪条路返回（包括中途出错）都要关掉，不然摄像头一直被占着。
    struct Release<'a> {
        act: &'a IMFActivate,
        source: Option<IMFMediaSource>,
    }
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            unsafe {
                if let Some(s) = &self.source {
                    let _ = s.Shutdown();
                }
                let _ = self.act.ShutdownObject();
            }
        }
    }

    /// 当前画面的宽、高、行距。
    unsafe fn format(reader: &IMFSourceReader, stream: u32) -> Result<(u32, u32, i32), String> {
        unsafe {
            let cur = reader.GetCurrentMediaType(stream).map_err(|e| why(&e))?;
            let size = cur.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| why(&e))?;
            let (w, h) = ((size >> 32) as u32, (size & 0xffff_ffff) as u32);
            if w == 0 || h == 0 || w > 16384 || h > 16384 {
                return Err(format!("摄像头给的画面大小不对（{w}×{h}）"));
            }
            let stride = cur
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s as i32)
                .or_else(|_| MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, w))
                .unwrap_or((w * 4) as i32);
            Ok((w, h, stride))
        }
    }

    unsafe fn run(
        index: usize,
        tx: &SyncSender<Result<Frame, String>>,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        unsafe {
            let list = devices().map_err(|e| why(&e))?;
            let act = list.get(index).ok_or(NO_CAMERA)?;
            // 先放好「关设备」的看守，再激活：下面任何一步出错提前返回都会关掉设备。
            // 它在 reader 之前声明，所以比 reader 晚释放
            let mut release = Release { act, source: None };
            let source: IMFMediaSource = act.ActivateObject().map_err(|e| why(&e))?;
            release.source = Some(source.clone());
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1).map_err(|e| why(&e))?;
            let attrs = attrs.ok_or("打不开摄像头")?;
            // 让系统帮忙把摄像头的格式转成 RGB32
            attrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(|e| why(&e))?;
            let reader =
                MFCreateSourceReaderFromMediaSource(&source, &attrs).map_err(|e| why(&e))?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let mt = MFCreateMediaType().map_err(|e| why(&e))?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| why(&e))?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                .map_err(|e| why(&e))?;
            reader
                .SetCurrentMediaType(stream, None, &mt)
                .map_err(|e| why(&e))?;
            let (mut w, mut h, mut stride) = format(&reader, stream)?;
            while !stop.load(Ordering::Relaxed) {
                let mut flags = 0u32;
                let mut sample: Option<IMFSample> = None;
                reader
                    .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                    .map_err(|e| why(&e))?;
                // 有的驱动拔线时不报错，只说「流结束」
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Err(LOST.into());
                }
                // 摄像头中途换了分辨率（有的驱动开流后会自己改），按新尺寸读
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    (w, h, stride) = format(&reader, stream)?;
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer().map_err(|e| why(&e))?;
                let (wu, hu) = (w as usize, h as usize);
                let mut rgba = vec![0u8; wu * hu * 4];
                // 缓冲区装不下这么大的画面就丢掉这一帧，不按旧尺寸硬读
                let ok = if let Ok(b2) = buf.cast::<IMF2DBuffer2>() {
                    let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
                    let (mut base, mut len) = (std::ptr::null_mut(), 0u32);
                    b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut p, &mut pitch, &mut base, &mut len)
                        .map_err(|e| why(&e))?;
                    let first = (p as isize).wrapping_sub(base as isize);
                    let ok = rows_fit(first, pitch as isize, wu, hu, len as usize);
                    if ok {
                        copy(p, pitch, w, h, &mut rgba);
                    }
                    let _ = b2.Unlock2D();
                    ok
                } else {
                    let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                    buf.Lock(&mut p, None, Some(&mut len)).map_err(|e| why(&e))?;
                    // 步长为负是从下往上存的，第一行在最后
                    let first = if stride < 0 {
                        (hu as isize - 1) * -(stride as isize)
                    } else {
                        0
                    };
                    let ok = rows_fit(first, stride as isize, wu, hu, len as usize);
                    if ok {
                        copy(p.offset(first), stride, w, h, &mut rgba);
                    }
                    let _ = buf.Unlock();
                    ok
                };
                if !ok {
                    continue;
                }
                // 满了就丢这一帧；断了说明 Camera 已经没了，退出去放掉设备
                if let Err(TrySendError::Disconnected(_)) = tx.try_send(Ok(Frame { w, h, rgba })) {
                    break;
                }
            }
            drop(release);
            Ok(())
        }
    }

    /// 从第一行起按步长拷，BGRX 换成 RGBA。
    unsafe fn copy(row0: *mut u8, pitch: i32, w: u32, h: u32, out: &mut [u8]) {
        for y in 0..h as usize {
            let src = unsafe {
                std::slice::from_raw_parts(row0.offset(y as isize * pitch as isize), w as usize * 4)
            };
            let dst = &mut out[y * w as usize * 4..(y + 1) * w as usize * 4];
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d.copy_from_slice(&[s[2], s[1], s[0], 255]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_devices_cover_every_case() {
        // 测试之间共用环境变量，串在一个测试里
        std::env::set_var("BH_FAKE_CAPTURE", "1");
        let s = screen().unwrap();
        assert_eq!((s.w, s.h, s.rgba.len()), (1600, 900, 1600 * 900 * 4));
        assert_eq!(cameras().unwrap(), vec!["测试摄像头".to_string()]);
        let mut c = Camera::start(0).unwrap();
        let a = c.snap().unwrap();
        assert_eq!((a.w, a.h), (640, 480));
        std::thread::sleep(Duration::from_millis(200));
        let b = c.snap().unwrap();
        assert_ne!(a.rgba, b.rgba, "画面在动");
        drop(c);
        for (v, msg) in [("none", NO_CAMERA), ("denied", DENIED), ("busy", BUSY)] {
            std::env::set_var("BH_FAKE_CAPTURE", v);
            assert_eq!(Camera::start(0).err().as_deref(), Some(msg));
        }
        // 假摄像头给一张图
        let p = std::env::temp_dir().join(format!("bh_fake_cam_{}.png", std::process::id()));
        image::RgbaImage::from_pixel(320, 200, image::Rgba([10, 20, 30, 255])).save(&p).unwrap();
        std::env::set_var("BH_FAKE_CAPTURE", &p);
        let f = Camera::start(0).unwrap().snap().unwrap();
        assert_eq!((f.w, f.h, &f.rgba[..4]), (320, 200, &[10u8, 20, 30, 255][..]));
        let _ = std::fs::remove_file(&p);
        std::env::set_var("BH_FAKE_CAPTURE", "none");
        assert!(cameras().unwrap().is_empty());
        std::env::remove_var("BH_FAKE_CAPTURE");
    }

    #[test]
    fn fake_worker_quits_when_camera_is_gone() {
        // 没叫停，但界面那头（接收端）没了：线程也要自己退出，不能一直空转占着设备
        let (tx, rx) = sync_channel(2);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let h = std::thread::spawn(move || fake_worker(tx, flag, None));
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        drop(rx);
        let end = Instant::now() + Duration::from_secs(3);
        while !h.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(h.is_finished(), "接收端没了，线程该退出");
        assert!(!stop.load(Ordering::Relaxed));
        // 叫停也退出
        let (tx, _rx) = sync_channel(2);
        let stop = Arc::new(AtomicBool::new(true));
        let h = std::thread::spawn(move || fake_worker(tx, stop, None));
        join_briefly(Some(h), 2000);
    }

    #[test]
    fn a_dead_stream_is_reported_and_old_frames_are_not_snapped() {
        for with_reason in [true, false] {
            let (tx, rx) = sync_channel(4);
            let mut c = Camera { rx, stop: Arc::default(), last: Some(fake_frame(8, 8, 0)), worker: None };
            assert!(c.latest().unwrap().is_none(), "还没有新画面，不算断");
            tx.send(Ok(fake_frame(8, 8, 1))).unwrap();
            assert!(c.snap().is_some());
            // 流结束：驱动说了原因，或者线程直接没了
            if with_reason {
                tx.send(Err(LOST.into())).unwrap();
            }
            drop(tx);
            assert_eq!(c.latest().err().as_deref(), Some(LOST));
            assert!(c.snap().is_none(), "不能拿断开前的旧画面");
        }
    }

    #[test]
    fn frame_rows_must_fit_in_buffer() {
        // 640×480、正好装下
        assert!(rows_fit(0, 2560, 640, 480, 2560 * 480));
        // 中途换成 1280×720，缓冲区还是旧的大小：不能读
        assert!(!rows_fit(0, 5120, 1280, 720, 2560 * 480));
        // 缓冲区短了一个字节
        assert!(!rows_fit(0, 2560, 640, 480, 2560 * 480 - 1));
        // 从下往上存：第一行在最后，行距为负
        assert!(rows_fit(2560 * 479, -2560, 640, 480, 2560 * 480));
        assert!(!rows_fit(2560 * 478, -2560, 640, 480, 2560 * 480));
        // 有填充的行距、最后一行不带填充也算装得下
        assert!(rows_fit(0, 2600, 640, 2, 2600 + 2560));
        // 行距比一行短、尺寸为 0、首行在缓冲区前面
        assert!(!rows_fit(0, 100, 640, 2, 1 << 20));
        assert!(!rows_fit(0, 2560, 0, 480, 1 << 20));
        assert!(!rows_fit(-1, 2560, 640, 1, 1 << 20));
        assert!(!rows_fit(0, isize::MAX, 640, 3, usize::MAX));
    }
}
