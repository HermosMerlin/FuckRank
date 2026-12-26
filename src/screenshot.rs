//! 主屏截图与内存 PNG 编码。
//!
//! 全程在内存中完成，不写入任何临时文件。

use std::ffi::c_void;
use std::io::Cursor;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// 启用每监视器 DPI 感知 v2，避免高分屏缩放导致截屏不全。
///
/// 若进程已通过 manifest 或更早调用设置过 DPI 感知，系统会返回失败（属正常情况），
/// 这里仅记录 warn 日志不阻断启动。
pub fn enable_dpi_awareness() {
    let result =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if let Err(e) = result {
        log::warn!("Failed to set DPI awareness ({:?})", e.code());
    }
}

/// RAII 释放 GDI 资源，确保任意错误路径均不泄漏句柄。
struct CaptureGuard {
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() && !self.mem_dc.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            // 即使恢复原对象失败，删除内存 DC 后也可释放位图。
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap);
            }
            if !self.screen_dc.is_invalid() {
                let _ = ReleaseDC(HWND::default(), self.screen_dc);
            }
        }
    }
}

/// 截取主显示器画面并在内存中编码为 PNG 字节。
pub fn capture_primary_png() -> Result<Vec<u8>, String> {
    // 虚拟桌面的原点位于主屏。按当前 DPI 上下文一次取得完整屏幕矩形。
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err("获取主屏显示区域失败".into());
    }
    let rect = info.rcMonitor;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return Err(format!("获取主屏分辨率无效: {width}x{height}"));
    }

    let w_u32 = width as u32;
    let h_u32 = height as u32;
    let buf_len = (w_u32 as usize)
        .checked_mul(h_u32 as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("截屏缓冲区尺寸溢出: {width}x{height}"))?;

    let screen_dc = unsafe { GetDC(HWND::default()) };
    if screen_dc.is_invalid() {
        return Err("GetDC 失败".to_string());
    }
    let mut guard = CaptureGuard {
        screen_dc,
        mem_dc: HDC::default(),
        bitmap: HBITMAP::default(),
        old_obj: HGDIOBJ::default(),
    };

    let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
    if mem_dc.is_invalid() {
        return Err("CreateCompatibleDC 失败".to_string());
    }
    guard.mem_dc = mem_dc;

    let bitmap = unsafe { CreateCompatibleBitmap(screen_dc, width, height) };
    if bitmap.is_invalid() {
        return Err("CreateCompatibleBitmap 失败".to_string());
    }
    guard.bitmap = bitmap;

    let old_obj = unsafe { SelectObject(mem_dc, bitmap) };
    if old_obj.is_invalid() {
        return Err("SelectObject 失败".to_string());
    }
    guard.old_obj = old_obj;

    unsafe {
        BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            screen_dc,
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .map_err(|e| format!("BitBlt 截屏失败: {e}"))?;

    // GetDIBits 要求位图未选入任何设备上下文。
    let selected = unsafe { SelectObject(mem_dc, old_obj) };
    if selected.is_invalid() {
        return Err("恢复内存 DC 原对象失败".to_string());
    }
    guard.old_obj = HGDIOBJ::default();

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // 负高度表示自上而下的扫描行顺序，直接匹配 PNG。
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; buf_len];
    let copied = unsafe {
        GetDIBits(
            mem_dc,
            bitmap,
            0,
            h_u32,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if copied == 0 || copied != height {
        return Err(format!(
            "GetDIBits 读取像素失败: 返回 {copied}，预期 {height}"
        ));
    }

    drop(guard);

    let rgb = bgra_to_rgb(&bgra);
    let png_bytes = encode_png(w_u32, h_u32, &rgb)?;
    log::info!(
        "Captured primary display ({}x{}, {} PNG bytes)",
        w_u32,
        h_u32,
        png_bytes.len()
    );
    Ok(png_bytes)
}

/// 将 BGRA 像素缓冲区转为 RGB（丢弃 GDI 不可靠的 alpha 通道）。
pub fn bgra_to_rgb(bgra: &[u8]) -> Vec<u8> {
    let pixels = bgra.len() / 4;
    let mut rgb = Vec::with_capacity(pixels * 3);
    for chunk in bgra.as_chunks::<4>().0 {
        rgb.push(chunk[2]); // R
        rgb.push(chunk[1]); // G
        rgb.push(chunk[0]); // B
    }
    rgb
}

/// 将 RGB8 像素数据在内存中编码为 PNG。
pub fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!("PNG 尺寸无效: {width}x{height}"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| format!("PNG 尺寸溢出: {width}x{height}"))?;
    if rgb.len() != expected {
        return Err(format!(
            "RGB 缓冲区长度不匹配: 实际 {}，预期 {expected}",
            rgb.len()
        ));
    }

    let mut out = Vec::new();
    {
        let cursor = Cursor::new(&mut out);
        let mut encoder = png::Encoder::new(cursor, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("写入 PNG 头失败: {e}"))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| format!("编码 PNG 像素失败: {e}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_rgb_swaps_channels_and_drops_alpha() {
        let bgra = vec![0x11, 0x22, 0x33, 0x00, 0xAA, 0xBB, 0xCC, 0xFF];
        assert_eq!(bgra_to_rgb(&bgra), vec![0x33, 0x22, 0x11, 0xCC, 0xBB, 0xAA]);
    }

    #[test]
    fn encode_png_round_trips_pixels() {
        let rgb = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let encoded = encode_png(2, 2, &rgb).expect("应成功编码 2x2 PNG");
        assert!(encoded.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoder = png::Decoder::new(Cursor::new(encoded));
        let mut reader = decoder.read_info().expect("应成功读取 PNG 信息");
        let mut decoded = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut decoded).expect("应成功解码 PNG");
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert_eq!(&decoded[..info.buffer_size()], rgb.as_slice());
    }

    #[test]
    fn encode_png_rejects_mismatched_buffer_len() {
        let err = encode_png(2, 2, &[0u8; 3]).unwrap_err();
        assert!(err.contains("长度不匹配"), "err={err}");
        let err_zero = encode_png(0, 2, &[]).unwrap_err();
        assert!(err_zero.contains("尺寸无效"), "err={err_zero}");
    }

    #[test]
    #[ignore = "需要真实 Windows 桌面环境"]
    fn capture_primary_screen_smoke() {
        enable_dpi_awareness();
        let data = capture_primary_png().expect("主屏截图应成功");
        assert!(data.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
