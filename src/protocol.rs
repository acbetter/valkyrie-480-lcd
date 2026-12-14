//! Valkyrie 480x480 AIO LCD (VID_374A PID_A005, Vk-Copl-08) USB protocol codec.
//!
//! Protocol summary:
//! - Transport: WinUSB Interface 0, Bulk OUT 0x02, Bulk IN 0x81 (512B MPS)
//! - Packet header: `[cmd: u16 LE][len: u32 LE][payload: len bytes]`
//! - Response header: `[cmd | 0x8000: u16 LE][len: u32 LE][payload: len bytes]`
//! - Frame format: 480x480 BGR565 little-endian (460,800 bytes), sent in <=128KiB chunks,
//!   with ZLP after any chunk whose length is a multiple of 4KiB.

use crate::config::Rotation;

pub const VENDOR_ID: u16 = 0x374A;
pub const PRODUCT_ID: u16 = 0xA005;

pub const EP_OUT: u8 = 0x02;
pub const EP_IN: u8 = 0x81;

pub const SCREEN_WIDTH: u32 = 480;
pub const SCREEN_HEIGHT: u32 = 480;
pub const FRAME_BYTES: usize = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize) * 2; // 460,800

pub const CMD_SCREEN_INFO: u16 = 0x0001;
pub const CMD_BRIGHTNESS: u16 = 0x0002;
pub const CMD_HEARTBEAT: u16 = 0x000F;
pub const CMD_FRAME: u16 = 0x1001;
pub const CMD_HELLO: u16 = 0x1003;

pub const HELLO_MAGIC: u32 = 0x0001_2345;
pub const HEARTBEAT_MAGIC: u32 = 0x1234_5678;
pub const PIXEL_FMT_BGR565: u32 = 0x0E;

pub const CHUNK_SIZE: usize = 128 * 1024; // 131,072 bytes
pub const ZLP_ALIGN: usize = 4 * 1024; // 4,096 bytes
pub const RESPONSE_BUF_SIZE: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenInfo {
    pub pixel_format: u32,
    pub bpp: u32,
    pub stride: u32,
    pub width: u32,
    pub height: u32,
    pub unknown: u32,
    pub frame_size: u32,
}

/// Encode a command packet: `[cmd: u16 LE][len: u32 LE][payload]`
pub fn encode_request(cmd: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(6 + payload.len());
    buf.extend_from_slice(&cmd.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

/// Parse and validate a response packet for `cmd`.
pub fn decode_response(cmd: u16, raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() < 6 {
        return Err(format!("响应过短: {} bytes", raw.len()));
    }
    let resp_cmd = u16::from_le_bytes([raw[0], raw[1]]);
    let expected = cmd | 0x8000;
    if resp_cmd != expected {
        return Err(format!(
            "响应命令不匹配: 收到 0x{resp_cmd:04X}, 期望 0x{expected:04X}"
        ));
    }
    let len = u32::from_le_bytes([raw[2], raw[3], raw[4], raw[5]]) as usize;
    let body = raw
        .get(6..6 + len)
        .ok_or_else(|| format!("响应体不完整: 头部声明 {len} bytes, 实际仅有 {} bytes", raw.len() - 6))?;

    if len == 4 && body != [0, 0, 0, 0] {
        let status = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        return Err(format!("设备拒绝命令 0x{cmd:04X}: status={status}"));
    }
    Ok(body.to_vec())
}

pub fn parse_screen_info(body: &[u8]) -> Result<ScreenInfo, String> {
    if body.len() < 28 {
        return Err(format!("屏幕信息长度不足: {} bytes", body.len()));
    }
    let u32_at = |offset: usize| {
        u32::from_le_bytes([
            body[offset],
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
        ])
    };
    Ok(ScreenInfo {
        pixel_format: u32_at(0),
        bpp: u32_at(4),
        stride: u32_at(8),
        width: u32_at(12),
        height: u32_at(16),
        unknown: u32_at(20),
        frame_size: u32_at(24),
    })
}

/// Convert an upright RGB888 buffer into hardware-oriented BGR565 LE in a single pass
/// (applies physical screen rotation/flip + brightness LUT without touching the upright preview).
pub fn rgb888_to_bgr565_oriented(
    rgb: &[u8],
    width: usize,
    height: usize,
    brightness: u8,
    rot: Rotation,
    flip_h: bool,
    flip_v: bool,
    out: &mut Vec<u8>,
) {
    let pixel_count = width * height;
    out.clear();
    out.reserve(pixel_count * 2);

    let scale = brightness.min(100) as u32;
    if scale == 0 {
        out.resize(pixel_count * 2, 0);
        return;
    }

    let mut lut = [0u8; 256];
    if scale < 100 {
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = ((i as u32 * scale + 50) / 100) as u8;
        }
    } else {
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = i as u8;
        }
    }

    // Fast linear path when no rotation or flip is needed
    if rot == Rotation::Deg0 && !flip_h && !flip_v {
        if scale == 100 {
            for px in rgb.chunks_exact(3).take(pixel_count) {
                let r = (px[0] as u16) >> 3;
                let g = (px[1] as u16) >> 2;
                let b = (px[2] as u16) >> 3;
                let v = r | (g << 5) | (b << 11);
                out.extend_from_slice(&v.to_le_bytes());
            }
        } else {
            for px in rgb.chunks_exact(3).take(pixel_count) {
                let r = (lut[px[0] as usize] as u16) >> 3;
                let g = (lut[px[1] as usize] as u16) >> 2;
                let b = (lut[px[2] as usize] as u16) >> 3;
                let v = r | (g << 5) | (b << 11);
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        return;
    }

    // Single-pass hardware coordinate mapping (supports square 480x480 panels)
    for y in 0..height {
        let fy = if flip_v { height - 1 - y } else { y };
        for x in 0..width {
            let fx = if flip_h { width - 1 - x } else { x };
            let (sx, sy) = match rot {
                Rotation::Deg0 => (fx, fy),
                Rotation::Deg90 => (fy, width - 1 - fx),
                Rotation::Deg180 => (width - 1 - fx, height - 1 - fy),
                Rotation::Deg270 => (height - 1 - fy, fx),
            };
            let idx = (sy * width + sx) * 3;
            let r = (lut[rgb[idx] as usize] as u16) >> 3;
            let g = (lut[rgb[idx + 1] as usize] as u16) >> 2;
            let b = (lut[rgb[idx + 2] as usize] as u16) >> 3;
            let v = r | (g << 5) | (b << 11);
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
}

/// Split frame pixel bytes into USB bulk transfers with a flag indicating whether a ZLP should follow.
pub fn frame_transfer_plan(pixels: &[u8]) -> Vec<(&[u8], bool)> {
    pixels
        .chunks(CHUNK_SIZE)
        .map(|chunk| (chunk, chunk.len() % ZLP_ALIGN == 0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_request_encoding() {
        assert_eq!(
            encode_request(CMD_HELLO, &HELLO_MAGIC.to_le_bytes()),
            [0x03, 0x10, 0x04, 0, 0, 0, 0x45, 0x23, 0x01, 0x00]
        );
        assert_eq!(
            encode_request(CMD_HEARTBEAT, &HEARTBEAT_MAGIC.to_le_bytes()),
            [0x0F, 0x00, 0x04, 0, 0, 0, 0x78, 0x56, 0x34, 0x12]
        );
        assert_eq!(
            encode_request(CMD_FRAME, &(FRAME_BYTES as u32).to_le_bytes()),
            [0x01, 0x10, 0x04, 0, 0, 0, 0x00, 0x08, 0x07, 0x00]
        );
    }

    #[test]
    fn test_bgr565_conversion_and_rotation() {
        // 2x2 image: [Red, Green; Blue, White]
        let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let mut out = Vec::new();
        rgb888_to_bgr565_oriented(&rgb, 2, 2, 100, Rotation::Deg0, false, false, &mut out);
        assert_eq!(out, [0x1F, 0x00, 0xE0, 0x07, 0x00, 0xF8, 0xFF, 0xFF]);

        // 180-degree inversion reverses pixel order: [White, Blue; Green, Red]
        rgb888_to_bgr565_oriented(&rgb, 2, 2, 100, Rotation::Deg180, false, false, &mut out);
        assert_eq!(out, [0xFF, 0xFF, 0x00, 0xF8, 0xE0, 0x07, 0x1F, 0x00]);

        rgb888_to_bgr565_oriented(&rgb, 2, 2, 50, Rotation::Deg0, false, false, &mut out);
        assert_eq!(&out[..2], [0x10, 0x00]);
    }

    #[test]
    fn test_transfer_plan() {
        let buf = vec![0u8; FRAME_BYTES];
        let plan = frame_transfer_plan(&buf);
        let summary: Vec<(usize, bool)> = plan.iter().map(|(c, z)| (c.len(), *z)).collect();
        assert_eq!(
            summary,
            vec![
                (131_072, true),
                (131_072, true),
                (131_072, true),
                (67_584, false)
            ]
        );
    }
}
