# Valkyrie 480×480 AIO LCD WinUSB Protocol Notes

This document summarizes the USB wire protocol implemented in [`src/protocol.rs`](../src/protocol.rs) and [`src/usb.rs`](../src/usb.rs) for the **Valkyrie 480×480 AIO LCD** (`Vk-Copl-08`).

## 1. USB Device Identification

| Field | Value |
| :--- | :--- |
| Vendor ID (VID) | `0x374A` |
| Product ID (PID) | `0xA005` |
| Driver | Native Windows `WinUSB` (no Zadig replacement required) |
| Device Interface GUID | `{D6A0CF3F-3825-4BD5-BB19-AAE43828058C}` |
| Interface | Interface 0 |
| Bulk OUT Endpoint | `0x02` |
| Bulk IN Endpoint | `0x81` (512-byte MPS) |

## 2. Framing Format

All multi-byte integers are **little-endian**.

### Request (Host → Device, Bulk OUT `0x02`)

```text
+------------------+------------------+------------------------+
| cmd (u16 LE)     | len (u32 LE)     | payload (len bytes)    |
+------------------+------------------+------------------------+
```

### Response (Device → Host, Bulk IN `0x81`)

```text
+-----------------------+------------------+------------------------+
| cmd | 0x8000 (u16 LE) | len (u32 LE)     | payload (len bytes)    |
+-----------------------+------------------+------------------------+
```

When `len == 4`, a payload of `0x00000000` indicates success; non-zero indicates an error status code.

## 3. Command Opcodes

| Command | Opcode | Request Payload | Notes |
| :--- | :--- | :--- | :--- |
| Hello / Handshake | `0x1003` | `0x00012345` (`u32 LE`, 4 bytes) | Sent on connect and after pipe recovery |
| Query Screen Info | `0x0001` | Empty (0 bytes) | Returns 28+ bytes: `pixel_format`, `bpp`, `stride`, `width`, `height`, `unknown`, `frame_size` |
| Set Brightness / Backlight | `0x0002` | Level (`u32 LE` / device-specific payload) | Controls LCD backlight |
| Heartbeat / Keep-Alive | `0x000F` | `0x12345678` (`u32 LE`, 4 bytes) | Total packet = 10 bytes; sent every ~950 ms when idle |
| Push Frame | `0x1001` | `460,800` bytes raw `BGR565 LE` (`480 × 480 × 2`) | Sent in chunks ≤ 128 KiB |

### Expected `CMD_SCREEN_INFO` (`0x0001`) Values on 480×480 Hardware

- `pixel_format`: `0x0E` (BGR565 LE)
- `width`: `480`
- `height`: `480`
- `frame_size`: `460800` bytes

## 4. Pixel Format (`BGR565 LE`)

Each 16-bit pixel packs 5-bit Red, 6-bit Green, and 5-bit Blue in little-endian order:

```rust
let r = (red as u16) >> 3;
let g = (green as u16) >> 2;
let b = (blue as u16) >> 3;
let pixel: u16 = r | (g << 5) | (b << 11);
```

## 5. Chunking, ZLP Alignment & Anti-Disconnect Strategy

1. **Chunking**: Large transfers (`CMD_FRAME`: 6-byte header + 460,800-byte payload = 460,806 bytes) are split into chunks of at most **128 KiB** (`131,072` bytes).
2. **ZLP Rule**: Because the device firmware treats transfers aligned to **4 KiB** (`4,096` bytes) as incomplete until a short/zero-length packet terminates the URB, `SHORT_PACKET_TERMINATE` is enabled (or an explicit ZLP is sent) whenever a chunk length is a multiple of 4,096 bytes.
3. **In-Place Pipe Recovery**: On transient write/read timeout or stall, the worker thread runs `WinUsb_AbortPipe` + `WinUsb_ResetPipe` on `0x02` and `0x81`, followed by a fresh `CMD_HELLO` (`0x1003`), avoiding disruptive full USB port resets unless recovery fails.
4. **Thread Isolation**: All WinUSB I/O runs on a dedicated `THREAD_PRIORITY_HIGHEST` thread fed by a single-slot latest-frame mailbox, so CPU saturation never queues stale frames or starves heartbeats.

## References

- Community protocol notes in [syntensa/libre-panel (`docs/protocol/valkyrie.md`)](https://github.com/syntensa/libre-panel).
